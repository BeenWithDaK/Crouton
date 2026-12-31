mod process;

use axum::{
    Json, Router,
    extract::{Path, State},
    http::{HeaderMap, StatusCode, header::AUTHORIZATION},
    response::{
        IntoResponse, Sse,
        sse::{Event, KeepAlive},
    },
    routing::{get, post, put},
};
use crouton_core::{Agent, Machine, Permission, Project, SendResult, Timestamp};
use crouton_hub::{Hub, HubError};
use futures_util::stream;
use parking_lot::Mutex;
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};
use std::{
    convert::Infallible,
    path::{Path as FsPath, PathBuf},
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};
use tokio::sync::broadcast;

#[derive(Clone)]
pub struct AppState {
    hub: Arc<Hub>,
    store: Arc<Store>,
    updates: broadcast::Sender<String>,
    processes: Arc<process::AgentProcesses>,
    operator_token: Arc<String>,
}

impl AppState {
    pub fn new(
        enrollment_token: String,
        operator_token: String,
        db_path: impl AsRef<FsPath>,
        exchange_limit: usize,
    ) -> Result<Self, String> {
        let store = Store::open(db_path)?;
        let hub = Hub::with_exchange_limit(enrollment_token, exchange_limit);
        hub.restore(
            store.load("machines")?,
            store.load("agents")?,
            store.load("projects")?,
            store.load("permissions")?,
            store.load_machine_tokens()?,
            unix_time(),
        );
        for agent in hub.agents() {
            store.save("agents", &agent.id, &agent)?;
        }
        let processes =
            process::AgentProcesses::new().map_err(|error| format!("process manager: {error}"))?;
        let (updates, _) = broadcast::channel(128);
        Ok(Self {
            hub: Arc::new(hub),
            store: Arc::new(store),
            updates,
            processes: Arc::new(processes),
            operator_token: Arc::new(operator_token),
        })
    }

    pub fn router(&self) -> Router {
        Router::new()
            .route("/health", get(health))
            .route("/api/config", get(config))
            .route("/api/machines/register", post(register_machine))
            .route("/api/machines", get(list_machines))
            .route("/api/machines/{machine_id}/heartbeat", post(heartbeat))
            .route("/api/agents", get(list_agents).post(start_agent))
            .route("/api/agents/{agent_id}/stop", post(stop_agent))
            .route("/api/agents/{agent_id}/restart", post(restart_agent))
            .route("/api/agents/{agent_id}/prompt", post(prompt_agent))
            .route("/api/agents/{agent_id}/output", post(agent_output))
            .route("/api/agents/{agent_id}/pin", put(pin_agent))
            .route("/api/projects", get(list_projects).post(create_project))
            .route("/api/permissions", put(set_permission))
            .route("/api/crumbs/send", post(send_crumb))
            .route("/api/crumbs/human", post(send_human_crumb))
            .route("/api/crumbs/feed", get(crumb_feed))
            .route("/api/crumbs/mentions", get(mentions))
            .route("/api/crumbs/approvals", get(approvals))
            .route(
                "/api/crumbs/approvals/{approval_id}",
                post(resolve_approval),
            )
            .route("/api/crumbs/threads", get(list_threads))
            .route("/api/crumbs/threads/{thread_id}", get(thread))
            .route("/api/crumbs/threads/{thread_id}/mute", put(mute_thread))
            .route("/api/events", get(events))
            .with_state(self.clone())
    }

    fn notify(&self, kind: &str, id: &str) {
        let payload = serde_json::json!({ "kind": kind, "id": id }).to_string();
        let _ = self.updates.send(payload);
    }
}

pub fn unix_time() -> Timestamp {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

#[derive(Debug)]
struct Store {
    connection: Mutex<Connection>,
}

impl Store {
    fn open(path: impl AsRef<FsPath>) -> Result<Self, String> {
        let path: PathBuf = path.as_ref().to_owned();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
        }
        let connection = Connection::open(path).map_err(|error| error.to_string())?;
        connection
            .execute_batch(
                "PRAGMA journal_mode = WAL;
                 CREATE TABLE IF NOT EXISTS machines (
                    id TEXT PRIMARY KEY NOT NULL,
                    data TEXT NOT NULL
                 );
                 CREATE TABLE IF NOT EXISTS agents (
                    id TEXT PRIMARY KEY NOT NULL,
                    data TEXT NOT NULL
                 );
                 CREATE TABLE IF NOT EXISTS projects (
                    id TEXT PRIMARY KEY NOT NULL,
                    data TEXT NOT NULL
                 );
                 CREATE TABLE IF NOT EXISTS permissions (
                    id TEXT PRIMARY KEY NOT NULL,
                    data TEXT NOT NULL
                 );
                 CREATE TABLE IF NOT EXISTS machine_tokens (
                    machine_id TEXT PRIMARY KEY NOT NULL,
                    digest TEXT NOT NULL
                 );",
            )
            .map_err(|error| error.to_string())?;
        Ok(Self {
            connection: Mutex::new(connection),
        })
    }

    fn save<T: Serialize>(&self, table: &str, id: &str, value: &T) -> Result<(), String> {
        let json = serde_json::to_string(value).map_err(|error| error.to_string())?;
        let query = match table {
            "machines" => "INSERT OR REPLACE INTO machines (id, data) VALUES (?1, ?2)",
            "agents" => "INSERT OR REPLACE INTO agents (id, data) VALUES (?1, ?2)",
            "projects" => "INSERT OR REPLACE INTO projects (id, data) VALUES (?1, ?2)",
            "permissions" => "INSERT OR REPLACE INTO permissions (id, data) VALUES (?1, ?2)",
            _ => return Err("unsupported storage table".to_owned()),
        };
        self.connection
            .lock()
            .execute(query, params![id, json])
            .map_err(|error| error.to_string())?;
        Ok(())
    }

    fn remove(&self, table: &str, id: &str) -> Result<(), String> {
        let query = match table {
            "permissions" => "DELETE FROM permissions WHERE id = ?1",
            _ => return Err("unsupported storage table".to_owned()),
        };
        self.connection
            .lock()
            .execute(query, params![id])
            .map_err(|error| error.to_string())?;
        Ok(())
    }

    fn save_machine_token(&self, machine_id: &str, digest: &str) -> Result<(), String> {
        self.connection
            .lock()
            .execute(
                "INSERT OR REPLACE INTO machine_tokens (machine_id, digest) VALUES (?1, ?2)",
                params![machine_id, digest],
            )
            .map_err(|error| error.to_string())?;
        Ok(())
    }

    fn load_machine_tokens(&self) -> Result<Vec<(String, String)>, String> {
        let connection = self.connection.lock();
        let mut statement = connection
            .prepare("SELECT machine_id, digest FROM machine_tokens")
            .map_err(|error| error.to_string())?;
        let rows = statement
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .map_err(|error| error.to_string())?;
        rows.map(|row| row.map_err(|error| error.to_string()))
            .collect()
    }

    fn load<T: serde::de::DeserializeOwned>(&self, table: &str) -> Result<Vec<T>, String> {
        let query = match table {
            "machines" => "SELECT data FROM machines",
            "agents" => "SELECT data FROM agents",
            "projects" => "SELECT data FROM projects",
            "permissions" => "SELECT data FROM permissions",
            _ => return Err("unsupported storage table".to_owned()),
        };
        let connection = self.connection.lock();
        let mut statement = connection
            .prepare(query)
            .map_err(|error| error.to_string())?;
        let rows = statement
            .query_map([], |row| row.get::<_, String>(0))
            .map_err(|error| error.to_string())?;
        rows.map(|row| {
            let json = row.map_err(|error| error.to_string())?;
            serde_json::from_str(&json).map_err(|error| error.to_string())
        })
        .collect()
    }
}

#[derive(Serialize)]
struct Health {
    status: &'static str,
}

#[derive(Serialize)]
struct CroutonConfig {
    thread_exchange_limit: usize,
}

async fn health() -> Json<Health> {
    Json(Health { status: "ok" })
}

async fn config(State(state): State<AppState>) -> Json<CroutonConfig> {
    Json(CroutonConfig {
        thread_exchange_limit: state.hub.exchange_limit(),
    })
}

#[derive(Deserialize)]
struct RegisterMachine {
    name: String,
    address: Option<String>,
    enrollment_token: String,
}

#[derive(Serialize)]
struct RegisterResponse {
    machine: Machine,
    machine_token: Option<String>,
}

async fn register_machine(
    State(state): State<AppState>,
    Json(input): Json<RegisterMachine>,
) -> Result<Json<RegisterResponse>, ApiError> {
    let registration = state
        .hub
        .register_machine(
            &input.name,
            input.address,
            &input.enrollment_token,
            unix_time(),
        )
        .map_err(ApiError::from)?;
    state
        .store
        .save("machines", &registration.machine.id, &registration.machine)
        .map_err(ApiError::internal)?;
    let token_digest = state
        .hub
        .machine_token_digest(&registration.machine.id)
        .ok_or_else(|| ApiError::internal("registered machine token missing".to_owned()))?;
    state
        .store
        .save_machine_token(&registration.machine.id, &token_digest)
        .map_err(ApiError::internal)?;
    state.notify("machine", &registration.machine.id);
    Ok(Json(RegisterResponse {
        machine: registration.machine,
        machine_token: registration.machine_token,
    }))
}

async fn list_machines(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Vec<Machine>>, ApiError> {
    require_operator(&headers, &state)?;
    Ok(Json(state.hub.machines(unix_time())))
}

#[derive(Deserialize)]
struct MachineAuth {
    token: String,
}

async fn heartbeat(
    State(state): State<AppState>,
    Path(machine_id): Path<String>,
    Json(input): Json<MachineAuth>,
) -> Result<Json<Machine>, ApiError> {
    let machine = state
        .hub
        .heartbeat(&machine_id, &input.token, unix_time())
        .map_err(ApiError::from)?;
    state
        .store
        .save("machines", &machine.id, &machine)
        .map_err(ApiError::internal)?;
    state.notify("machine", &machine.id);
    Ok(Json(machine))
}

async fn list_agents(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Vec<Agent>>, ApiError> {
    require_operator(&headers, &state)?;
    // Surface agents whose process died since start instead of showing
    // them as running forever.
    for (agent_id, reason) in state.processes.reap_dead().await {
        if let Ok(stopped) = state
            .hub
            .stop_agent_with_reason(&agent_id, unix_time(), Some(reason))
        {
            let _ = state.store.save("agents", &stopped.id, &stopped);
            state.notify("agent", &stopped.id);
        }
    }
    Ok(Json(state.hub.agents()))
}

#[derive(Deserialize)]
struct StartAgent {
    machine_id: String,
    machine_token: String,
    name: Option<String>,
    project_id: Option<String>,
    directory: Option<String>,
}

async fn start_agent(
    State(state): State<AppState>,
    Json(input): Json<StartAgent>,
) -> Result<Json<Agent>, ApiError> {
    let directory = input
        .directory
        .or_else(|| state.hub.project_directory(input.project_id.as_deref()));
    let name = match input.name {
        Some(name) => name,
        None => state.hub.generate_agent_name().ok_or_else(|| {
            ApiError::new(StatusCode::CONFLICT, "no generated agent names remain")
        })?,
    };
    let agent = state
        .hub
        .start_agent(
            &input.machine_id,
            &input.machine_token,
            name,
            input.project_id,
            unix_time(),
        )
        .map_err(ApiError::from)?;
    if let Err(error) = state
        .processes
        .start(&agent, directory.as_deref().map(std::path::Path::new))
        .await
    {
        let stopped = state
            .hub
            .stop_agent_with_reason(&agent.id, unix_time(), Some(error.clone()))
            .map_err(ApiError::from)?;
        state
            .store
            .save("agents", &stopped.id, &stopped)
            .map_err(ApiError::internal)?;
        state.notify("agent", &stopped.id);
        return Err(ApiError::new(StatusCode::BAD_GATEWAY, error));
    }
    state
        .store
        .save("agents", &agent.id, &agent)
        .map_err(ApiError::internal)?;
    state.notify("agent", &agent.id);
    Ok(Json(agent))
}

#[derive(Deserialize)]
struct AgentMachineAuth {
    machine_id: String,
    machine_token: String,
}

async fn stop_agent(
    State(state): State<AppState>,
    Path(agent_id): Path<String>,
    Json(input): Json<AgentMachineAuth>,
) -> Result<Json<Agent>, ApiError> {
    let now = unix_time();
    state
        .hub
        .authorize_agent_machine(&agent_id, &input.machine_id, &input.machine_token, now)
        .map_err(ApiError::from)?;
    let process_error = state.processes.stop(&agent_id).await.err();
    let agent = state
        .hub
        .stop_agent_on_machine(&agent_id, &input.machine_id, &input.machine_token, now)
        .map_err(ApiError::from)?;
    state
        .store
        .save("agents", &agent.id, &agent)
        .map_err(ApiError::internal)?;
    state.notify("agent", &agent.id);
    if let Some(error) = process_error {
        return Err(ApiError::new(StatusCode::BAD_GATEWAY, error));
    }
    Ok(Json(agent))
}

async fn restart_agent(
    State(state): State<AppState>,
    Path(agent_id): Path<String>,
    Json(input): Json<AgentMachineAuth>,
) -> Result<Json<Agent>, ApiError> {
    let now = unix_time();
    let previous = state
        .hub
        .authorize_agent_machine(&agent_id, &input.machine_id, &input.machine_token, now)
        .map_err(ApiError::from)?;
    let agent = state
        .hub
        .restart_agent_on_machine(&agent_id, &input.machine_id, &input.machine_token, now)
        .map_err(ApiError::from)?;
    let directory = state.hub.project_directory(previous.project_id.as_deref());
    if let Err(error) = state
        .processes
        .restart(&agent, directory.as_deref().map(std::path::Path::new))
        .await
    {
        let stopped = state
            .hub
            .stop_agent_with_reason(&agent.id, now, Some(error.clone()))
            .map_err(ApiError::from)?;
        state
            .store
            .save("agents", &stopped.id, &stopped)
            .map_err(ApiError::internal)?;
        state.notify("agent", &stopped.id);
        return Err(ApiError::new(StatusCode::BAD_GATEWAY, error));
    }
    state
        .store
        .save("agents", &agent.id, &agent)
        .map_err(ApiError::internal)?;
    state.notify("agent", &agent.id);
    Ok(Json(agent))
}

#[derive(Deserialize)]
struct AgentPrompt {
    machine_id: String,
    machine_token: String,
    prompt: String,
}

async fn prompt_agent(
    State(state): State<AppState>,
    Path(agent_id): Path<String>,
    Json(input): Json<AgentPrompt>,
) -> Result<StatusCode, ApiError> {
    state
        .hub
        .authorize_agent_machine(
            &agent_id,
            &input.machine_id,
            &input.machine_token,
            unix_time(),
        )
        .map_err(ApiError::from)?;
    state
        .processes
        .prompt(&agent_id, &input.prompt)
        .await
        .map_err(|error| ApiError::new(StatusCode::BAD_GATEWAY, error))?;
    state.notify("agent-output", &agent_id);
    Ok(StatusCode::ACCEPTED)
}

async fn agent_output(
    State(state): State<AppState>,
    Path(agent_id): Path<String>,
    Json(input): Json<AgentMachineAuth>,
) -> Result<Json<serde_json::Value>, ApiError> {
    state
        .hub
        .authorize_agent_machine(
            &agent_id,
            &input.machine_id,
            &input.machine_token,
            unix_time(),
        )
        .map_err(ApiError::from)?;
    let output = state
        .processes
        .output(&agent_id)
        .await
        .map_err(|error| ApiError::new(StatusCode::BAD_GATEWAY, error))?;
    Ok(Json(output))
}

#[derive(Deserialize)]
struct PinAgent {
    pinned: bool,
}

async fn pin_agent(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(agent_id): Path<String>,
    Json(input): Json<PinAgent>,
) -> Result<Json<Agent>, ApiError> {
    require_operator(&headers, &state)?;
    let agent = state
        .hub
        .set_agent_pinned(&agent_id, input.pinned)
        .map_err(ApiError::from)?;
    state
        .store
        .save("agents", &agent.id, &agent)
        .map_err(ApiError::internal)?;
    state.notify("agent", &agent.id);
    Ok(Json(agent))
}

#[derive(Deserialize)]
struct CreateProject {
    name: String,
    accent_color: String,
    default_machine_id: Option<String>,
    default_directory: Option<String>,
}

async fn create_project(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(input): Json<CreateProject>,
) -> Result<Json<Project>, ApiError> {
    require_operator(&headers, &state)?;
    let project = state.hub.create_project(
        input.name,
        input.accent_color,
        input.default_machine_id,
        input.default_directory,
    );
    state
        .store
        .save("projects", &project.id, &project)
        .map_err(ApiError::internal)?;
    state.notify("project", &project.id);
    Ok(Json(project))
}

async fn list_projects(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Vec<Project>>, ApiError> {
    require_operator(&headers, &state)?;
    Ok(Json(state.hub.projects()))
}

#[derive(Deserialize)]
struct PermissionUpdate {
    sender: String,
    recipient: String,
    allowed: bool,
}

async fn set_permission(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(input): Json<PermissionUpdate>,
) -> Result<StatusCode, ApiError> {
    require_operator(&headers, &state)?;
    state
        .hub
        .set_permission(&input.sender, &input.recipient, input.allowed);
    let permission_id = serde_json::to_string(&(&input.sender, &input.recipient))
        .map_err(|error| ApiError::internal(error.to_string()))?;
    if input.allowed {
        state
            .store
            .save(
                "permissions",
                &permission_id,
                &Permission {
                    sender: input.sender.clone(),
                    recipient: input.recipient.clone(),
                    allowed: true,
                },
            )
            .map_err(ApiError::internal)?;
    } else {
        state
            .store
            .remove("permissions", &permission_id)
            .map_err(ApiError::internal)?;
    }
    state.notify("permission", &input.sender);
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct SendCrumb {
    machine_id: String,
    machine_token: String,
    sender: String,
    recipient: String,
    thread_id: String,
    body: String,
    is_action: bool,
}

async fn send_crumb(
    State(state): State<AppState>,
    Json(input): Json<SendCrumb>,
) -> Result<Json<SendResult>, ApiError> {
    let result = state
        .hub
        .send_crumb_from_machine(
            &input.machine_id,
            &input.machine_token,
            &input.sender,
            &input.recipient,
            &input.thread_id,
            &input.body,
            input.is_action,
            unix_time(),
        )
        .map_err(ApiError::from)?;
    state.notify("crumb", &input.thread_id);
    Ok(Json(result))
}

#[derive(Deserialize)]
struct HumanCrumb {
    recipient: String,
    thread_id: String,
    body: String,
}

async fn send_human_crumb(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(input): Json<HumanCrumb>,
) -> Result<Json<SendResult>, ApiError> {
    require_operator(&headers, &state)?;
    let result =
        state
            .hub
            .send_human_crumb(&input.recipient, &input.thread_id, &input.body, unix_time());
    state.notify("crumb", &input.thread_id);
    Ok(Json(result))
}

async fn crumb_feed(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Vec<crouton_core::Crumb>>, ApiError> {
    require_operator(&headers, &state)?;
    Ok(Json(state.hub.feed()))
}

async fn mentions(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Vec<crouton_core::MentionNotification>>, ApiError> {
    require_operator(&headers, &state)?;
    Ok(Json(state.hub.mentions()))
}

async fn approvals(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Vec<crouton_core::ApprovalRequest>>, ApiError> {
    require_operator(&headers, &state)?;
    Ok(Json(state.hub.approvals()))
}

async fn list_threads(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Vec<crouton_core::Thread>>, ApiError> {
    require_operator(&headers, &state)?;
    Ok(Json(state.hub.threads()))
}

#[derive(Deserialize)]
struct ApprovalDecision {
    approved: bool,
}

async fn resolve_approval(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(approval_id): Path<String>,
    Json(input): Json<ApprovalDecision>,
) -> Result<Json<Option<SendResult>>, ApiError> {
    require_operator(&headers, &state)?;
    let result = state
        .hub
        .resolve_approval(&approval_id, input.approved)
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "approval not found"))?;
    state.notify("approval", &approval_id);
    Ok(Json(Some(result)))
}

async fn thread(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(thread_id): Path<String>,
) -> Result<Json<ThreadResponse>, ApiError> {
    require_operator(&headers, &state)?;
    let thread = state
        .hub
        .thread(&thread_id)
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "thread not found"))?;
    Ok(Json(ThreadResponse {
        thread,
        messages: state.hub.thread_messages(&thread_id),
    }))
}

#[derive(Serialize)]
struct ThreadResponse {
    thread: crouton_core::Thread,
    messages: Vec<crouton_core::Crumb>,
}

#[derive(Deserialize)]
struct MuteThread {
    muted: bool,
}

async fn mute_thread(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(thread_id): Path<String>,
    Json(input): Json<MuteThread>,
) -> Result<StatusCode, ApiError> {
    require_operator(&headers, &state)?;
    if !state.hub.set_thread_muted(&thread_id, input.muted) {
        return Err(ApiError::new(StatusCode::NOT_FOUND, "thread not found"));
    }
    state.notify("thread", &thread_id);
    Ok(StatusCode::NO_CONTENT)
}

async fn events(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Sse<impl futures_util::Stream<Item = Result<Event, Infallible>>>, ApiError> {
    require_operator(&headers, &state)?;
    let receiver = state.updates.subscribe();
    let stream = stream::unfold(receiver, |mut receiver| async move {
        match receiver.recv().await {
            Ok(data) => Some((Ok(Event::default().data(data)), receiver)),
            Err(broadcast::error::RecvError::Lagged(_)) => Some((
                Ok(Event::default().event("resync").data("refresh")),
                receiver,
            )),
            Err(broadcast::error::RecvError::Closed) => None,
        }
    });
    Ok(Sse::new(stream).keep_alive(KeepAlive::default()))
}

fn require_operator(headers: &HeaderMap, state: &AppState) -> Result<(), ApiError> {
    let expected = format!("{} {}", "Bearer", state.operator_token.as_str());
    let authorized = headers
        .get(AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| constant_time_eq(value.as_bytes(), expected.as_bytes()));
    if authorized {
        Ok(())
    } else {
        Err(ApiError::new(
            StatusCode::UNAUTHORIZED,
            "operator authorization required",
        ))
    }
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

#[derive(Debug)]
struct ApiError {
    status: StatusCode,
    message: String,
}

impl ApiError {
    fn new(status: StatusCode, message: impl Into<String>) -> Self {
        Self {
            status,
            message: message.into(),
        }
    }

    fn internal(message: String) -> Self {
        Self::new(StatusCode::INTERNAL_SERVER_ERROR, message)
    }
}

impl From<HubError> for ApiError {
    fn from(error: HubError) -> Self {
        let status = match error {
            HubError::InvalidEnrollmentToken | HubError::InvalidMachineToken => {
                StatusCode::UNAUTHORIZED
            }
            HubError::UnknownMachine | HubError::UnknownAgent => StatusCode::NOT_FOUND,
            HubError::DuplicateMachineName | HubError::DuplicateAgentName => StatusCode::CONFLICT,
        };
        Self::new(status, format!("{error:?}"))
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> axum::response::Response {
        (self.status, self.message).into_response()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn operator_routes_require_matching_bearer_token() {
        let state = AppState {
            hub: Arc::new(Hub::new("enrollment")),
            store: Arc::new(Store::open(":memory:").unwrap()),
            updates: broadcast::channel(1).0,
            processes: Arc::new(process::AgentProcesses::new().unwrap()),
            operator_token: Arc::new("test-token".to_owned()),
        };
        assert_eq!(
            require_operator(&HeaderMap::new(), &state)
                .unwrap_err()
                .status,
            StatusCode::UNAUTHORIZED
        );
        let mut headers = HeaderMap::new();
        headers.insert(
            AUTHORIZATION,
            format!("{} {}", "Bearer", "test-token").parse().unwrap(),
        );
        assert!(require_operator(&headers, &state).is_ok());
        headers.insert(
            AUTHORIZATION,
            format!("{} {}", "Bearer", "wrong-token").parse().unwrap(),
        );
        assert_eq!(
            require_operator(&headers, &state).unwrap_err().status,
            StatusCode::UNAUTHORIZED
        );
    }

    #[test]
    fn sqlite_store_persists_machine_agent_and_project_json() {
        let temp_dir = std::env::temp_dir().join(format!("crouton-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&temp_dir).unwrap();
        let path = temp_dir.join("state.sqlite3");
        let store = Store::open(&path).unwrap();
        let machine = Machine {
            id: "machine-1".into(),
            name: "test-machine".into(),
            address: None,
            online: true,
            last_seen_at: 1,
        };
        store.save("machines", &machine.id, &machine).unwrap();
        let stored: String = store
            .connection
            .lock()
            .query_row(
                "SELECT data FROM machines WHERE id = ?1",
                params![machine.id],
                |row| row.get(0),
            )
            .unwrap();
        let decoded: Machine = serde_json::from_str(&stored).unwrap();
        assert_eq!(decoded, machine);
        drop(store);
        std::fs::remove_dir_all(temp_dir).unwrap();
    }

    #[test]
    fn sqlite_store_persists_only_machine_token_digests() {
        let store = Store::open(":memory:").unwrap();
        store
            .save_machine_token("machine-1", "hashed-token-value")
            .unwrap();
        assert_eq!(
            store.load_machine_tokens().unwrap(),
            vec![("machine-1".to_owned(), "hashed-token-value".to_owned())]
        );
    }
}
