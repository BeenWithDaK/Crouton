use crate::permission::{
    DenyAllPermissions, PermissionHandler, PermissionOption, PermissionRequest,
};
use serde_json::{Value, json};
use std::{
    path::PathBuf,
    process::Stdio,
    sync::{Arc, Mutex as StdMutex},
    time::Duration,
};
use thiserror::Error;
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines},
    process::{Child, ChildStdin, ChildStdout, Command},
    time::timeout,
};

/// ACP protocol version this adapter speaks.
const PROTOCOL_VERSION: u64 = 1;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(600);

#[derive(Debug, Error)]
pub enum AcpError {
    #[error("could not start ACP agent `{program}`: {source}")]
    Spawn {
        program: String,
        #[source]
        source: std::io::Error,
    },
    #[error("ACP agent I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("ACP agent closed its output before answering {method}")]
    Closed { method: &'static str },
    #[error("ACP agent did not answer {method} within {seconds}s")]
    Timeout { method: &'static str, seconds: u64 },
    #[error("ACP agent returned an error for {method}: {message}")]
    Rpc {
        method: &'static str,
        message: String,
    },
    #[error("malformed ACP message: {0}")]
    Malformed(String),
}

/// How to launch an ACP agent subprocess.
#[derive(Clone, Debug)]
pub struct AcpConfig {
    pub program: String,
    pub args: Vec<String>,
    /// Working directory for the agent process and its sessions.
    pub cwd: PathBuf,
    /// If set, sent as `authenticate` with this method id after
    /// `initialize`. Most agents are logged in ahead of time (for example
    /// `agent login` for Cursor), so this is usually `None`.
    pub auth_method: Option<String>,
}

impl AcpConfig {
    pub fn new(program: impl Into<String>, args: Vec<String>, cwd: PathBuf) -> Self {
        Self {
            program: program.into(),
            args,
            cwd,
            auth_method: None,
        }
    }

    /// Cursor CLI as an ACP agent: `agent acp`.
    pub fn cursor(cwd: PathBuf) -> Self {
        Self::new("agent", vec!["acp".to_owned()], cwd)
    }

    /// Grok Build as an ACP agent: `grok agent stdio`.
    pub fn grok_build(cwd: PathBuf) -> Self {
        Self::new("grok", vec!["agent".to_owned(), "stdio".to_owned()], cwd)
    }

    pub fn with_auth_method(mut self, method_id: impl Into<String>) -> Self {
        self.auth_method = Some(method_id.into());
        self
    }
}

/// The result of one `session/prompt` turn.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PromptOutcome {
    /// Agent message text, concatenated from streamed `session/update`s.
    pub text: String,
    /// ACP stop reason, e.g. `end_turn`, `cancelled`, `max_tokens`.
    pub stop_reason: String,
    /// How many `session/request_permission` requests were answered.
    pub permission_requests: usize,
}

/// A running ACP agent subprocess, spoken to over stdio JSON-RPC 2.0.
pub struct AcpClient {
    child: Arc<tokio::sync::Mutex<Child>>,
    program: String,
    stderr_tail: Arc<StdMutex<Vec<String>>>,
    stdin: ChildStdin,
    stdout: Lines<BufReader<ChildStdout>>,
    next_id: u64,
    cwd: PathBuf,
    permissions: Arc<dyn PermissionHandler>,
    /// Agent info from the `initialize` response, if it sent any.
    pub agent_info: Option<Value>,
}

impl AcpClient {
    /// Spawns the agent and runs `initialize` (plus `authenticate` when
    /// configured). Permission requests are denied by default.
    pub async fn connect(config: &AcpConfig) -> Result<Self, AcpError> {
        Self::connect_with_permissions(config, Arc::new(DenyAllPermissions)).await
    }

    pub async fn connect_with_permissions(
        config: &AcpConfig,
        permissions: Arc<dyn PermissionHandler>,
    ) -> Result<Self, AcpError> {
        let mut child = Command::new(&config.program)
            .args(&config.args)
            .current_dir(&config.cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(|source| AcpError::Spawn {
                program: config.program.clone(),
                source,
            })?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| AcpError::Malformed("agent stdin unavailable".to_owned()))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| AcpError::Malformed("agent stdout unavailable".to_owned()))?;
        // Keep the last stderr lines so a process that dies can say why
        // instead of vanishing into the daemon's own stderr.
        let stderr_tail: Arc<StdMutex<Vec<String>>> = Arc::new(StdMutex::new(Vec::new()));
        if let Some(stderr) = child.stderr.take() {
            let tail = Arc::clone(&stderr_tail);
            tokio::spawn(async move {
                let mut lines = BufReader::new(stderr).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    if let Ok(mut tail) = tail.lock() {
                        tail.push(line);
                        if tail.len() > 20 {
                            tail.remove(0);
                        }
                    }
                }
            });
        }
        let mut client = Self {
            child: Arc::new(tokio::sync::Mutex::new(child)),
            program: config.program.clone(),
            stderr_tail,
            stdin,
            stdout: BufReader::new(stdout).lines(),
            next_id: 0,
            cwd: config.cwd.clone(),
            permissions,
            agent_info: None,
        };
        let init = client
            .request(
                "initialize",
                json!({
                    "protocolVersion": PROTOCOL_VERSION,
                    "clientCapabilities": {},
                    "clientInfo": { "name": "crouton", "version": env!("CARGO_PKG_VERSION") },
                }),
            )
            .await?;
        client.agent_info = init.get("agentInfo").cloned();
        if let Some(method_id) = &config.auth_method {
            client
                .request("authenticate", json!({ "methodId": method_id }))
                .await?;
        }
        Ok(client)
    }

    /// Opens a session in the configured working directory.
    pub async fn new_session(&mut self) -> Result<String, AcpError> {
        let cwd = self.cwd.to_string_lossy().into_owned();
        let result = self
            .request("session/new", json!({ "cwd": cwd, "mcpServers": [] }))
            .await?;
        result
            .get("sessionId")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .ok_or_else(|| AcpError::Malformed("session/new response had no sessionId".to_owned()))
    }

    /// Sends one prompt turn and collects the streamed reply text.
    pub async fn prompt(
        &mut self,
        session_id: &str,
        text: &str,
    ) -> Result<PromptOutcome, AcpError> {
        let mut outcome = PromptOutcome::default();
        let result = self
            .request_collecting(
                "session/prompt",
                json!({
                    "sessionId": session_id,
                    "prompt": [{ "type": "text", "text": text }],
                }),
                &mut outcome,
            )
            .await?;
        outcome.stop_reason = result
            .get("stopReason")
            .and_then(Value::as_str)
            .unwrap_or("end_turn")
            .to_owned();
        Ok(outcome)
    }

    /// The program this client launched, e.g. `agent` or `grok`.
    pub fn program(&self) -> &str {
        &self.program
    }

    /// Last lines the agent wrote to stderr, oldest first.
    pub fn stderr_tail(&self) -> Vec<String> {
        self.stderr_tail
            .lock()
            .map(|tail| tail.clone())
            .unwrap_or_default()
    }

    /// If the agent process has exited, why: exit status plus its last
    /// stderr line when it left one. `None` while it is still running.
    /// Safe to call while a prompt is in flight.
    pub async fn exit_reason(&self) -> Option<String> {
        let status = self.child.lock().await.try_wait().ok()??;
        // Give the stderr reader a moment to drain.
        tokio::time::sleep(Duration::from_millis(50)).await;
        let mut reason = format!("agent process exited ({status})");
        if let Some(last) = self.stderr_tail().last() {
            reason.push_str(&format!(": {last}"));
        }
        Some(reason)
    }

    /// Ends the agent subprocess.
    pub async fn shutdown(self) {
        let _ = self.child.lock().await.kill().await;
    }

    /// Kills the agent subprocess without consuming the client.
    pub async fn kill(&self) {
        let _ = self.child.lock().await.kill().await;
    }

    async fn request(&mut self, method: &'static str, params: Value) -> Result<Value, AcpError> {
        let mut sink = PromptOutcome::default();
        self.request_collecting(method, params, &mut sink).await
    }

    /// Sends a request and reads messages until its response arrives,
    /// handling streamed updates and agent-to-client requests on the way.
    async fn request_collecting(
        &mut self,
        method: &'static str,
        params: Value,
        outcome: &mut PromptOutcome,
    ) -> Result<Value, AcpError> {
        self.next_id += 1;
        let id = self.next_id;
        self.write_message(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        }))
        .await?;
        loop {
            let line = timeout(REQUEST_TIMEOUT, self.stdout.next_line())
                .await
                .map_err(|_| AcpError::Timeout {
                    method,
                    seconds: REQUEST_TIMEOUT.as_secs(),
                })??
                .ok_or(AcpError::Closed { method })?;
            if line.trim().is_empty() {
                continue;
            }
            let message: Value = serde_json::from_str(&line)
                .map_err(|error| AcpError::Malformed(format!("{error}: {line}")))?;
            match (
                message.get("id"),
                message.get("method").and_then(Value::as_str),
            ) {
                // Agent-to-client request.
                (Some(request_id), Some(agent_method)) => {
                    self.answer_agent_request(request_id.clone(), agent_method, &message, outcome)
                        .await?;
                }
                // Notification.
                (None, Some("session/update")) => collect_update(&message, outcome),
                (None, Some(_)) => {}
                // Response to our request.
                (Some(response_id), None) if response_id.as_u64() == Some(id) => {
                    if let Some(error) = message.get("error") {
                        let text = error
                            .get("message")
                            .and_then(Value::as_str)
                            .unwrap_or("unknown error")
                            .to_owned();
                        return Err(AcpError::Rpc {
                            method,
                            message: text,
                        });
                    }
                    return Ok(message.get("result").cloned().unwrap_or(Value::Null));
                }
                _ => {}
            }
        }
    }

    async fn answer_agent_request(
        &mut self,
        id: Value,
        method: &str,
        message: &Value,
        outcome: &mut PromptOutcome,
    ) -> Result<(), AcpError> {
        if method != "session/request_permission" {
            // We advertise no client capabilities (no fs, no terminal), so
            // anything else is refused rather than faked.
            return self
                .write_message(&json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "error": { "code": -32601, "message": format!("crouton does not support {method}") },
                }))
                .await;
        }
        outcome.permission_requests += 1;
        let params = message.get("params").cloned().unwrap_or(Value::Null);
        let request = PermissionRequest {
            session_id: params
                .get("sessionId")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
            tool_call: params.get("toolCall").cloned().unwrap_or(Value::Null),
            options: params
                .get("options")
                .and_then(Value::as_array)
                .map(|options| {
                    options
                        .iter()
                        .filter_map(|option| {
                            Some(PermissionOption {
                                option_id: option.get("optionId")?.as_str()?.to_owned(),
                                name: option
                                    .get("name")
                                    .and_then(Value::as_str)
                                    .unwrap_or_default()
                                    .to_owned(),
                                kind: option.get("kind")?.as_str()?.to_owned(),
                            })
                        })
                        .collect()
                })
                .unwrap_or_default(),
        };
        let decision = self.permissions.decide(&request);
        let outcome_json = match decision.option_kind() {
            Some(kind) => match request.options.iter().find(|option| option.kind == kind) {
                Some(option) => json!({ "outcome": "selected", "optionId": option.option_id }),
                // The agent did not offer that kind; cancel rather than
                // silently picking something more permissive.
                None => json!({ "outcome": "cancelled" }),
            },
            None => json!({ "outcome": "cancelled" }),
        };
        self.write_message(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": { "outcome": outcome_json },
        }))
        .await
    }

    async fn write_message(&mut self, message: &Value) -> Result<(), AcpError> {
        let mut line = serde_json::to_string(message)
            .map_err(|error| AcpError::Malformed(error.to_string()))?;
        line.push('\n');
        self.stdin.write_all(line.as_bytes()).await?;
        self.stdin.flush().await?;
        Ok(())
    }
}

fn collect_update(message: &Value, outcome: &mut PromptOutcome) {
    let Some(update) = message.pointer("/params/update") else {
        return;
    };
    if update.get("sessionUpdate").and_then(Value::as_str) != Some("agent_message_chunk") {
        return;
    }
    if let Some(text) = update.pointer("/content/text").and_then(Value::as_str) {
        outcome.text.push_str(text);
    }
}
