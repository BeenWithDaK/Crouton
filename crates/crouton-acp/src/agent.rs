use crate::{AcpClient, AcpConfig, AcpError, PermissionHandler};
use crouton_core::{Crumb, CrumbsBus, SendResult, Timestamp};
use std::sync::Arc;
use thiserror::Error;

/// Errors returned while answering a Crumb with an ACP agent.
#[derive(Debug, Error)]
pub enum AgentError {
    #[error("agent {agent} is not permitted to reply to {sender}")]
    PermissionDenied { agent: String, sender: String },
    #[error("thread {thread_id} reached its {limit}-exchange cap")]
    ThreadCapReached { thread_id: String, limit: usize },
    #[error("crumb bus rejected the ACP agent reply: {0:?}")]
    SendRejected(Box<SendResult>),
    #[error("ACP agent returned an empty reply")]
    EmptyReply,
    #[error(transparent)]
    Acp(#[from] AcpError),
}

/// A Crouton agent whose replies come from an ACP subprocess such as
/// Cursor (`agent acp`) or Grok Build (`grok agent stdio`).
///
/// Each `respond` call starts a fresh agent process and session; keeping a
/// warm session per agent is future work.
pub struct AcpAgent {
    name: String,
    system_prompt: String,
    config: AcpConfig,
    permissions: Option<Arc<dyn PermissionHandler>>,
}

impl AcpAgent {
    pub fn new(
        name: impl Into<String>,
        system_prompt: impl Into<String>,
        config: AcpConfig,
    ) -> Self {
        Self {
            name: name.into(),
            system_prompt: system_prompt.into(),
            config,
            permissions: None,
        }
    }

    /// Routes the agent's tool-permission requests to `handler` instead of
    /// the default deny-all.
    pub fn with_permission_handler(mut self, handler: Arc<dyn PermissionHandler>) -> Self {
        self.permissions = Some(handler);
        self
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    /// Answers `incoming` with the ACP agent and posts the reply to the
    /// original sender in the same thread. Permission and exchange-cap
    /// checks run before the agent starts, and `CrumbsBus::send` re-checks
    /// them when delivering.
    pub async fn respond(
        &self,
        bus: &mut CrumbsBus,
        incoming: &Crumb,
        now: Timestamp,
    ) -> Result<Crumb, AgentError> {
        if !bus.is_permitted(&self.name, &incoming.sender) {
            return Err(AgentError::PermissionDenied {
                agent: self.name.clone(),
                sender: incoming.sender.clone(),
            });
        }
        let limit = bus.exchange_limit();
        if bus.exchange_count(&incoming.thread_id) >= limit {
            return Err(AgentError::ThreadCapReached {
                thread_id: incoming.thread_id.clone(),
                limit,
            });
        }

        let prompt = self.prompt_for(bus.thread_messages(&incoming.thread_id), incoming);
        let mut client = match &self.permissions {
            Some(handler) => {
                AcpClient::connect_with_permissions(&self.config, Arc::clone(handler)).await?
            }
            None => AcpClient::connect(&self.config).await?,
        };
        let session_id = client.new_session().await?;
        let outcome = client.prompt(&session_id, &prompt).await;
        client.shutdown().await;
        let reply = outcome?.text.trim().to_owned();
        if reply.is_empty() {
            return Err(AgentError::EmptyReply);
        }

        match bus.send(
            &self.name,
            &incoming.sender,
            &incoming.thread_id,
            &reply,
            false,
            now,
        ) {
            SendResult::Delivered(crumb) => Ok(crumb),
            SendResult::PermissionDenied => Err(AgentError::PermissionDenied {
                agent: self.name.clone(),
                sender: incoming.sender.clone(),
            }),
            SendResult::ThreadLimitReached { thread_id, limit } => {
                Err(AgentError::ThreadCapReached { thread_id, limit })
            }
            other => Err(AgentError::SendRejected(Box::new(other))),
        }
    }

    fn prompt_for(&self, crumbs: &[Crumb], incoming: &Crumb) -> String {
        let mut prompt = String::new();
        if !self.system_prompt.trim().is_empty() {
            prompt.push_str(self.system_prompt.trim());
            prompt.push_str("\n\n");
        }
        prompt.push_str(
            "You are answering a message thread between AI agents. \
             Reply with only your message to the sender.\n\n",
        );
        for crumb in crumbs {
            prompt.push_str(&format!("{}: {}\n", crumb.sender, crumb.body));
        }
        if !crumbs.iter().any(|crumb| crumb.id == incoming.id) {
            prompt.push_str(&format!("{}: {}\n", incoming.sender, incoming.body));
        }
        prompt
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn agent() -> AcpAgent {
        AcpAgent::new(
            "cursor",
            "be concise",
            AcpConfig::cursor(PathBuf::from("/tmp")),
        )
    }

    fn crumb(sender: &str, body: &str) -> Crumb {
        Crumb {
            id: "crumb-1".to_owned(),
            thread_id: "thread-1".to_owned(),
            sender: sender.to_owned(),
            recipient: Some("cursor".to_owned()),
            body: body.to_owned(),
            machine_id: None,
            exchange: 1,
            created_at: 1,
            requires_approval: false,
        }
    }

    #[test]
    fn prompt_includes_system_prompt_thread_and_incoming_once() {
        let prompt = agent().prompt_for(&[crumb("red-fox", "hello")], &crumb("red-fox", "hello"));
        assert!(prompt.starts_with("be concise\n\n"));
        assert_eq!(prompt.matches("red-fox: hello").count(), 1);
    }

    #[test]
    fn presets_use_the_documented_commands() {
        let cursor = AcpConfig::cursor(PathBuf::from("/tmp"));
        assert_eq!(cursor.program, "agent");
        assert_eq!(cursor.args, ["acp"]);
        let grok = AcpConfig::grok_build(PathBuf::from("/tmp"));
        assert_eq!(grok.program, "grok");
        assert_eq!(grok.args, ["agent", "stdio"]);
    }
}
