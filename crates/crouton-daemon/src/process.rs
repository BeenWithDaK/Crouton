use crouton_core::Agent;
use reqwest::{Client, RequestBuilder};
use serde_json::{Value, json};
use std::sync::Arc;
use std::{
    collections::HashMap,
    net::TcpListener,
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    process::Child,
    sync::Mutex,
    time::sleep,
};

/// The agent runtime binary the daemon spawns per agent. Overridable for
/// tests and alternate runtimes; the ACP launch path will replace this.
pub fn agent_command() -> String {
    std::env::var("CROUTON_AGENT_COMMAND").unwrap_or_else(|_| "opencode".to_owned())
}

fn spawn_error(command: &str, error: &std::io::Error) -> String {
    if error.kind() == std::io::ErrorKind::NotFound {
        format!(
            "agent runtime `{command}` not found on PATH - install it (or set              CROUTON_AGENT_COMMAND) and restart the agent; see the README quickstart"
        )
    } else {
        format!("could not start agent runtime `{command}`: {error}")
    }
}

fn exit_reason(status: std::process::ExitStatus, stderr_tail: &[String]) -> String {
    let mut reason = format!("agent process exited ({status})");
    if let Some(last) = stderr_tail.last() {
        reason.push_str(&format!(": {last}"));
    }
    reason
}

struct RunningAgent {
    child: Child,
    stderr_tail: Arc<std::sync::Mutex<Vec<String>>>,
    server_url: String,
    session_id: String,
    working_directory: PathBuf,
    config_file: Option<PathBuf>,
}

struct ConfigFile(Option<PathBuf>);

impl ConfigFile {
    fn new() -> Result<Self, String> {
        Ok(Self(crouton_config::materialize_effective_config()?))
    }

    fn path(&self) -> Option<&Path> {
        self.0.as_deref()
    }

    fn take(&mut self) -> Option<PathBuf> {
        self.0.take()
    }
}

impl Drop for ConfigFile {
    fn drop(&mut self) {
        if let Some(path) = &self.0 {
            let _ = std::fs::remove_file(path);
        }
    }
}

pub struct AgentProcesses {
    client: Client,
    server_password: Option<String>,
    processes: Mutex<HashMap<String, RunningAgent>>,
}

impl AgentProcesses {
    pub fn new() -> Result<Self, String> {
        let client = Client::builder()
            .timeout(Duration::from_secs(30))
            .build()
            .map_err(|error| error.to_string())?;
        Ok(Self {
            client,
            server_password: std::env::var("OPENCODE_SERVER_PASSWORD").ok(),
            processes: Mutex::new(HashMap::new()),
        })
    }

    pub async fn start(&self, agent: &Agent, directory: Option<&Path>) -> Result<(), String> {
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
        let listener = TcpListener::bind("127.0.0.1:0").map_err(|error| error.to_string())?;
        let port = listener
            .local_addr()
            .map_err(|error| error.to_string())?
            .port();
        drop(listener);
        let server_url = format!("http://127.0.0.1:{port}");
        let mut config_file = ConfigFile::new()?;
        let program = agent_command();
        let mut command = tokio::process::Command::new(&program);
        command
            .args([
                "serve",
                "--hostname",
                "127.0.0.1",
                "--port",
                &port.to_string(),
            ])
            .current_dir(&working_directory)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        if let Some(path) = config_file.path() {
            command.env("OPENCODE_CONFIG", path);
        }
        let mut child = command
            .spawn()
            .map_err(|error| spawn_error(&program, &error))?;
        // Keep the last stderr lines so an early exit can say why instead
        // of vanishing into /dev/null.
        let stderr_tail: Arc<std::sync::Mutex<Vec<String>>> =
            Arc::new(std::sync::Mutex::new(Vec::new()));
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

        let mut is_ready = false;
        for _ in 0..50 {
            if let Some(status) = child.try_wait().map_err(|error| error.to_string())? {
                // Give the stderr reader a moment to drain.
                sleep(Duration::from_millis(50)).await;
                let tail = stderr_tail.lock().map(|t| t.clone()).unwrap_or_default();
                return Err(format!(
                    "agent runtime `{program}` {} before becoming ready",
                    exit_reason(status, &tail)
                ));
            }
            if self
                .request(self.client.get(format!("{server_url}/global/health")))
                .send()
                .await
                .is_ok_and(|response| response.status().is_success())
            {
                is_ready = true;
                break;
            }
            sleep(Duration::from_millis(100)).await;
        }
        if !is_ready {
            let _ = child.start_kill();
            return Err("timed out waiting for agent server health".to_owned());
        }

        let response = self
            .request(self.client.post(format!("{server_url}/session")))
            .json(&json!({ "title": format!("Crouton: {}", agent.name) }))
            .send()
            .await
            .map_err(|error| format!("could not create agent session: {error}"))?;
        if !response.status().is_success() {
            let status = response.status();
            let _ = child.start_kill();
            return Err(format!("agent session creation returned {status}"));
        }
        let session: Value = response
            .json()
            .await
            .map_err(|error| format!("invalid agent session response: {error}"))?;
        let session_id = session
            .get("id")
            .and_then(Value::as_str)
            .ok_or_else(|| "agent session response had no id".to_owned())?
            .to_owned();

        self.processes.lock().await.insert(
            agent.id.clone(),
            RunningAgent {
                child,
                stderr_tail,
                server_url,
                session_id,
                working_directory,
                config_file: config_file.take(),
            },
        );
        Ok(())
    }

    pub async fn stop(&self, agent_id: &str) -> Result<(), String> {
        let Some(mut process) = self.processes.lock().await.remove(agent_id) else {
            return Ok(());
        };
        let _ = self
            .request(self.client.delete(format!(
                "{}/session/{}",
                process.server_url, process.session_id
            )))
            .send()
            .await;
        let kill_result = process.child.start_kill();
        let _ = process.child.wait().await;
        if let Some(path) = process.config_file {
            let _ = std::fs::remove_file(path);
        }
        kill_result.map_err(|error| format!("could not stop agent server: {error}"))
    }

    pub async fn restart(
        &self,
        agent: &Agent,
        default_directory: Option<&Path>,
    ) -> Result<(), String> {
        let directory = self
            .processes
            .lock()
            .await
            .get(&agent.id)
            .map(|process| process.working_directory.clone())
            .or_else(|| default_directory.map(Path::to_owned));
        self.stop(&agent.id).await?;
        self.start(agent, directory.as_deref()).await
    }

    pub async fn prompt(&self, agent_id: &str, prompt: &str) -> Result<(), String> {
        let (server_url, session_id) = self.session(agent_id).await?;
        let response = self
            .request(
                self.client
                    .post(format!("{server_url}/session/{session_id}/prompt_async")),
            )
            .json(&json!({ "parts": [{ "type": "text", "text": prompt }] }))
            .send()
            .await
            .map_err(|error| format!("could not send prompt to agent: {error}"))?;
        if response.status().is_success() {
            Ok(())
        } else {
            Err(format!("agent prompt returned {}", response.status()))
        }
    }

    pub async fn output(&self, agent_id: &str) -> Result<Value, String> {
        let (server_url, session_id) = self.session(agent_id).await?;
        let response = self
            .request(self.client.get(format!(
                "{server_url}/session/{session_id}/message?limit=100"
            )))
            .send()
            .await
            .map_err(|error| format!("could not read agent output: {error}"))?;
        if !response.status().is_success() {
            return Err(format!("agent output returned {}", response.status()));
        }
        response.json().await.map_err(|error| error.to_string())
    }

    /// Agents whose process has exited since start, with the reason.
    /// Callers mark them stopped so the app/CLI never show a dead agent
    /// as running.
    pub async fn reap_dead(&self) -> Vec<(String, String)> {
        let mut processes = self.processes.lock().await;
        let mut dead = Vec::new();
        processes.retain(|agent_id, process| match process.child.try_wait() {
            Ok(Some(status)) => {
                let tail = process
                    .stderr_tail
                    .lock()
                    .map(|t| t.clone())
                    .unwrap_or_default();
                dead.push((agent_id.clone(), exit_reason(status, &tail)));
                if let Some(path) = &process.config_file {
                    let _ = std::fs::remove_file(path);
                }
                false
            }
            _ => true,
        });
        dead
    }

    async fn session(&self, agent_id: &str) -> Result<(String, String), String> {
        let mut processes = self.processes.lock().await;
        let Some(process) = processes.get_mut(agent_id) else {
            return Err("agent process is not running on this daemon".to_owned());
        };
        if let Ok(Some(status)) = process.child.try_wait() {
            let tail = process
                .stderr_tail
                .lock()
                .map(|t| t.clone())
                .unwrap_or_default();
            let reason = exit_reason(status, &tail);
            processes.remove(agent_id);
            return Err(format!("{reason} - restart the agent"));
        }
        Ok((process.server_url.clone(), process.session_id.clone()))
    }

    fn request(&self, request: RequestBuilder) -> RequestBuilder {
        match &self.server_password {
            Some(password) => request.basic_auth("opencode", Some(password)),
            None => request,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_binary_error_names_the_binary() {
        let error = std::io::Error::from(std::io::ErrorKind::NotFound);
        let message = spawn_error("opencode", &error);
        assert!(
            message.contains("`opencode` not found on PATH"),
            "{message}"
        );
        assert!(message.contains("CROUTON_AGENT_COMMAND"), "{message}");
    }
}
