use crouton_core::Agent;
use reqwest::{Client, RequestBuilder};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    net::TcpListener,
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tokio::{process::Child, sync::Mutex, time::sleep};

struct RunningAgent {
    child: Child,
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
        let mut command = tokio::process::Command::new("opencode");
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
            .stderr(Stdio::null())
            .kill_on_drop(true);
        if let Some(path) = config_file.path() {
            command.env("OPENCODE_CONFIG", path);
        }
        let mut child = command
            .spawn()
            .map_err(|error| format!("could not start `opencode serve`: {error}"))?;

        let mut is_ready = false;
        for _ in 0..50 {
            if child
                .try_wait()
                .map_err(|error| error.to_string())?
                .is_some()
            {
                return Err("opencode server exited before becoming ready".to_owned());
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
            return Err("timed out waiting for opencode server health".to_owned());
        }

        let response = self
            .request(self.client.post(format!("{server_url}/session")))
            .json(&json!({ "title": format!("Crouton: {}", agent.name) }))
            .send()
            .await
            .map_err(|error| format!("could not create opencode session: {error}"))?;
        if !response.status().is_success() {
            let status = response.status();
            let _ = child.start_kill();
            return Err(format!("opencode session creation returned {status}"));
        }
        let session: Value = response
            .json()
            .await
            .map_err(|error| format!("invalid opencode session response: {error}"))?;
        let session_id = session
            .get("id")
            .and_then(Value::as_str)
            .ok_or_else(|| "opencode session response had no id".to_owned())?
            .to_owned();

        self.processes.lock().await.insert(
            agent.id.clone(),
            RunningAgent {
                child,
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
        kill_result.map_err(|error| format!("could not stop opencode server: {error}"))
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
            .map_err(|error| format!("could not send prompt to opencode: {error}"))?;
        if response.status().is_success() {
            Ok(())
        } else {
            Err(format!("opencode prompt returned {}", response.status()))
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
            .map_err(|error| format!("could not read opencode output: {error}"))?;
        if !response.status().is_success() {
            return Err(format!("opencode output returned {}", response.status()));
        }
        response.json().await.map_err(|error| error.to_string())
    }

    async fn session(&self, agent_id: &str) -> Result<(String, String), String> {
        self.processes
            .lock()
            .await
            .get(agent_id)
            .map(|process| (process.server_url.clone(), process.session_id.clone()))
            .ok_or_else(|| "agent process is not running on this daemon".to_owned())
    }

    fn request(&self, request: RequestBuilder) -> RequestBuilder {
        match &self.server_password {
            Some(password) => request.basic_auth("opencode", Some(password)),
            None => request,
        }
    }
}
