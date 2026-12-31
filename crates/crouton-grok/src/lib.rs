#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used))]

//! xAI Grok support for Crouton.
//!
//! [`GrokClient`] talks to the OpenAI-compatible xAI Chat Completions API and
//! [`GrokAgent`] runs a Crouton agent on top of it: it reads a thread from the
//! `crouton-core` Crumbs bus and posts the reply through the bus, so the usual
//! permission checks and exchange cap still apply.

mod agent;
mod client;
mod secret;

pub use agent::{AgentError, GrokAgent};
pub use client::{
    ApiKey, ChatMessage, DEFAULT_BASE_URL, DEFAULT_MODEL, GrokClient, GrokConfig, GrokError, Role,
};
pub use secret::{API_KEY_ENV, DEFAULT_SECRET_REFERENCE, resolve_api_key};
