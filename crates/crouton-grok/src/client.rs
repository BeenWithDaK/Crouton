use crate::secret;
use reqwest::{StatusCode, Url};
use serde::{Deserialize, Serialize};
use std::fmt;
use std::time::Duration;
use thiserror::Error;

pub const DEFAULT_BASE_URL: &str = "https://api.x.ai/v1";
pub const DEFAULT_MODEL: &str = "grok-4";

const MAX_ERROR_MESSAGE_CHARS: usize = 240;

/// Configuration for the xAI Chat Completions endpoint.
#[derive(Clone, Debug)]
pub struct GrokConfig {
    /// Base URL without the `/chat/completions` suffix.
    pub base_url: String,
    pub model: String,
    /// Total timeout for a single HTTP request.
    pub timeout: Duration,
    /// Total attempts, including the first request.
    pub max_attempts: u32,
    /// Backoff for the first retry; doubles on each further attempt.
    pub retry_base_delay: Duration,
}

impl Default for GrokConfig {
    fn default() -> Self {
        Self {
            base_url: DEFAULT_BASE_URL.to_owned(),
            model: DEFAULT_MODEL.to_owned(),
            timeout: Duration::from_secs(60),
            max_attempts: 3,
            retry_base_delay: Duration::from_millis(500),
        }
    }
}

impl GrokConfig {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_base_url(mut self, base_url: impl Into<String>) -> Self {
        self.base_url = base_url.into();
        self
    }

    pub fn with_model(mut self, model: impl Into<String>) -> Self {
        self.model = model.into();
        self
    }

    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    pub fn with_max_attempts(mut self, max_attempts: u32) -> Self {
        self.max_attempts = max_attempts;
        self
    }

    pub fn with_retry_base_delay(mut self, delay: Duration) -> Self {
        self.retry_base_delay = delay;
        self
    }
}

/// An xAI API key whose `Debug` output never reveals the secret.
#[derive(Clone, PartialEq, Eq)]
pub struct ApiKey(String);

impl ApiKey {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    pub(crate) fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for ApiKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ApiKey(***)")
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    System,
    User,
    Assistant,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatMessage {
    pub role: Role,
    pub content: String,
}

impl ChatMessage {
    pub fn system(content: impl Into<String>) -> Self {
        Self {
            role: Role::System,
            content: content.into(),
        }
    }

    pub fn user(content: impl Into<String>) -> Self {
        Self {
            role: Role::User,
            content: content.into(),
        }
    }

    pub fn assistant(content: impl Into<String>) -> Self {
        Self {
            role: Role::Assistant,
            content: content.into(),
        }
    }
}

#[derive(Debug, Error)]
pub enum GrokError {
    #[error("missing xAI API key; store it as secret://{reference} or set XAI_API_KEY")]
    MissingApiKey { reference: String },
    #[error("invalid xAI secret reference: {0}")]
    InvalidSecretReference(String),
    #[error("invalid xAI base URL: {0}")]
    InvalidBaseUrl(String),
    #[error("xAI request failed: {0}")]
    Transport(#[from] reqwest::Error),
    #[error("xAI rejected the API key (401); check XAI_API_KEY")]
    Unauthorized,
    #[error("xAI rate limited the request after {attempts} attempts")]
    RateLimited { attempts: u32 },
    #[error("xAI returned {status} after {attempts} attempts")]
    ServerError { status: u16, attempts: u32 },
    #[error("xAI API returned {status}: {message}")]
    Api { status: u16, message: String },
    #[error("invalid xAI response: {0}")]
    InvalidResponse(String),
}

#[derive(Clone, Debug)]
pub struct GrokClient {
    http: reqwest::Client,
    endpoint: Url,
    model: String,
    max_attempts: u32,
    retry_base_delay: Duration,
    api_key: ApiKey,
}

impl GrokClient {
    pub fn new(config: GrokConfig, api_key: ApiKey) -> Result<Self, GrokError> {
        let endpoint = format!("{}/chat/completions", config.base_url.trim_end_matches('/'));
        let endpoint =
            Url::parse(&endpoint).map_err(|error| GrokError::InvalidBaseUrl(error.to_string()))?;
        let http = reqwest::Client::builder()
            .timeout(config.timeout)
            .build()
            .map_err(GrokError::Transport)?;
        Ok(Self {
            http,
            endpoint,
            model: config.model,
            max_attempts: config.max_attempts.max(1),
            retry_base_delay: config.retry_base_delay,
            api_key,
        })
    }

    pub fn from_secret_reference(config: GrokConfig, reference: &str) -> Result<Self, GrokError> {
        let api_key = secret::resolve_api_key(reference)?;
        Self::new(config, api_key)
    }

    pub fn endpoint(&self) -> &Url {
        &self.endpoint
    }

    /// Sends the conversation and returns the first assistant reply.
    pub async fn complete(&self, messages: &[ChatMessage]) -> Result<String, GrokError> {
        let payload = ChatRequest {
            model: &self.model,
            messages,
            stream: false,
        };
        let mut last_retryable_status = None;
        for attempt in 1..=self.max_attempts {
            let response = self
                .http
                .post(self.endpoint.clone())
                .bearer_auth(self.api_key.expose())
                .json(&payload)
                .send()
                .await?;
            let status = response.status();
            if status.is_success() {
                let body = response.text().await?;
                return parse_reply(&body);
            }
            if status == StatusCode::UNAUTHORIZED {
                return Err(GrokError::Unauthorized);
            }
            if status != StatusCode::TOO_MANY_REQUESTS && !status.is_server_error() {
                let body = response.text().await.unwrap_or_default();
                return Err(GrokError::Api {
                    status: status.as_u16(),
                    message: truncate_message(&body),
                });
            }
            last_retryable_status = Some(status);
            if attempt == self.max_attempts {
                break;
            }
            let factor = 1u32 << (attempt - 1).min(5);
            tokio::time::sleep(self.retry_base_delay * factor).await;
        }
        match last_retryable_status {
            Some(status) if status == StatusCode::TOO_MANY_REQUESTS => {
                Err(GrokError::RateLimited {
                    attempts: self.max_attempts,
                })
            }
            Some(status) => Err(GrokError::ServerError {
                status: status.as_u16(),
                attempts: self.max_attempts,
            }),
            None => Err(GrokError::InvalidResponse(
                "request finished without a response".to_owned(),
            )),
        }
    }
}

#[derive(Serialize)]
struct ChatRequest<'a> {
    model: &'a str,
    messages: &'a [ChatMessage],
    stream: bool,
}

#[derive(Deserialize)]
struct ChatCompletionResponse {
    choices: Vec<ChatCompletionChoice>,
}

#[derive(Deserialize)]
struct ChatCompletionChoice {
    message: ChatCompletionMessage,
}

#[derive(Deserialize)]
struct ChatCompletionMessage {
    content: String,
}

fn parse_reply(body: &str) -> Result<String, GrokError> {
    let response: ChatCompletionResponse = serde_json::from_str(body)
        .map_err(|error| GrokError::InvalidResponse(error.to_string()))?;
    let Some(choice) = response.choices.into_iter().next() else {
        return Err(GrokError::InvalidResponse(
            "xAI returned no choices".to_owned(),
        ));
    };
    let content = choice.message.content.trim().to_owned();
    if content.is_empty() {
        return Err(GrokError::InvalidResponse(
            "xAI returned an empty reply".to_owned(),
        ));
    }
    Ok(content)
}

fn truncate_message(message: &str) -> String {
    let trimmed = message.trim();
    if trimmed.chars().count() <= MAX_ERROR_MESSAGE_CHARS {
        return trimmed.to_owned();
    }
    let mut truncated: String = trimmed.chars().take(MAX_ERROR_MESSAGE_CHARS).collect();
    truncated.push('…');
    truncated
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn api_key_debug_is_redacted() {
        let key = ApiKey::new("sk-super-secret");
        assert!(!format!("{key:?}").contains("sk-super-secret"));
        assert!(format!("{key:?}").contains("***"));
    }

    #[test]
    fn config_defaults_to_grok_4() {
        let config = GrokConfig::default();
        assert_eq!(config.model, "grok-4");
        assert_eq!(config.base_url, "https://api.x.ai/v1");
        assert_eq!(config.max_attempts, 3);
    }

    #[test]
    fn parses_first_choice() {
        let body = r#"{"choices":[{"message":{"role":"assistant","content":" hi "}}]}"#;
        assert_eq!(parse_reply(body).unwrap(), "hi");
    }

    #[test]
    fn rejects_empty_choices() {
        assert!(matches!(
            parse_reply(r#"{"choices":[]}"#),
            Err(GrokError::InvalidResponse(_))
        ));
    }

    #[test]
    fn truncates_long_error_messages_on_char_boundaries() {
        let message = "é".repeat(MAX_ERROR_MESSAGE_CHARS + 10);
        let truncated = truncate_message(&message);
        assert_eq!(truncated.chars().count(), MAX_ERROR_MESSAGE_CHARS + 1);
    }
}
