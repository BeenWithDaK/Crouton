#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used))]

use crouton_core::{
    Agent, AgentStatus, ApprovalRequest, CrumbsBus, Machine, MentionNotification, Permission,
    Project, SendResult, Thread, Timestamp,
};
use parking_lot::Mutex;
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use uuid::Uuid;

#[derive(Clone, Debug)]
pub struct MachineRegistration {
    pub machine: Machine,
    pub machine_token: Option<String>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum HubError {
    InvalidEnrollmentToken,
    InvalidMachineToken,
    UnknownMachine,
    DuplicateMachineName,
    DuplicateAgentName,
    UnknownAgent,
}

#[derive(Debug)]
pub struct Hub {
    enrollment_token: String,
    offline_after_secs: Timestamp,
    machines: Mutex<HashMap<String, Machine>>,
    machine_tokens: Mutex<HashMap<String, String>>,
    agents: Mutex<HashMap<String, Agent>>,
    projects: Mutex<HashMap<String, Project>>,
    permissions: Mutex<HashSet<(String, String)>>,
    crumbs: Mutex<CrumbsBus>,
}

impl Hub {
    pub fn new(enrollment_token: impl Into<String>) -> Self {
        Self::with_exchange_limit(
            enrollment_token,
            crouton_core::DEFAULT_THREAD_EXCHANGE_LIMIT,
        )
    }

    pub fn with_exchange_limit(enrollment_token: impl Into<String>, exchange_limit: usize) -> Self {
        Self {
            enrollment_token: enrollment_token.into(),
            offline_after_secs: 30,
            machines: Mutex::new(HashMap::new()),
            machine_tokens: Mutex::new(HashMap::new()),
            agents: Mutex::new(HashMap::new()),
            projects: Mutex::new(HashMap::new()),
            permissions: Mutex::new(HashSet::new()),
            crumbs: Mutex::new(CrumbsBus::new(exchange_limit)),
        }
    }

    pub fn restore(
        &self,
        machines: Vec<Machine>,
        mut agents: Vec<Agent>,
        projects: Vec<Project>,
        permissions: Vec<Permission>,
        machine_tokens: Vec<(String, String)>,
        now: Timestamp,
    ) {
        let mut machine_map = self.machines.lock();
        for mut machine in machines {
            machine.online = false;
            machine_map.insert(machine.id.clone(), machine);
        }
        drop(machine_map);
        let mut token_map = self.machine_tokens.lock();
        for (machine_id, digest) in machine_tokens {
            token_map.insert(machine_id, digest);
        }
        drop(token_map);
        let mut projects_map = self.projects.lock();
        for project in projects {
            projects_map.insert(project.id.clone(), project);
        }
        drop(projects_map);
        let mut agent_map = self.agents.lock();
        let mut bus = self.crumbs.lock();
        for agent in &mut agents {
            if agent.status == AgentStatus::Running {
                agent.status = AgentStatus::Stopped;
                agent.stopped_at = Some(now);
                agent.stop_reason = Some(
                    "hub restarted; agent processes do not survive a hub restart - restart the agent"
                        .to_owned(),
                );
            }
            let _ = bus.register_agent(agent.name.clone(), agent.machine_id.clone());
            bus.set_connected(&agent.name, false);
            agent_map.insert(agent.id.clone(), agent.clone());
        }
        let mut permissions_map = self.permissions.lock();
        for permission in permissions {
            if permission.allowed {
                bus.set_permission(&permission.sender, &permission.recipient, true);
                permissions_map.insert((permission.sender, permission.recipient));
            }
        }
    }

    pub fn register_machine(
        &self,
        name: &str,
        address: Option<String>,
        enrollment_token: &str,
        now: Timestamp,
    ) -> Result<MachineRegistration, HubError> {
        if enrollment_token != self.enrollment_token {
            return Err(HubError::InvalidEnrollmentToken);
        }
        let mut machines = self.machines.lock();
        if let Some(machine) = machines.values_mut().find(|machine| machine.name == name) {
            machine.address = address;
            machine.online = true;
            machine.last_seen_at = now;
            let token = Uuid::new_v4().to_string();
            let id = machine.id.clone();
            self.machine_tokens
                .lock()
                .insert(id, Self::token_digest(&token));
            return Ok(MachineRegistration {
                machine: machine.clone(),
                machine_token: Some(token),
            });
        }
        let id = Uuid::new_v4().to_string();
        let token = Uuid::new_v4().to_string();
        let machine = Machine {
            id: id.clone(),
            name: name.to_owned(),
            address,
            online: true,
            last_seen_at: now,
        };
        machines.insert(id.clone(), machine.clone());
        self.machine_tokens
            .lock()
            .insert(id, Self::token_digest(&token));
        Ok(MachineRegistration {
            machine,
            machine_token: Some(token),
        })
    }

    pub fn heartbeat(
        &self,
        machine_id: &str,
        token: &str,
        now: Timestamp,
    ) -> Result<Machine, HubError> {
        self.authenticate_machine(machine_id, token)?;
        let mut machines = self.machines.lock();
        let machine = machines
            .get_mut(machine_id)
            .ok_or(HubError::UnknownMachine)?;
        machine.online = true;
        machine.last_seen_at = now;
        Ok(machine.clone())
    }

    pub fn machines(&self, now: Timestamp) -> Vec<Machine> {
        let mut machines = self.machines.lock();
        for machine in machines.values_mut() {
            machine.online = now.saturating_sub(machine.last_seen_at) <= self.offline_after_secs;
        }
        machines.values().cloned().collect()
    }

    pub fn create_project(
        &self,
        name: String,
        accent_color: String,
        default_machine_id: Option<String>,
        default_directory: Option<String>,
    ) -> Project {
        let project = Project {
            id: Uuid::new_v4().to_string(),
            name,
            accent_color,
            default_machine_id,
            default_directory,
        };
        self.projects
            .lock()
            .insert(project.id.clone(), project.clone());
        project
    }

    pub fn projects(&self) -> Vec<Project> {
        self.projects.lock().values().cloned().collect()
    }

    pub fn project_directory(&self, project_id: Option<&str>) -> Option<String> {
        project_id.and_then(|id| {
            self.projects
                .lock()
                .get(id)
                .and_then(|project| project.default_directory.clone())
        })
    }

    pub fn start_agent(
        &self,
        machine_id: &str,
        token: &str,
        name: String,
        project_id: Option<String>,
        now: Timestamp,
    ) -> Result<Agent, HubError> {
        self.start_agent_with_runtime(machine_id, token, name, project_id, None, None, now)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn start_agent_with_runtime(
        &self,
        machine_id: &str,
        token: &str,
        name: String,
        project_id: Option<String>,
        runtime: Option<String>,
        agent_command: Option<String>,
        now: Timestamp,
    ) -> Result<Agent, HubError> {
        self.authenticate_machine(machine_id, token)?;
        if !self.machines.lock().contains_key(machine_id) {
            return Err(HubError::UnknownMachine);
        }
        let mut agents = self.agents.lock();
        if agents.values().any(|agent| agent.name == name) {
            return Err(HubError::DuplicateAgentName);
        }
        self.crumbs
            .lock()
            .register_agent(name.clone(), machine_id.to_owned())
            .map_err(|_| HubError::DuplicateAgentName)?;
        let agent = Agent {
            id: Uuid::new_v4().to_string(),
            name,
            machine_id: machine_id.to_owned(),
            project_id,
            status: AgentStatus::Running,
            stopped_at: None,
            stop_reason: None,
            runtime,
            agent_command,
            pinned: false,
        };
        agents.insert(agent.id.clone(), agent.clone());
        if let Some(machine) = self.machines.lock().get_mut(machine_id) {
            machine.last_seen_at = now;
            machine.online = true;
        }
        Ok(agent)
    }

    pub fn stop_agent(&self, agent_id: &str, now: Timestamp) -> Result<Agent, HubError> {
        self.stop_agent_with_reason(agent_id, now, None)
    }

    pub fn stop_agent_with_reason(
        &self,
        agent_id: &str,
        now: Timestamp,
        reason: Option<String>,
    ) -> Result<Agent, HubError> {
        let mut agents = self.agents.lock();
        let agent = agents.get_mut(agent_id).ok_or(HubError::UnknownAgent)?;
        agent.status = AgentStatus::Stopped;
        agent.stopped_at = Some(now);
        agent.stop_reason = reason;
        self.crumbs.lock().set_connected(&agent.name, false);
        Ok(agent.clone())
    }

    pub fn stop_agent_on_machine(
        &self,
        agent_id: &str,
        machine_id: &str,
        token: &str,
        now: Timestamp,
    ) -> Result<Agent, HubError> {
        self.authenticate_machine(machine_id, token)?;
        self.touch_machine(machine_id, now);
        if self
            .agents
            .lock()
            .get(agent_id)
            .is_none_or(|agent| agent.machine_id != machine_id)
        {
            return Err(HubError::UnknownAgent);
        }
        self.stop_agent(agent_id, now)
    }

    pub fn restart_agent(&self, agent_id: &str) -> Result<Agent, HubError> {
        let mut agents = self.agents.lock();
        let agent = agents.get_mut(agent_id).ok_or(HubError::UnknownAgent)?;
        agent.status = AgentStatus::Running;
        agent.stopped_at = None;
        agent.stop_reason = None;
        self.crumbs.lock().set_connected(&agent.name, true);
        Ok(agent.clone())
    }

    pub fn restart_agent_on_machine(
        &self,
        agent_id: &str,
        machine_id: &str,
        token: &str,
        now: Timestamp,
    ) -> Result<Agent, HubError> {
        self.authenticate_machine(machine_id, token)?;
        self.touch_machine(machine_id, now);
        if self
            .agents
            .lock()
            .get(agent_id)
            .is_none_or(|agent| agent.machine_id != machine_id)
        {
            return Err(HubError::UnknownAgent);
        }
        self.restart_agent(agent_id)
    }

    pub fn authorize_agent_machine(
        &self,
        agent_id: &str,
        machine_id: &str,
        token: &str,
        now: Timestamp,
    ) -> Result<Agent, HubError> {
        self.authenticate_machine(machine_id, token)?;
        self.touch_machine(machine_id, now);
        let agent = self
            .agents
            .lock()
            .get(agent_id)
            .cloned()
            .ok_or(HubError::UnknownAgent)?;
        if agent.machine_id != machine_id {
            return Err(HubError::UnknownAgent);
        }
        Ok(agent)
    }

    pub fn set_agent_pinned(&self, agent_id: &str, pinned: bool) -> Result<Agent, HubError> {
        let mut agents = self.agents.lock();
        let agent = agents.get_mut(agent_id).ok_or(HubError::UnknownAgent)?;
        agent.pinned = pinned;
        Ok(agent.clone())
    }

    pub fn agents(&self) -> Vec<Agent> {
        self.agents.lock().values().cloned().collect()
    }

    pub fn generate_agent_name(&self) -> Option<String> {
        const ADJECTIVES: &[&str] = &[
            "brave", "calm", "clever", "curious", "eager", "gentle", "happy", "jolly", "keen",
            "lucky", "merry", "noble", "quick", "quiet", "shy", "witty",
        ];
        const NOUNS: &[&str] = &[
            "badger", "beaver", "bluebird", "crane", "dolphin", "falcon", "fox", "heron", "otter",
            "panda", "raven", "turtle", "whale", "wolf", "wren", "yak",
        ];
        let agents = self.agents.lock();
        for _ in 0..(ADJECTIVES.len() * NOUNS.len()) {
            let bytes = Uuid::new_v4();
            let name = format!(
                "{}-{}",
                ADJECTIVES[bytes.as_bytes()[0] as usize % ADJECTIVES.len()],
                NOUNS[bytes.as_bytes()[1] as usize % NOUNS.len()]
            );
            if !agents.values().any(|agent| agent.name == name) {
                return Some(name);
            }
        }
        None
    }

    pub fn agent(&self, agent_id: &str) -> Option<Agent> {
        self.agents.lock().get(agent_id).cloned()
    }

    pub fn agent_by_name(&self, name: &str) -> Option<Agent> {
        self.agents
            .lock()
            .values()
            .find(|agent| agent.name == name)
            .cloned()
    }

    /// Records the runtime an agent was (re)launched with, so a later
    /// restart reuses it instead of auto-detecting again.
    pub fn set_agent_runtime(
        &self,
        agent_id: &str,
        runtime: Option<String>,
        agent_command: Option<String>,
    ) -> Result<Agent, HubError> {
        let mut agents = self.agents.lock();
        let agent = agents.get_mut(agent_id).ok_or(HubError::UnknownAgent)?;
        agent.runtime = runtime;
        agent.agent_command = agent_command;
        Ok(agent.clone())
    }

    /// Posts a running agent's ACP reply back into a thread. Goes through
    /// the bus, so the reply pair permission and exchange cap still apply;
    /// replies to the human operator use the human thread rules.
    pub fn post_agent_reply(
        &self,
        agent_name: &str,
        recipient: &str,
        thread_id: &str,
        body: &str,
        now: Timestamp,
    ) -> SendResult {
        self.refresh_connectivity(now);
        let result = if recipient == "human" {
            self.crumbs
                .lock()
                .send_to_human(agent_name, thread_id, body, now)
        } else {
            self.send_crumb(agent_name, recipient, thread_id, body, false, now)
        };
        if matches!(&result, SendResult::Delivered(_)) {
            self.set_thread_project_from_agents(thread_id, agent_name, Some(recipient));
        }
        result
    }

    pub fn set_permission(&self, sender: &str, recipient: &str, allowed: bool) {
        self.crumbs
            .lock()
            .set_permission(sender, recipient, allowed);
        let pair = (sender.to_owned(), recipient.to_owned());
        let mut permissions = self.permissions.lock();
        if allowed {
            permissions.insert(pair);
        } else {
            permissions.remove(&pair);
        }
    }

    pub fn permissions(&self) -> Vec<Permission> {
        self.permissions
            .lock()
            .iter()
            .map(|(sender, recipient)| Permission {
                sender: sender.clone(),
                recipient: recipient.clone(),
                allowed: true,
            })
            .collect()
    }

    pub fn send_crumb(
        &self,
        sender: &str,
        recipient: &str,
        thread_id: &str,
        body: &str,
        is_action: bool,
        now: Timestamp,
    ) -> SendResult {
        self.crumbs
            .lock()
            .send(sender, recipient, thread_id, body, is_action, now)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn send_crumb_from_machine(
        &self,
        machine_id: &str,
        token: &str,
        sender: &str,
        recipient: &str,
        thread_id: &str,
        body: &str,
        is_action: bool,
        now: Timestamp,
    ) -> Result<SendResult, HubError> {
        self.authenticate_machine(machine_id, token)?;
        self.touch_machine(machine_id, now);
        self.refresh_connectivity(now);
        let owns_sender = self
            .agents
            .lock()
            .values()
            .any(|agent| agent.name == sender && agent.machine_id == machine_id);
        if !owns_sender {
            return Err(HubError::UnknownAgent);
        }
        let result = self.send_crumb(sender, recipient, thread_id, body, is_action, now);
        if matches!(&result, SendResult::Delivered(_)) {
            self.set_thread_project_from_agents(thread_id, sender, Some(recipient));
        }
        Ok(result)
    }

    pub fn send_human_crumb(
        &self,
        recipient: &str,
        thread_id: &str,
        body: &str,
        now: Timestamp,
    ) -> SendResult {
        self.refresh_connectivity(now);
        let result = self
            .crumbs
            .lock()
            .send_human(recipient, thread_id, body, now);
        if matches!(&result, SendResult::Delivered(_)) {
            self.set_thread_project_from_agents(thread_id, "human", Some(recipient));
        }
        result
    }

    pub fn resolve_approval(&self, approval_id: &str, approved: bool) -> Option<SendResult> {
        let result = self.crumbs.lock().resolve_approval(approval_id, approved)?;
        if let SendResult::Delivered(crumb) = &result {
            self.set_thread_project_from_agents(
                &crumb.thread_id,
                &crumb.sender,
                crumb.recipient.as_deref(),
            );
        }
        Some(result)
    }

    pub fn approvals(&self) -> Vec<ApprovalRequest> {
        self.crumbs
            .lock()
            .approvals()
            .into_iter()
            .cloned()
            .collect()
    }

    pub fn feed(&self) -> Vec<crouton_core::Crumb> {
        self.crumbs.lock().feed().to_vec()
    }

    pub fn exchange_limit(&self) -> usize {
        self.crumbs.lock().exchange_limit()
    }

    pub fn mentions(&self) -> Vec<MentionNotification> {
        self.crumbs.lock().mentions().to_vec()
    }

    pub fn thread(&self, thread_id: &str) -> Option<Thread> {
        self.crumbs.lock().thread(thread_id).cloned()
    }

    pub fn threads(&self) -> Vec<Thread> {
        self.crumbs.lock().threads()
    }

    pub fn thread_messages(&self, thread_id: &str) -> Vec<crouton_core::Crumb> {
        self.crumbs.lock().thread_messages(thread_id).to_vec()
    }

    pub fn set_thread_muted(&self, thread_id: &str, muted: bool) -> bool {
        self.crumbs.lock().set_thread_muted(thread_id, muted)
    }

    fn authenticate_machine(&self, machine_id: &str, token: &str) -> Result<(), HubError> {
        match self.machine_tokens.lock().get(machine_id) {
            Some(expected)
                if Self::constant_time_eq(
                    expected.as_bytes(),
                    Self::token_digest(token).as_bytes(),
                ) =>
            {
                Ok(())
            }
            Some(_) => Err(HubError::InvalidMachineToken),
            None => Err(HubError::UnknownMachine),
        }
    }

    pub fn machine_token_digest(&self, machine_id: &str) -> Option<String> {
        self.machine_tokens.lock().get(machine_id).cloned()
    }

    fn touch_machine(&self, machine_id: &str, now: Timestamp) {
        if let Some(machine) = self.machines.lock().get_mut(machine_id) {
            machine.online = true;
            machine.last_seen_at = now;
        }
    }

    fn refresh_connectivity(&self, now: Timestamp) {
        let online_machines: HashMap<String, bool> = {
            let mut machines = self.machines.lock();
            for machine in machines.values_mut() {
                machine.online =
                    now.saturating_sub(machine.last_seen_at) <= self.offline_after_secs;
            }

            machines
                .iter()
                .map(|(id, machine)| (id.clone(), machine.online))
                .collect()
        };
        let connected_agents: Vec<(String, bool)> = self
            .agents
            .lock()
            .values()
            .map(|agent| {
                (
                    agent.name.clone(),
                    agent.status == AgentStatus::Running
                        && online_machines
                            .get(&agent.machine_id)
                            .copied()
                            .unwrap_or(false),
                )
            })
            .collect();
        let mut bus = self.crumbs.lock();
        for (name, connected) in connected_agents {
            bus.set_connected(&name, connected);
        }
    }

    fn token_digest(token: &str) -> String {
        format!("{:x}", Sha256::digest(token.as_bytes()))
    }

    fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
        let mut difference = left.len() ^ right.len();
        for index in 0..left.len().max(right.len()) {
            difference |= usize::from(
                left.get(index).copied().unwrap_or_default()
                    ^ right.get(index).copied().unwrap_or_default(),
            );
        }
        difference == 0
    }

    fn set_thread_project_from_agents(
        &self,
        thread_id: &str,
        sender: &str,
        recipient: Option<&str>,
    ) {
        let agents = self.agents.lock();
        let project_id = agents
            .values()
            .find(|agent| agent.name == sender)
            .and_then(|agent| agent.project_id.clone())
            .or_else(|| {
                recipient.and_then(|recipient| {
                    agents
                        .values()
                        .find(|agent| agent.name == recipient)
                        .and_then(|agent| agent.project_id.clone())
                })
            });
        self.crumbs.lock().set_thread_project(thread_id, project_id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn locks_stay_usable_after_a_panicking_holder() {
        let hub = Hub::new("enroll");
        let panic = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _guard = hub.machines.lock();
            panic!("simulated request panic");
        }));
        assert!(panic.is_err());
        assert!(hub.machines(0).is_empty());
        assert!(hub.register_machine("laptop", None, "enroll", 1).is_ok());
    }
}
