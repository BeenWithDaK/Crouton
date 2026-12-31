mod tokens {
    use eframe::egui::Color32;

    pub const SIDEBAR: Color32 = Color32::from_rgb(27, 29, 34);
    pub const SURFACE: Color32 = Color32::from_rgb(35, 38, 44);
    pub const TEXT: Color32 = Color32::from_rgb(229, 231, 235);
    pub const MUTED: Color32 = Color32::from_rgb(144, 151, 164);
    pub const ACCENT: Color32 = Color32::from_rgb(141, 156, 255);
    pub const SIDEBAR_WIDTH: f32 = 255.0;
    pub const SPACE_SMALL: f32 = 8.0;
    pub const SPACE_LARGE: f32 = 12.0;
    pub const FONT_LABEL_SIZE: f32 = 12.0;
    pub const FONT_BODY_SIZE: f32 = 14.0;
    pub const FONT_HEADING_SIZE: f32 = 20.0;
}

use crouton_core::{
    Agent, AgentStatus, ApprovalRequest, Crumb, Machine, MentionNotification, Project, Thread,
    Timestamp, group_agents,
};
use eframe::egui::{self, Align, Color32, Layout, RichText, Vec2};
use reqwest::blocking::Client;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    sync::mpsc::{self, Receiver, Sender},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

struct Snapshot {
    machines: Vec<Machine>,
    agents: Vec<Agent>,
    projects: Vec<Project>,
    threads: Vec<Thread>,
    feed: Vec<Crumb>,
    mentions: Vec<MentionNotification>,
    approvals: Vec<ApprovalRequest>,
    thread_exchange_limit: usize,
}

#[derive(serde::Deserialize)]
struct CroutonConfig {
    thread_exchange_limit: usize,
}

enum UiMessage {
    Snapshot(Snapshot),
    Thread(Thread, Vec<Crumb>),
    Output(String, Value),
    Error(String),
    Notice(String),
}

#[derive(serde::Deserialize)]
struct ThreadResponse {
    thread: Thread,
    messages: Vec<Crumb>,
}

struct CroutonApp {
    server: String,
    receiver: Receiver<UiMessage>,
    sender: Sender<UiMessage>,
    machines: Vec<Machine>,
    agents: Vec<Agent>,
    projects: Vec<Project>,
    threads: Vec<Thread>,
    feed: Vec<Crumb>,
    mentions: Vec<MentionNotification>,
    approvals: Vec<ApprovalRequest>,
    selected_project: Option<String>,
    selected_agent: Option<String>,
    selected_thread: Option<String>,
    active_thread: Option<Thread>,
    thread_messages: Vec<Crumb>,
    agent_outputs: HashMap<String, Value>,
    unread_threads: HashSet<String>,
    read_mentions: HashSet<String>,
    show_old_stopped: bool,
    show_new_agent: bool,
    new_agent_name: String,
    new_agent_machine: Option<String>,
    human_recipient: String,
    human_message: String,
    connection_error: Option<String>,
    agent_prompt: String,
    last_thread_refresh: Instant,
    exchange_limit: usize,
    notice: Option<String>,
}

impl CroutonApp {
    fn new(server: String) -> Self {
        let (sender, receiver) = mpsc::channel();
        let app = Self {
            server,
            receiver,
            sender,
            machines: Vec::new(),
            agents: Vec::new(),
            projects: Vec::new(),
            threads: Vec::new(),
            feed: Vec::new(),
            mentions: Vec::new(),
            approvals: Vec::new(),
            selected_project: None,
            selected_agent: None,
            selected_thread: None,
            active_thread: None,
            thread_messages: Vec::new(),
            agent_outputs: HashMap::new(),
            unread_threads: HashSet::new(),
            read_mentions: HashSet::new(),
            show_old_stopped: false,
            show_new_agent: false,
            new_agent_name: String::new(),
            new_agent_machine: None,
            human_recipient: String::new(),
            human_message: String::new(),
            connection_error: None,
            agent_prompt: String::new(),
            last_thread_refresh: Instant::now(),
            exchange_limit: crouton_core::DEFAULT_THREAD_EXCHANGE_LIMIT,
            notice: None,
        };
        app.spawn_refresh();
        app
    }

    fn spawn_refresh(&self) {
        let server = self.server.clone();
        let sender = self.sender.clone();
        thread::spawn(move || {
            let client = match Client::builder().timeout(Duration::from_secs(5)).build() {
                Ok(client) => client,
                Err(_) => return,
            };
            loop {
                let result = fetch_snapshot(&client, &server);
                match result {
                    Ok(snapshot) => {
                        for agent in snapshot
                            .agents
                            .iter()
                            .filter(|agent| agent.status == AgentStatus::Running)
                        {
                            let Ok(token) = crouton_config::machine_token(&agent.machine_id) else {
                                continue;
                            };
                            let result = client
                                .post(format!("{server}/api/agents/{}/output", agent.id))
                                .bearer_auth(crouton_config::operator_token().unwrap_or_default())
                                .json(&json!({
                                    "machine_id": agent.machine_id,
                                    "machine_token": token,
                                }))
                                .send();
                            if let Ok(output) =
                                result.and_then(|response| response.error_for_status())
                                && let Ok(output) = output.json::<Value>()
                            {
                                let _ = sender.send(UiMessage::Output(agent.id.clone(), output));
                            }
                        }
                        if sender.send(UiMessage::Snapshot(snapshot)).is_err() {
                            return;
                        }
                    }
                    Err(error) => {
                        let _ = sender.send(UiMessage::Error(error));
                    }
                }
                thread::sleep(Duration::from_secs(2));
            }
        });
    }

    fn refresh_thread(&self, thread_id: String) {
        let server = self.server.clone();
        let sender = self.sender.clone();
        thread::spawn(move || {
            let Ok(client) = Client::builder().timeout(Duration::from_secs(5)).build() else {
                return;
            };
            if let Ok(thread) = fetch::<ThreadResponse>(
                &client,
                &format!("{server}/api/crumbs/threads/{thread_id}"),
            ) {
                let _ = sender.send(UiMessage::Thread(thread.thread, thread.messages));
            }
        });
    }

    fn send_json(&self, method: reqwest::Method, path: String, body: Value) {
        let server = self.server.clone();
        let sender = self.sender.clone();
        thread::spawn(move || {
            if let Ok(client) = Client::builder().timeout(Duration::from_secs(10)).build() {
                let result = client
                    .request(method, format!("{server}{path}"))
                    .bearer_auth(crouton_config::operator_token().unwrap_or_default())
                    .json(&body)
                    .send();
                let notice = match result {
                    Ok(response) => {
                        let status = response.status();
                        let body = response.text().unwrap_or_default();
                        if !status.is_success() {
                            Some(format!("Request failed ({status}): {body}"))
                        } else {
                            serde_json::from_str::<Value>(&body)
                                .ok()
                                .and_then(send_result_notice)
                        }
                    }
                    Err(error) => Some(error.to_string()),
                };
                if let Some(notice) = notice {
                    let _ = sender.send(UiMessage::Notice(notice));
                }
            }
        });
    }

    fn change_project(&mut self, step: isize) {
        if self.projects.is_empty() {
            self.selected_project = None;
            return;
        }
        let current = self
            .projects
            .iter()
            .position(|project| Some(&project.id) == self.selected_project.as_ref())
            .unwrap_or(0);
        let next = (current as isize + step).rem_euclid(self.projects.len() as isize) as usize;
        self.selected_project = Some(self.projects[next].id.clone());
        self.new_agent_machine = self.projects[next].default_machine_id.clone();
    }

    fn mark_thread_open(&mut self, thread_id: String) {
        self.unread_threads.remove(&thread_id);
        for mention in self
            .mentions
            .iter()
            .filter(|mention| mention.thread_id == thread_id)
        {
            self.read_mentions.insert(mention.crumb_id.clone());
        }
        self.selected_thread = Some(thread_id.clone());
        self.selected_agent = None;
        self.active_thread = None;
        self.last_thread_refresh = Instant::now();
        self.refresh_thread(thread_id);
    }

    fn show_sidebar(&mut self, ctx: &egui::Context) {
        egui::SidePanel::left("sidebar")
            .exact_width(tokens::SIDEBAR_WIDTH)
            .frame(egui::Frame::side_top_panel(&ctx.style()).fill(tokens::SIDEBAR))
            .show(ctx, |ui| {
                ui.add_space(tokens::SPACE_LARGE);
                ui.horizontal(|ui| {
                    ui.heading(
                        RichText::new("Crouton")
                            .size(tokens::FONT_HEADING_SIZE)
                            .color(tokens::TEXT)
                            .strong(),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui.button("＋ New Agent").clicked() {
                            self.show_new_agent = !self.show_new_agent;
                        }
                    });
                });
                ui.add_space(tokens::SPACE_LARGE);
                ui.separator();

                let unread = self.unread_threads.len();
                let crumb_title = if unread > 0 {
                    format!("Crumbs  {unread}")
                } else {
                    "Crumbs".to_owned()
                };
                if ui
                    .selectable_label(self.selected_thread.is_some(), crumb_title)
                    .clicked()
                {
                    self.selected_agent = None;
                    self.selected_thread = None;
                }

                ui.add_space(tokens::SPACE_SMALL);
                ui.label(
                    RichText::new("PROJECTS")
                        .size(tokens::FONT_LABEL_SIZE)
                        .color(tokens::MUTED),
                );
                ui.horizontal(|ui| {
                    if ui.small_button("‹").clicked() {
                        self.change_project(-1);
                    }
                    egui::ScrollArea::horizontal()
                        .id_salt("projects-horizontal")
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                for project in &self.projects {
                                    let selected =
                                        self.selected_project.as_deref() == Some(&project.id);
                                    if ui
                                        .selectable_label(
                                            selected,
                                            RichText::new(&project.name)
                                                .color(color_from_hex(&project.accent_color)),
                                        )
                                        .clicked()
                                    {
                                        self.selected_project = Some(project.id.clone());
                                        self.new_agent_machine = project.default_machine_id.clone();
                                    }
                                }
                            });
                        });
                    if ui.small_button("›").clicked() {
                        self.change_project(1);
                    }
                });

                ui.add_space(tokens::SPACE_SMALL);
                ui.label(
                    RichText::new("CHATS")
                        .size(tokens::FONT_LABEL_SIZE)
                        .color(tokens::MUTED),
                );
                let active_threads: Vec<_> = self
                    .threads
                    .iter()
                    .filter(|thread| {
                        self.selected_project
                            .as_ref()
                            .is_none_or(|project| thread.project_id.as_ref() == Some(project))
                    })
                    .cloned()
                    .collect();
                for thread in active_threads {
                    let unread = self.unread_threads.contains(&thread.id);
                    let label = if unread {
                        format!("● {}", thread.id)
                    } else {
                        thread.id.clone()
                    };
                    if ui
                        .selectable_label(
                            self.selected_thread.as_deref() == Some(&thread.id),
                            label,
                        )
                        .clicked()
                    {
                        self.mark_thread_open(thread.id);
                    }
                }

                ui.add_space(tokens::SPACE_SMALL);
                if self.show_new_agent {
                    self.new_agent_form(ui);
                    ui.separator();
                }

                ui.label(
                    RichText::new("RUNNING")
                        .size(tokens::FONT_LABEL_SIZE)
                        .color(tokens::MUTED),
                );
                let visible_agents = self.project_agents();
                let groups = group_agents(&visible_agents, unix_time());
                for agent in groups.running {
                    self.agent_row(ui, &agent, None);
                }
                ui.add_space(8.0);
                ui.label(
                    RichText::new("STOPPED")
                        .size(tokens::FONT_LABEL_SIZE)
                        .color(tokens::MUTED),
                );
                for agent in groups.stopped {
                    self.agent_row(ui, &agent, Some(stopped_age(agent.stopped_at, unix_time())));
                }
                if !groups.hidden_stopped.is_empty() {
                    if ui
                        .selectable_label(
                            self.show_old_stopped,
                            format!("See More... ({})", groups.hidden_stopped.len()),
                        )
                        .clicked()
                    {
                        self.show_old_stopped = !self.show_old_stopped;
                    }
                    if self.show_old_stopped {
                        for agent in groups.hidden_stopped {
                            self.agent_row(
                                ui,
                                &agent,
                                Some(stopped_age(agent.stopped_at, unix_time())),
                            );
                        }
                    }
                }
                ui.with_layout(Layout::bottom_up(Align::LEFT), |ui| {
                    ui.separator();
                    let online = self
                        .machines
                        .iter()
                        .filter(|machine| machine.online)
                        .count();
                    ui.label(
                        RichText::new(format!("{online}/{} machines online", self.machines.len()))
                            .small()
                            .color(tokens::MUTED),
                    );
                });
            });
    }

    fn new_agent_form(&mut self, ui: &mut egui::Ui) {
        ui.label(RichText::new("Start an agent").strong());
        ui.text_edit_singleline(&mut self.new_agent_name);
        egui::ComboBox::from_id_salt("new-agent-machine")
            .selected_text(
                self.new_agent_machine
                    .as_ref()
                    .and_then(|id| self.machines.iter().find(|machine| &machine.id == id))
                    .map(|machine| machine.name.as_str())
                    .unwrap_or("Choose machine"),
            )
            .show_ui(ui, |ui| {
                for machine in &self.machines {
                    ui.selectable_value(
                        &mut self.new_agent_machine,
                        Some(machine.id.clone()),
                        &machine.name,
                    );
                }
            });
        if ui.button("Start").clicked()
            && let Some(machine_id) = self.new_agent_machine.clone()
            && let Ok(token) = machine_token(&machine_id)
        {
            let project_id = self.selected_project.clone();
            let directory = project_id.as_ref().and_then(|project_id| {
                self.projects
                    .iter()
                    .find(|project| &project.id == project_id)
                    .and_then(|project| project.default_directory.clone())
            });
            self.send_json(
                reqwest::Method::POST,
                "/api/agents".to_owned(),
                json!({
                    "machine_id": machine_id,
                    "machine_token": token,
                    "name": if self.new_agent_name.trim().is_empty() {
                        None
                    } else {
                        Some(self.new_agent_name.trim())
                    },
                    "project_id": project_id,
                    "directory": directory,
                }),
            );
            self.new_agent_name.clear();
            self.show_new_agent = false;
        }
    }

    fn project_agents(&self) -> Vec<Agent> {
        self.agents
            .iter()
            .filter(|agent| {
                self.selected_project
                    .as_ref()
                    .is_none_or(|project| agent.project_id.as_ref() == Some(project))
            })
            .cloned()
            .collect()
    }

    fn agent_row(&mut self, ui: &mut egui::Ui, agent: &Agent, stopped: Option<String>) {
        let is_selected = self.selected_agent.as_deref() == Some(&agent.id);
        let name = match stopped {
            Some(age) => format!("{} · {age}", agent.name),
            None => agent.name.clone(),
        };
        ui.horizontal(|ui| {
            if ui.selectable_label(is_selected, name).clicked() {
                self.selected_agent = Some(agent.id.clone());
                self.selected_thread = None;
            }
            if ui
                .small_button(if agent.pinned { "★" } else { "☆" })
                .clicked()
            {
                self.send_json(
                    reqwest::Method::PUT,
                    format!("/api/agents/{}/pin", agent.id),
                    json!({ "pinned": !agent.pinned }),
                );
            }
        });
    }

    fn show_main(&mut self, ctx: &egui::Context) {
        egui::CentralPanel::default()
            .frame(egui::Frame::central_panel(&ctx.style()).fill(tokens::SURFACE))
            .show(ctx, |ui| {
                if let Some(agent_id) = &self.selected_agent {
                    self.agent_detail(ui, agent_id.clone());
                } else if let Some(thread_id) = &self.selected_thread {
                    self.thread_detail(ui, thread_id.clone());
                } else {
                    self.inbox(ui);
                }
            });
    }

    fn agent_detail(&mut self, ui: &mut egui::Ui, agent_id: String) {
        if let Some(agent) = self
            .agents
            .iter()
            .find(|agent| agent.id == agent_id)
            .cloned()
        {
            ui.heading(RichText::new(&agent.name).color(tokens::TEXT));
            ui.label(format!(
                "{} · {} · {} · {}",
                status_label(&agent.status),
                runtime_label(agent.runtime.as_deref()),
                self.machine_name(&agent.machine_id),
                self.project_name(agent.project_id.as_deref())
            ));
            if agent.status == AgentStatus::Stopped
                && let Some(reason) = &agent.stop_reason
            {
                ui.colored_label(Color32::LIGHT_RED, format!("Stopped: {reason}"));
            }
            if let Ok(machine_token) = machine_token(&agent.machine_id) {
                let (label, action) = if agent.status == AgentStatus::Running {
                    ("Stop", "stop")
                } else {
                    ("Restart", "restart")
                };
                if ui.button(label).clicked() {
                    self.send_json(
                        reqwest::Method::POST,
                        format!("/api/agents/{agent_id}/{action}"),
                        json!({
                            "machine_id": agent.machine_id,
                            "machine_token": machine_token,
                        }),
                    );
                }
            }
            ui.separator();
            for text in output_text(self.agent_outputs.get(&agent.id)) {
                ui.label(text);
            }
            ui.with_layout(Layout::bottom_up(Align::LEFT), |ui| {
                ui.horizontal(|ui| {
                    ui.add(
                        egui::TextEdit::singleline(&mut self.agent_prompt)
                            .font(egui::FontId::proportional(tokens::FONT_BODY_SIZE))
                            .hint_text("Send a prompt…")
                            .desired_width(f32::INFINITY),
                    );
                    if ui.button("Send").clicked() && !self.agent_prompt.trim().is_empty() {
                        if let Ok(machine_token) = machine_token(&agent.machine_id) {
                            self.send_json(
                                reqwest::Method::POST,
                                format!("/api/agents/{agent_id}/prompt"),
                                json!({
                                    "machine_id": agent.machine_id,
                                    "machine_token": machine_token,
                                    "prompt": self.agent_prompt.trim(),
                                }),
                            );
                        }
                        self.agent_prompt.clear();
                    }
                });
            });
        }
    }

    fn thread_detail(&mut self, ui: &mut egui::Ui, thread_id: String) {
        ui.horizontal(|ui| {
            ui.heading(RichText::new("Crumbs").color(tokens::TEXT));
            let muted = self
                .active_thread
                .as_ref()
                .is_some_and(|thread| thread.muted);
            if ui.button(if muted { "Unmute" } else { "Mute" }).clicked() {
                self.send_json(
                    reqwest::Method::PUT,
                    format!("/api/crumbs/threads/{thread_id}/mute"),
                    json!({ "muted": !muted }),
                );
            }
        });
        ui.label(format!(
            "Thread {thread_id} · {} / {} exchanges · {} participants",
            self.active_thread
                .as_ref()
                .map_or(self.thread_messages.len(), |thread| thread.exchange_count),
            self.exchange_limit,
            self.active_thread
                .as_ref()
                .map_or(0, |thread| thread.participants.len())
        ));
        ui.separator();
        egui::ScrollArea::vertical().show(ui, |ui| {
            for crumb in &self.thread_messages {
                ui.label(
                    RichText::new(format!(
                        "{} → {}  [#{}]",
                        crumb.sender,
                        crumb.recipient.as_deref().unwrap_or("everyone"),
                        crumb.exchange
                    ))
                    .strong(),
                );
                ui.label(&crumb.body);
                ui.add_space(8.0);
            }
        });
        ui.separator();
        ui.horizontal(|ui| {
            egui::ComboBox::from_id_salt("human-recipient")
                .selected_text(if self.human_recipient.is_empty() {
                    "Select agent"
                } else {
                    &self.human_recipient
                })
                .show_ui(ui, |ui| {
                    for agent in &self.agents {
                        ui.selectable_value(
                            &mut self.human_recipient,
                            agent.name.clone(),
                            &agent.name,
                        );
                    }
                });
            ui.text_edit_singleline(&mut self.human_message);
            if ui.button("Send").clicked()
                && !self.human_recipient.is_empty()
                && !self.human_message.trim().is_empty()
            {
                self.send_json(
                    reqwest::Method::POST,
                    "/api/crumbs/human".to_owned(),
                    json!({
                        "recipient": self.human_recipient,
                        "thread_id": thread_id,
                        "body": self.human_message.trim(),
                    }),
                );
                self.human_message.clear();
            }
        });
    }

    fn inbox(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.heading(RichText::new("Inbox").color(tokens::TEXT));
        });
        if let Some(error) = &self.connection_error {
            ui.colored_label(Color32::LIGHT_RED, error);
        }
        if let Some(notice) = &self.notice {
            ui.colored_label(tokens::ACCENT, notice);
        }
        ui.separator();
        egui::ScrollArea::vertical().show(ui, |ui| {
            let mut rows = self.feed.clone();
            rows.sort_by_key(|crumb| crumb.created_at);
            for crumb in &rows {
                ui.horizontal(|ui| {
                    if ui
                        .link(format!(
                            "{} → {}",
                            crumb.sender,
                            crumb.recipient.as_deref().unwrap_or("human")
                        ))
                        .clicked()
                    {
                        self.mark_thread_open(crumb.thread_id.clone());
                    }
                    ui.label(format!(
                        "machine {} · thread {} · exchange {}/{}",
                        crumb.machine_id.as_deref().unwrap_or("human"),
                        crumb.thread_id,
                        crumb.exchange,
                        self.exchange_limit
                    ));
                    if let Some(recipient) = &crumb.recipient
                        && crumb.sender != "human"
                        && ui.small_button("Revoke pair").clicked()
                    {
                        self.send_json(
                            reqwest::Method::PUT,
                            "/api/permissions".to_owned(),
                            json!({
                                "sender": crumb.sender,
                                "recipient": recipient,
                                "allowed": false,
                            }),
                        );
                    }
                });
                ui.label(&crumb.body);
                ui.add_space(6.0);
            }
            for approval in &self.approvals {
                ui.horizontal(|ui| {
                    ui.colored_label(
                        tokens::ACCENT,
                        format!(
                            "Approval · {} → {} · machine {} · thread {} · exchange {}/{}",
                            approval.crumb.sender,
                            approval.crumb.recipient.as_deref().unwrap_or("unknown"),
                            approval.crumb.machine_id.as_deref().unwrap_or("unknown"),
                            approval.crumb.thread_id,
                            approval.crumb.exchange,
                            self.exchange_limit,
                        ),
                    );
                    if ui.button("Approve").clicked() {
                        self.send_json(
                            reqwest::Method::POST,
                            format!("/api/crumbs/approvals/{}", approval.id),
                            json!({ "approved": true }),
                        );
                    }
                    if ui.button("Deny").clicked() {
                        self.send_json(
                            reqwest::Method::POST,
                            format!("/api/crumbs/approvals/{}", approval.id),
                            json!({ "approved": false }),
                        );
                    }
                });
                ui.label(&approval.crumb.body);
            }
            if self.feed.is_empty() && self.approvals.is_empty() {
                ui.label(RichText::new("No Crumbs yet").color(tokens::MUTED));
            }
        });
    }

    fn machine_name(&self, machine_id: &str) -> &str {
        self.machines
            .iter()
            .find(|machine| machine.id == machine_id)
            .map(|machine| machine.name.as_str())
            .unwrap_or("unknown machine")
    }

    fn project_name(&self, project_id: Option<&str>) -> &str {
        project_id
            .and_then(|id| self.projects.iter().find(|project| project.id == id))
            .map(|project| project.name.as_str())
            .unwrap_or("No project")
    }
}

impl eframe::App for CroutonApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        while let Ok(message) = self.receiver.try_recv() {
            match message {
                UiMessage::Snapshot(snapshot) => {
                    self.machines = snapshot.machines;
                    self.agents = snapshot.agents;
                    self.projects = snapshot.projects;
                    self.threads = snapshot.threads;
                    self.feed = snapshot.feed;
                    self.approvals = snapshot.approvals;
                    self.exchange_limit = snapshot.thread_exchange_limit;
                    self.mentions = snapshot.mentions;
                    for mention in &self.mentions {
                        if !self.read_mentions.contains(&mention.crumb_id)
                            && self.selected_thread.as_deref() != Some(&mention.thread_id)
                        {
                            self.unread_threads.insert(mention.thread_id.clone());
                        }
                    }
                    if let Some(thread_id) = &self.selected_thread {
                        self.thread_messages = self
                            .feed
                            .iter()
                            .filter(|crumb| &crumb.thread_id == thread_id)
                            .cloned()
                            .collect();
                    }
                    self.connection_error = None;
                }
                UiMessage::Thread(thread, messages) => {
                    self.active_thread = Some(thread);
                    self.thread_messages = messages;
                }
                UiMessage::Output(agent_id, output) => {
                    self.agent_outputs.insert(agent_id, output);
                }
                UiMessage::Error(error) => self.connection_error = Some(error),
                UiMessage::Notice(notice) => self.notice = Some(notice),
            }
        }
        if self.selected_thread.is_some()
            && self.last_thread_refresh.elapsed() >= Duration::from_secs(2)
        {
            if let Some(thread_id) = self.selected_thread.clone() {
                self.refresh_thread(thread_id);
            }
            self.last_thread_refresh = Instant::now();
        }
        let swipe = ctx.input(|input| input.raw_scroll_delta.x);
        if swipe.abs() > 25.0 {
            self.change_project(if swipe < 0.0 { 1 } else { -1 });
        }
        if ctx.input(|input| input.key_pressed(egui::Key::ArrowRight)) {
            self.change_project(1);
        }
        if ctx.input(|input| input.key_pressed(egui::Key::ArrowLeft)) {
            self.change_project(-1);
        }
        self.show_sidebar(ctx);
        self.show_main(ctx);
        ctx.request_repaint_after(Duration::from_millis(100));
    }
}

fn fetch_snapshot(client: &Client, server: &str) -> Result<Snapshot, String> {
    Ok(Snapshot {
        machines: fetch(client, &format!("{server}/api/machines"))?,
        agents: fetch(client, &format!("{server}/api/agents"))?,
        projects: fetch(client, &format!("{server}/api/projects"))?,
        threads: fetch(client, &format!("{server}/api/crumbs/threads"))?,
        feed: fetch(client, &format!("{server}/api/crumbs/feed"))?,
        mentions: fetch(client, &format!("{server}/api/crumbs/mentions"))?,
        approvals: fetch(client, &format!("{server}/api/crumbs/approvals"))?,
        thread_exchange_limit: fetch::<CroutonConfig>(client, &format!("{server}/api/config"))?
            .thread_exchange_limit,
    })
}

fn send_result_notice(result: Value) -> Option<String> {
    match result.as_str() {
        Some("NotReachable") => Some("Recipient is not reachable".to_owned()),
        Some("PermissionDenied") => Some("Crumb permission denied".to_owned()),
        Some("UnknownSender") => Some("Sender is not registered".to_owned()),
        _ if result.get("ApprovalDenied").is_some() => Some("Action was denied".to_owned()),
        _ if result.get("ThreadLimitReached").is_some() => {
            Some("Thread hit limit; continue in a new thread?".to_owned())
        }
        _ if result.get("ApprovalRequired").is_some() => {
            Some("Cross-machine action is waiting for approval".to_owned())
        }
        _ => None,
    }
}

fn fetch<T: DeserializeOwned>(client: &Client, url: &str) -> Result<T, String> {
    client
        .get(url)
        .bearer_auth(crouton_config::operator_token().unwrap_or_default())
        .send()
        .map_err(|error| error.to_string())?
        .error_for_status()
        .map_err(|error| error.to_string())?
        .json()
        .map_err(|error| error.to_string())
}

fn output_text(output: Option<&Value>) -> Vec<String> {
    let Some(turns) = output
        .and_then(|output| output.get("turns"))
        .and_then(Value::as_array)
    else {
        return Vec::new();
    };
    turns
        .iter()
        .flat_map(|turn| {
            let mut lines = Vec::new();
            if let Some(prompt) = turn.get("prompt").and_then(Value::as_str) {
                lines.push(format!("> {prompt}"));
            }
            if let Some(reply) = turn.get("reply").and_then(Value::as_str) {
                lines.push(reply.to_owned());
            }
            if let Some(error) = turn.get("error").and_then(Value::as_str) {
                lines.push(format!("Error: {error}"));
            }
            lines
        })
        .collect()
}

fn machine_token(machine_id: &str) -> Result<String, String> {
    crouton_config::machine_token(machine_id)
}

fn stopped_age(stopped_at: Option<Timestamp>, now: Timestamp) -> String {
    let hours = now.saturating_sub(stopped_at.unwrap_or(now)) / 3600;
    if hours >= 24 {
        format!("stopped {}d ago", hours / 24)
    } else {
        format!("stopped {hours}h ago")
    }
}

fn runtime_label(runtime: Option<&str>) -> &'static str {
    match runtime {
        Some("cursor") => "Cursor",
        Some("grok-build") => "Grok Build",
        Some("custom") => "Custom ACP",
        _ => "ACP",
    }
}

fn status_label(status: &AgentStatus) -> &'static str {
    match status {
        AgentStatus::Running => "running",
        AgentStatus::Stopped => "stopped",
    }
}

fn color_from_hex(hex: &str) -> Color32 {
    let hex = hex.trim_start_matches('#');
    if hex.len() == 6
        && let Ok(value) = u32::from_str_radix(hex, 16)
    {
        return Color32::from_rgb((value >> 16) as u8, (value >> 8) as u8, value as u8);
    }
    tokens::ACCENT
}

fn unix_time() -> Timestamp {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn main() -> eframe::Result<()> {
    let server =
        std::env::var("CROUTON_SERVER").unwrap_or_else(|_| "http://127.0.0.1:7400".to_owned());
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size(Vec2::new(1120.0, 760.0))
            .with_min_inner_size(Vec2::new(760.0, 480.0)),
        ..Default::default()
    };
    eframe::run_native(
        "Crouton",
        options,
        Box::new(move |_creation| Ok(Box::new(CroutonApp::new(server)))),
    )
}
