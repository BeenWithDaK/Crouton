#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used))]

use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashMap, HashSet};
use uuid::Uuid;

pub const DEFAULT_THREAD_EXCHANGE_LIMIT: usize = 20;
pub const STOPPED_AGENT_EXPANSION_SECS: u64 = 12 * 60 * 60;

pub type Timestamp = u64;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Machine {
    pub id: String,
    pub name: String,
    pub address: Option<String>,
    pub online: bool,
    pub last_seen_at: Timestamp,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub enum AgentStatus {
    Running,
    Stopped,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Agent {
    pub id: String,
    pub name: String,
    pub machine_id: String,
    pub project_id: Option<String>,
    pub status: AgentStatus,
    pub stopped_at: Option<Timestamp>,
    pub pinned: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Project {
    pub id: String,
    pub name: String,
    pub accent_color: String,
    pub default_machine_id: Option<String>,
    pub default_directory: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Crumb {
    pub id: String,
    pub thread_id: String,
    pub sender: String,
    pub recipient: Option<String>,
    pub body: String,
    pub machine_id: Option<String>,
    pub exchange: usize,
    pub created_at: Timestamp,
    pub requires_approval: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Thread {
    pub id: String,
    pub project_id: Option<String>,
    pub exchange_count: usize,
    pub participants: BTreeSet<String>,
    pub muted: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Permission {
    pub sender: String,
    pub recipient: String,
    pub allowed: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct MentionNotification {
    pub thread_id: String,
    pub mentioned_agent: String,
    pub crumb_id: String,
    pub created_at: Timestamp,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct ApprovalRequest {
    pub id: String,
    pub crumb: Crumb,
    pub approved: Option<bool>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub enum SendResult {
    Delivered(Crumb),
    ApprovalRequired(ApprovalRequest),
    NotReachable,
    PermissionDenied,
    ApprovalDenied { approval_id: String },
    ThreadLimitReached { thread_id: String, limit: usize },
    UnknownSender,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AgentGroups {
    pub running: Vec<Agent>,
    pub stopped: Vec<Agent>,
    pub hidden_stopped: Vec<Agent>,
}

pub fn group_agents(agents: &[Agent], now: Timestamp) -> AgentGroups {
    let mut groups = AgentGroups::default();
    for agent in agents {
        match agent.status {
            AgentStatus::Running => groups.running.push(agent.clone()),
            AgentStatus::Stopped => {
                let stopped_at = agent.stopped_at.unwrap_or(now);
                let age = now.saturating_sub(stopped_at);
                if agent.pinned || age < STOPPED_AGENT_EXPANSION_SECS {
                    groups.stopped.push(agent.clone());
                } else {
                    groups.hidden_stopped.push(agent.clone());
                }
            }
        }
    }
    groups
}

#[derive(Debug)]
struct AgentEndpoint {
    machine_id: String,
    connected: bool,
}

#[derive(Debug)]
struct ThreadState {
    thread: Thread,
    messages: Vec<Crumb>,
}

#[derive(Debug)]
pub struct CrumbsBus {
    exchange_limit: usize,
    agents: HashMap<String, AgentEndpoint>,
    permissions: HashSet<(String, String)>,
    threads: HashMap<String, ThreadState>,
    feed: Vec<Crumb>,
    mentions: Vec<MentionNotification>,
    approvals: HashMap<String, ApprovalRequest>,
}

impl Default for CrumbsBus {
    fn default() -> Self {
        Self::new(DEFAULT_THREAD_EXCHANGE_LIMIT)
    }
}

impl CrumbsBus {
    pub fn new(exchange_limit: usize) -> Self {
        Self {
            exchange_limit,
            agents: HashMap::new(),
            permissions: HashSet::new(),
            threads: HashMap::new(),
            feed: Vec::new(),
            mentions: Vec::new(),
            approvals: HashMap::new(),
        }
    }

    pub fn register_agent(
        &mut self,
        name: impl Into<String>,
        machine_id: impl Into<String>,
    ) -> Result<(), &'static str> {
        let name = name.into();
        if self.agents.contains_key(&name) {
            return Err("agent name already exists");
        }
        self.agents.insert(
            name,
            AgentEndpoint {
                machine_id: machine_id.into(),
                connected: true,
            },
        );
        Ok(())
    }

    pub fn set_connected(&mut self, name: &str, connected: bool) -> bool {
        match self.agents.get_mut(name) {
            Some(endpoint) => {
                endpoint.connected = connected;
                true
            }
            None => false,
        }
    }

    pub fn set_permission(&mut self, sender: &str, recipient: &str, allowed: bool) {
        let pair = (sender.to_owned(), recipient.to_owned());
        if allowed {
            self.permissions.insert(pair);
        } else {
            self.permissions.remove(&pair);
        }
    }

    pub fn send(
        &mut self,
        sender: &str,
        recipient: &str,
        thread_id: &str,
        body: &str,
        is_action: bool,
        created_at: Timestamp,
    ) -> SendResult {
        let Some(sender_endpoint) = self.agents.get(sender) else {
            return SendResult::UnknownSender;
        };
        if !sender_endpoint.connected
            || !self
                .agents
                .get(recipient)
                .is_some_and(|endpoint| endpoint.connected)
        {
            return SendResult::NotReachable;
        }
        if !self
            .permissions
            .contains(&(sender.to_owned(), recipient.to_owned()))
        {
            return SendResult::PermissionDenied;
        }
        if self.exchange_count(thread_id) >= self.exchange_limit {
            return SendResult::ThreadLimitReached {
                thread_id: thread_id.to_owned(),
                limit: self.exchange_limit,
            };
        }

        let machine_id = sender_endpoint.machine_id.clone();
        let cross_machine_action = is_action
            && self
                .agents
                .get(recipient)
                .is_some_and(|endpoint| endpoint.machine_id != machine_id);
        let exchange = self.exchange_count(thread_id) + 1;
        let crumb = self.make_crumb(
            thread_id,
            sender,
            Some(recipient),
            body,
            Some(machine_id),
            exchange,
            created_at,
            cross_machine_action,
        );
        if cross_machine_action {
            let request = ApprovalRequest {
                id: Uuid::new_v4().to_string(),
                crumb,
                approved: None,
            };
            self.approvals.insert(request.id.clone(), request.clone());
            return SendResult::ApprovalRequired(request);
        }
        self.deliver(crumb.clone());
        SendResult::Delivered(crumb)
    }

    pub fn send_human(
        &mut self,
        recipient: &str,
        thread_id: &str,
        body: &str,
        created_at: Timestamp,
    ) -> SendResult {
        if !self
            .agents
            .get(recipient)
            .is_some_and(|endpoint| endpoint.connected)
        {
            return SendResult::NotReachable;
        }
        if self.exchange_count(thread_id) >= self.exchange_limit {
            return SendResult::ThreadLimitReached {
                thread_id: thread_id.to_owned(),
                limit: self.exchange_limit,
            };
        }
        let crumb = self.make_crumb(
            thread_id,
            "human",
            Some(recipient),
            body,
            None,
            self.exchange_count(thread_id) + 1,
            created_at,
            false,
        );
        self.deliver(crumb.clone());
        SendResult::Delivered(crumb)
    }

    pub fn resolve_approval(&mut self, approval_id: &str, approved: bool) -> Option<SendResult> {
        let request = self.approvals.remove(approval_id)?;
        if !approved {
            return Some(SendResult::ApprovalDenied {
                approval_id: request.id,
            });
        }
        let crumb = &request.crumb;
        if !self
            .agents
            .get(&crumb.sender)
            .is_some_and(|endpoint| endpoint.connected)
            || !crumb
                .recipient
                .as_ref()
                .and_then(|recipient| self.agents.get(recipient))
                .is_some_and(|endpoint| endpoint.connected)
        {
            return Some(SendResult::NotReachable);
        }
        if !crumb.recipient.as_ref().is_some_and(|recipient| {
            self.permissions
                .contains(&(crumb.sender.clone(), recipient.clone()))
        }) {
            return Some(SendResult::PermissionDenied);
        }
        let thread_id = crumb.thread_id.clone();
        if self.exchange_count(&thread_id) >= self.exchange_limit {
            return Some(SendResult::ThreadLimitReached {
                thread_id,
                limit: self.exchange_limit,
            });
        }
        let mut crumb = request.crumb;
        crumb.exchange = self.exchange_count(&crumb.thread_id) + 1;
        crumb.requires_approval = false;
        self.deliver(crumb.clone());
        Some(SendResult::Delivered(crumb))
    }

    pub fn set_thread_muted(&mut self, thread_id: &str, muted: bool) -> bool {
        let Some(thread) = self.threads.get_mut(thread_id) else {
            return false;
        };
        thread.thread.muted = muted;
        true
    }

    pub fn set_thread_project(&mut self, thread_id: &str, project_id: Option<String>) -> bool {
        let Some(thread) = self.threads.get_mut(thread_id) else {
            return false;
        };
        if thread.thread.project_id.is_none() {
            thread.thread.project_id = project_id;
        }
        true
    }

    pub fn revoke_name_pair(&mut self, sender: &str, recipient: &str) {
        self.set_permission(sender, recipient, false);
    }

    pub fn thread(&self, thread_id: &str) -> Option<&Thread> {
        self.threads.get(thread_id).map(|state| &state.thread)
    }

    pub fn threads(&self) -> Vec<Thread> {
        self.threads
            .values()
            .map(|state| state.thread.clone())
            .collect()
    }

    pub fn thread_messages(&self, thread_id: &str) -> &[Crumb] {
        self.threads
            .get(thread_id)
            .map_or(&[], |state| state.messages.as_slice())
    }

    pub fn feed(&self) -> &[Crumb] {
        &self.feed
    }

    pub fn exchange_limit(&self) -> usize {
        self.exchange_limit
    }

    pub fn mentions(&self) -> &[MentionNotification] {
        &self.mentions
    }

    pub fn approvals(&self) -> Vec<&ApprovalRequest> {
        self.approvals.values().collect()
    }

    pub fn approval(&self, approval_id: &str) -> Option<&ApprovalRequest> {
        self.approvals.get(approval_id)
    }

    /// Rebuilds threads, feed, mentions and pending approvals from persisted
    /// state. Agents and permissions are restored separately.
    pub fn restore(
        &mut self,
        threads: Vec<Thread>,
        crumbs: Vec<Crumb>,
        mentions: Vec<MentionNotification>,
        approvals: Vec<ApprovalRequest>,
    ) {
        let mut messages: HashMap<String, Vec<Crumb>> = HashMap::new();
        for crumb in &crumbs {
            messages
                .entry(crumb.thread_id.clone())
                .or_default()
                .push(crumb.clone());
        }
        self.threads.clear();
        for mut thread in threads {
            let messages = messages.remove(&thread.id).unwrap_or_default();
            thread.exchange_count = thread.exchange_count.max(messages.len());
            self.threads
                .insert(thread.id.clone(), ThreadState { thread, messages });
        }
        self.feed = crumbs;
        self.mentions = mentions;
        self.approvals = approvals
            .into_iter()
            .map(|approval| (approval.id.clone(), approval))
            .collect();
    }

    fn exchange_count(&self, thread_id: &str) -> usize {
        self.threads
            .get(thread_id)
            .map_or(0, |state| state.thread.exchange_count)
    }

    #[allow(clippy::too_many_arguments)]
    fn make_crumb(
        &self,
        thread_id: &str,
        sender: &str,
        recipient: Option<&str>,
        body: &str,
        machine_id: Option<String>,
        exchange: usize,
        created_at: Timestamp,
        requires_approval: bool,
    ) -> Crumb {
        Crumb {
            id: Uuid::new_v4().to_string(),
            thread_id: thread_id.to_owned(),
            sender: sender.to_owned(),
            recipient: recipient.map(str::to_owned),
            body: body.to_owned(),
            machine_id,
            exchange,
            created_at,
            requires_approval,
        }
    }

    fn deliver(&mut self, crumb: Crumb) {
        let thread_state = self
            .threads
            .entry(crumb.thread_id.clone())
            .or_insert_with(|| ThreadState {
                thread: Thread {
                    id: crumb.thread_id.clone(),
                    project_id: None,
                    exchange_count: 0,
                    participants: BTreeSet::new(),
                    muted: false,
                },
                messages: Vec::new(),
            });
        thread_state.thread.exchange_count += 1;
        thread_state
            .thread
            .participants
            .insert(crumb.sender.clone());
        if let Some(recipient) = &crumb.recipient {
            thread_state.thread.participants.insert(recipient.clone());
        }
        thread_state.messages.push(crumb.clone());
        self.feed.push(crumb.clone());

        for name in self.agents.keys() {
            if crumb.body.split_whitespace().any(|word| {
                word.strip_prefix('@').map(|mentioned| {
                    mentioned
                        .trim_end_matches(|c: char| !c.is_alphanumeric() && c != '-' && c != '_')
                }) == Some(name.as_str())
            }) {
                self.mentions.push(MentionNotification {
                    thread_id: crumb.thread_id.clone(),
                    mentioned_agent: name.clone(),
                    crumb_id: crumb.id.clone(),
                    created_at: crumb.created_at,
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bus(limit: usize) -> CrumbsBus {
        let mut bus = CrumbsBus::new(limit);
        bus.register_agent("red-fox", "machine-a").unwrap();
        bus.register_agent("blue-heron", "machine-b").unwrap();
        bus.set_permission("red-fox", "blue-heron", true);
        bus
    }

    #[test]
    fn rejects_duplicate_fleet_names() {
        let mut bus = bus(20);
        assert_eq!(
            bus.register_agent("red-fox", "machine-c"),
            Err("agent name already exists")
        );
    }

    #[test]
    fn denies_messages_by_default_and_after_revocation() {
        let mut bus = CrumbsBus::new(20);
        bus.register_agent("red-fox", "machine-a").unwrap();
        bus.register_agent("blue-heron", "machine-b").unwrap();
        assert_eq!(
            bus.send("red-fox", "blue-heron", "thread", "hello", false, 1),
            SendResult::PermissionDenied
        );

        bus.set_permission("red-fox", "blue-heron", true);
        bus.revoke_name_pair("red-fox", "blue-heron");
        assert_eq!(
            bus.send("red-fox", "blue-heron", "thread", "hello", false, 1),
            SendResult::PermissionDenied
        );
    }

    #[test]
    fn reports_unknown_or_disconnected_recipients_as_unreachable() {
        let mut bus = bus(20);
        assert_eq!(
            bus.send("red-fox", "missing", "thread", "hello", false, 1),
            SendResult::NotReachable
        );
        bus.set_connected("blue-heron", false);
        assert_eq!(
            bus.send("red-fox", "blue-heron", "thread", "hello", false, 1),
            SendResult::NotReachable
        );
    }

    #[test]
    fn enforces_thread_limit_and_returns_surfaceable_result() {
        let mut bus = bus(2);
        for expected_exchange in 1..=2 {
            let SendResult::Delivered(crumb) =
                bus.send("red-fox", "blue-heron", "thread", "hello", false, 1)
            else {
                panic!("message should be delivered");
            };
            assert_eq!(crumb.exchange, expected_exchange);
        }
        assert_eq!(
            bus.send("red-fox", "blue-heron", "thread", "again", false, 1),
            SendResult::ThreadLimitReached {
                thread_id: "thread".to_owned(),
                limit: 2
            }
        );
        assert_eq!(bus.thread_messages("thread").len(), 2);
    }

    #[test]
    fn cross_machine_actions_wait_for_approval_and_mentions_notify() {
        let mut bus = bus(20);
        let SendResult::ApprovalRequired(request) = bus.send(
            "red-fox",
            "blue-heron",
            "thread",
            "please act @red-fox",
            true,
            5,
        ) else {
            panic!("cross-machine action should require approval");
        };
        assert!(bus.feed().is_empty());
        assert!(matches!(
            bus.resolve_approval(&request.id, true),
            Some(SendResult::Delivered(_))
        ));
        assert_eq!(bus.mentions().len(), 1);
        assert_eq!(bus.mentions()[0].mentioned_agent, "red-fox");
    }

    #[test]
    fn approval_rechecks_permission_and_rejection_does_not_deliver() {
        let mut bus = bus(20);
        let SendResult::ApprovalRequired(request) =
            bus.send("red-fox", "blue-heron", "thread", "act", true, 5)
        else {
            panic!("cross-machine action should require approval");
        };
        bus.revoke_name_pair("red-fox", "blue-heron");
        assert_eq!(
            bus.resolve_approval(&request.id, true),
            Some(SendResult::PermissionDenied)
        );
        assert!(bus.feed().is_empty());

        bus.set_permission("red-fox", "blue-heron", true);
        let SendResult::ApprovalRequired(request) =
            bus.send("red-fox", "blue-heron", "thread", "act", true, 6)
        else {
            panic!("cross-machine action should require approval");
        };
        assert_eq!(
            bus.resolve_approval(&request.id, false),
            Some(SendResult::ApprovalDenied {
                approval_id: request.id
            })
        );
        assert!(bus.feed().is_empty());
    }

    #[test]
    fn restore_rebuilds_threads_feed_mentions_and_approvals() {
        let mut bus = bus(20);
        assert!(matches!(
            bus.send(
                "red-fox",
                "blue-heron",
                "thread",
                "hello @red-fox",
                false,
                3
            ),
            SendResult::Delivered(_)
        ));
        let SendResult::ApprovalRequired(approval) =
            bus.send("red-fox", "blue-heron", "thread", "act", true, 4)
        else {
            panic!("cross-machine action should require approval");
        };

        let mut restored = CrumbsBus::new(20);
        restored.restore(
            bus.threads(),
            bus.feed().to_vec(),
            bus.mentions().to_vec(),
            vec![approval.clone()],
        );

        assert_eq!(restored.feed().len(), 1);
        assert_eq!(restored.thread_messages("thread").len(), 1);
        let thread = restored
            .thread("thread")
            .expect("thread should be restored");
        assert_eq!(thread.exchange_count, 1);
        assert_eq!(restored.mentions().len(), 1);
        assert_eq!(restored.approvals().len(), 1);
        assert_eq!(
            restored
                .approval(&approval.id)
                .map(|pending| &pending.crumb),
            Some(&approval.crumb)
        );
    }

    #[test]
    fn groups_old_stopped_agents_behind_see_more_unless_pinned() {
        let now = STOPPED_AGENT_EXPANSION_SECS + 10;
        let agents = vec![
            Agent {
                id: "running".into(),
                name: "running".into(),
                machine_id: "m".into(),
                project_id: None,
                status: AgentStatus::Running,
                stopped_at: None,
                pinned: false,
            },
            Agent {
                id: "recent".into(),
                name: "recent".into(),
                machine_id: "m".into(),
                project_id: None,
                status: AgentStatus::Stopped,
                stopped_at: Some(now - STOPPED_AGENT_EXPANSION_SECS + 1),
                pinned: false,
            },
            Agent {
                id: "old-pinned".into(),
                name: "old-pinned".into(),
                machine_id: "m".into(),
                project_id: None,
                status: AgentStatus::Stopped,
                stopped_at: Some(0),
                pinned: true,
            },
            Agent {
                id: "old".into(),
                name: "old".into(),
                machine_id: "m".into(),
                project_id: None,
                status: AgentStatus::Stopped,
                stopped_at: Some(0),
                pinned: false,
            },
        ];
        let groups = group_agents(&agents, now);
        assert_eq!(groups.running.len(), 1);
        assert_eq!(groups.stopped.len(), 2);
        assert_eq!(groups.hidden_stopped.len(), 1);
        assert_eq!(groups.hidden_stopped[0].name, "old");
    }
}
