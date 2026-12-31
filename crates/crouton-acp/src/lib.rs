#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used))]

//! ACP (Agent Client Protocol) support for Crouton.
//!
//! One adapter covers every agent that speaks ACP over stdio, including
//! Cursor (`agent acp`) and Grok Build (`grok agent stdio`). [`AcpAgent`]
//! mirrors `crouton-grok`'s shape: it reads a thread from the
//! `crouton-core` Crumbs bus, sends it to the agent as a `session/prompt`,
//! collects the streamed reply, and posts it back through the bus, so the
//! usual permission checks and exchange cap still apply.
//!
//! When the agent asks `session/request_permission` (for example before
//! running a shell command or editing a file), the request is routed to a
//! [`PermissionHandler`]. The default handler denies everything; wiring the
//! handler into Crouton's human approval queue is future work.

mod agent;
mod client;
mod permission;

pub use agent::{AcpAgent, AgentError};
pub use client::{AcpClient, AcpConfig, AcpError, PromptOutcome};
pub use permission::{
    DenyAllPermissions, PermissionDecision, PermissionHandler, PermissionOption, PermissionRequest,
};
