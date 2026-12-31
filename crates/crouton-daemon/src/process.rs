//! Agent process supervision: one ACP subprocess per running agent.
//!
//! Starting an agent spawns its ACP runtime (Cursor `agent acp`, Grok
//! Build `grok agent stdio`, or a custom command), runs `initialize` and
//! `session/new`, and keeps the session warm. A delivered Crumb is sent
//! as `session/prompt`; the streamed reply goes back through the bus.
//! Tool-permission requests from the agent are denied by default (the
//! `crouton-acp` default handler) until they are wired into the human
//! approval queue.

use crouton_acp::{AcpClient, AcpConfig, AcpError};
use crouton_core::Agent;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::Arc,
};
use tokio::sync::Mutex;

/// Which ACP runtime an agent runs on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AgentRuntime {
    Cursor,
    GrokBuild,
    Custom { program: String, args: Vec<String> },
}

impl AgentRuntime {
    /// Stored on the agent so restarts reuse the same runtime.
    pub fn label(&self) -> &'static str {
        match self {
            Self::Cursor => "cursor",
            Self::GrokBuild => "grok-build",
            Self::Custom { .. } => "custom",
        }
    }

    pub fn command_line(&self) -> Option<String> {
        match self {
            Self::Custom { program, args } => {
                let mut line = program.clone();
                for arg in args {
                    line.push(' ');
                    line.push_str(arg);
                }
                Some(line)
            }
            _ => None,
        }
    }

    fn config(&self, cwd: PathBuf) -> AcpConfig {
        match self {
            Self::Cursor => AcpConfig::cursor(cwd),
            Self::GrokBuild => AcpConfig::grok_build(cwd),
            Self::Custom { program, args } => AcpConfig::new(program.clone(), args.clone(), cwd),
        }
    }

    fn program(&self) -> &str {
        match self {
            Self::Cursor => "agent",
            Self::GrokBuild => "grok",
            Self::Custom { program, .. } => program,
        }
    }

    fn install_hint(&self) -> &'static str {
        match self {
            Self::Cursor => {
                "install the Cursor CLI and run `agent login`, or start the agent with --runtime grok-build"
            }
            Self::GrokBuild => {
                "install Grok Build and sign in, or start the agent with --runtime cursor"
            }
            Self::Custom { .. } => "check the command, or start the agent with --runtime cursor",
        }
    }
}

/// Parses a runtime choice from the CLI/API. `runtime` is `cursor` or
/// `grok-build`; `command` is a custom ACP command line (split on
/// whitespace, no shell quoting) and wins when both are given.
pub fn parse_runtime(
    runtime: Option<&str>,
    command: Option<&str>,
) -> Result<Option<AgentRuntime>, String> {
    if let Some(command) = command.filter(|command| !command.trim().is_empty()) {
        return Ok(Some(parse_command(command)?));
    }
    match runtime.map(str::trim).filter(|runtime| !runtime.is_empty()) {
        None => Ok(None),
        Some("cursor") => Ok(Some(AgentRuntime::Cursor)),
        Some("grok-build" | "grok") => Ok(Some(AgentRuntime::GrokBuild)),
        Some(other) => Err(format!(
            "unknown agent runtime `{other}` - use --runtime cursor, --runtime grok-build, or --agent-command \"<command>\""
        )),
    }
}

fn parse_command(command: &str) -> Result<AgentRuntime, String> {
    let mut parts = command.split_whitespace();
    let program = parts
        .next()
        .ok_or_else(|| "agent command is empty".to_owned())?
        .to_owned();
    Ok(AgentRuntime::Custom {
        program,
        args: parts.map(str::to_owned).collect(),
    })
}

fn on_path(program: &str) -> bool {
    let Some(paths) = std::env::var_os("PATH") else {
        return false;
    };
    std::env::split_paths(&paths).any(|dir| dir.join(program).is_file())
}

/// Picks the runtime for an agent start: the explicit choice first, then
/// the agent's recorded runtime (restarts), then
/// `CROUTON_AGENT_COMMAND` / `CROUTON_AGENT_RUNTIME`, then whichever of
/// Cursor / Grok Build is installed.
pub fn resolve_runtime(
    requested: Option<AgentRuntime>,
    recorded_label: Option<&str>,
    recorded_command: Option<&str>,
) -> Result<AgentRuntime, String> {
    if let Some(runtime) = requested {
        return Ok(runtime);
    }
    if let Some(runtime) = parse_runtime(recorded_label, recorded_command)? {
        return Ok(runtime);
    }
    if let Ok(command) = std::env::var("CROUTON_AGENT_COMMAND")
        && !command.trim().is_empty()
    {
        return parse_command(&command);
    }
    if let Ok(runtime) = std::env::var("CROUTON_AGENT_RUNTIME")
        && let Some(runtime) = parse_runtime(Some(&runtime), None)?
    {
        return Ok(runtime);
    }
    if on_path("agent") {
        return Ok(AgentRuntime::Cursor);
    }
    if on_path("grok") {
        return Ok(AgentRuntime::GrokBuild);
    }
    Err(
        "no ACP agent runtime found on PATH - install the Cursor CLI (`agent login`) \
         or Grok Build, then start the agent again (or pass --runtime / --agent-command)"
            .to_owned(),
    )
}

fn spawn_error(runtime: &AgentRuntime, error: &AcpError) -> String {
    match error {
        AcpError::Spawn { program, source } if source.kind() == std::io::ErrorKind::NotFound => {
            format!(
                "agent runtime `{program}` not found on PATH - {} and restart the agent; see the README quickstart",
                runtime.install_hint()
            )
        }
        other => format!(
            "could not start agent runtime `{}`: {other}",
            runtime.program()
        ),
    }
}

struct RunningAgent {
    client: Arc<Mutex<AcpClient>>,
    session_id: String,
    working_directory: PathBuf,
    runtime: AgentRuntime,
    /// Recent prompt/reply pairs and errors, newest last, for the app's
    /// agent detail and `crouton agent output`.
    output: Arc<std::sync::Mutex<Vec<Value>>>,
}

#[derive(Default)]
pub struct AgentProcesses {
    processes: Mutex<HashMap<String, RunningAgent>>,
}

impl AgentProcesses {
    pub fn new() -> Self {
        Self::default()
    }

    pub async fn start(
        &self,
        agent: &Agent,
        directory: Option<&Path>,
        runtime: AgentRuntime,
    ) -> Result<(), String> {
        if self.processes.lock().await.contains_key(&agent.id) {
            return Err("agent process is already running".to_owned());
        }
        let working_directory = directory
            .map(Path::to_owned)
            .unwrap_or(std::env::current_dir().map_err(|error| error.to_string())?);
        if !working_directory.is_dir() {
            return Err(format!(
                "agent working directory does not exist: {}",
                working_directory.display()
            ));
        }
        let config = runtime.config(working_directory.clone());
        let mut client = AcpClient::connect(&config)
            .await
            .map_err(|error| spawn_error(&runtime, &error))?;
        let session_id = match client.new_session().await {
            Ok(session_id) => session_id,
            Err(error) => {
                let reason = client.exit_reason().await;
                client.kill().await;
                return Err(match reason {
                    Some(reason) => format!(
                        "agent runtime `{}` {reason} before the session opened",
                        runtime.program()
                    ),
                    None => format!(
                        "agent runtime `{}` could not open a session: {error}",
                        runtime.program()
                    ),
                });
            }
        };
        self.processes.lock().await.insert(
            agent.id.clone(),
            RunningAgent {
                client: Arc::new(Mutex::new(client)),
                session_id,
                working_directory,
                runtime,
                output: Arc::new(std::sync::Mutex::new(Vec::new())),
            },
        );
        Ok(())
    }

    pub async fn stop(&self, agent_id: &str) -> Result<(), String> {
        let Some(process) = self.processes.lock().await.remove(agent_id) else {
            return Ok(());
        };
        process.client.lock().await.kill().await;
        Ok(())
    }

    pub async fn restart(
        &self,
        agent: &Agent,
        default_directory: Option<&Path>,
        runtime: AgentRuntime,
    ) -> Result<(), String> {
        let directory = self
            .processes
            .lock()
            .await
            .get(&agent.id)
            .map(|process| process.working_directory.clone())
            .or_else(|| default_directory.map(Path::to_owned));
        self.stop(&agent.id).await?;
        self.start(agent, directory.as_deref(), runtime).await
    }

    pub fn is_running(&self, agent_id: &str) -> bool {
        self.processes
            .try_lock()
            .is_ok_and(|processes| processes.contains_key(agent_id))
    }

    /// Sends one prompt turn to a running agent and returns its reply
    /// text. The turn is recorded for `output`.
    pub async fn prompt(&self, agent_id: &str, prompt: &str) -> Result<String, String> {
        let (client, session_id, output) = {
            let processes = self.processes.lock().await;
            let process = processes
                .get(agent_id)
                .ok_or_else(|| "agent process is not running on this daemon".to_owned())?;
            (
                Arc::clone(&process.client),
                process.session_id.clone(),
                Arc::clone(&process.output),
            )
        };
        let mut client = client.lock().await;
        if let Some(reason) = client.exit_reason().await {
            self.processes.lock().await.remove(agent_id);
            return Err(format!("{reason} - restart the agent"));
        }
        let result = client.prompt(&session_id, prompt).await;
        let record = |entry: Value| {
            if let Ok(mut output) = output.lock() {
                output.push(entry);
                if output.len() > 50 {
                    output.remove(0);
                }
            }
        };
        match result {
            Ok(outcome) => {
                record(json!({
                    "prompt": prompt,
                    "reply": outcome.text,
                    "stop_reason": outcome.stop_reason,
                    "permission_requests_denied": outcome.permission_requests,
                }));
                Ok(outcome.text)
            }
            Err(error) => {
                let reason = client.exit_reason().await;
                record(json!({ "prompt": prompt, "error": error.to_string() }));
                Err(match reason {
                    Some(reason) => format!("{reason} - restart the agent"),
                    None => format!("agent prompt failed: {error}"),
                })
            }
        }
    }

    pub async fn output(&self, agent_id: &str) -> Result<Value, String> {
        let processes = self.processes.lock().await;
        let process = processes
            .get(agent_id)
            .ok_or_else(|| "agent process is not running on this daemon".to_owned())?;
        let entries = process
            .output
            .lock()
            .map(|output| output.clone())
            .unwrap_or_default();
        Ok(json!({
            "runtime": process.runtime.label(),
            "session_id": process.session_id,
            "turns": entries,
        }))
    }

    /// Agents whose process has exited since start, with the reason.
    /// Callers mark them stopped so the app/CLI never show a dead agent
    /// as running.
    pub async fn reap_dead(&self) -> Vec<(String, String)> {
        let clients: Vec<(String, Arc<Mutex<AcpClient>>)> = self
            .processes
            .lock()
            .await
            .iter()
            .map(|(id, process)| (id.clone(), Arc::clone(&process.client)))
            .collect();
        let mut dead = Vec::new();
        for (agent_id, client) in clients {
            // Skip agents mid-prompt; their prompt path reports the death.
            let Ok(client) = client.try_lock() else {
                continue;
            };
            if let Some(reason) = client.exit_reason().await {
                dead.push((agent_id, reason));
            }
        }
        if !dead.is_empty() {
            let mut processes = self.processes.lock().await;
            for (agent_id, _) in &dead {
                processes.remove(agent_id);
            }
        }
        dead
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_runtime_choices() {
        assert_eq!(
            parse_runtime(Some("cursor"), None).unwrap(),
            Some(AgentRuntime::Cursor)
        );
        assert_eq!(
            parse_runtime(Some("grok-build"), None).unwrap(),
            Some(AgentRuntime::GrokBuild)
        );
        assert_eq!(
            parse_runtime(None, Some("python3 mock.py --fast")).unwrap(),
            Some(AgentRuntime::Custom {
                program: "python3".to_owned(),
                args: vec!["mock.py".to_owned(), "--fast".to_owned()],
            })
        );
        assert!(parse_runtime(Some("nope"), None).is_err());
        assert_eq!(parse_runtime(None, None).unwrap(), None);
    }

    #[test]
    fn recorded_runtime_wins_over_detection() {
        let runtime = resolve_runtime(None, Some("grok-build"), None).unwrap();
        assert_eq!(runtime, AgentRuntime::GrokBuild);
        let runtime = resolve_runtime(None, Some("custom"), Some("python3 mock.py")).unwrap();
        assert_eq!(runtime.label(), "custom");
        assert_eq!(runtime.command_line().as_deref(), Some("python3 mock.py"));
    }

    #[test]
    fn missing_binary_error_names_the_binary_and_fix() {
        let error = AcpError::Spawn {
            program: "agent".to_owned(),
            source: std::io::Error::from(std::io::ErrorKind::NotFound),
        };
        let message = spawn_error(&AgentRuntime::Cursor, &error);
        assert!(message.contains("`agent` not found on PATH"), "{message}");
        assert!(message.contains("agent login"), "{message}");
    }
}
