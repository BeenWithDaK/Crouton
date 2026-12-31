use crate::{ApiKey, GrokError};

/// Secret reference read through `crouton-config` (keychain / secrets file).
pub const DEFAULT_SECRET_REFERENCE: &str = "secret://xai_api_key";
/// Environment fallback for hosts that do not use the credential store.
pub const API_KEY_ENV: &str = "XAI_API_KEY";

const SECRET_PREFIX: &str = "secret://";

/// Resolves `secret://xai_api_key` from `crouton-config`, then falls back to
/// `XAI_API_KEY`. The key is never logged or included in errors.
pub fn resolve_api_key(reference: &str) -> Result<ApiKey, GrokError> {
    let name = reference
        .strip_prefix(SECRET_PREFIX)
        .unwrap_or(reference)
        .trim();
    if name.is_empty() {
        return Err(GrokError::InvalidSecretReference(reference.to_owned()));
    }
    let stored = crouton_config::resolve_secret(name);
    let from_env = std::env::var(API_KEY_ENV).ok();
    select_api_key(stored, from_env, name)
}

fn select_api_key(
    stored: Result<String, String>,
    from_env: Option<String>,
    reference: &str,
) -> Result<ApiKey, GrokError> {
    if let Ok(key) = stored
        && !key.trim().is_empty()
    {
        return Ok(ApiKey::new(key.trim()));
    }
    if let Some(key) = from_env
        && !key.trim().is_empty()
    {
        return Ok(ApiKey::new(key.trim()));
    }
    Err(GrokError::MissingApiKey {
        reference: reference.to_owned(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stored_secret_wins_over_environment() {
        let key = select_api_key(
            Ok("stored-key".to_owned()),
            Some("env-key".to_owned()),
            "xai_api_key",
        )
        .unwrap();
        assert_eq!(key.expose(), "stored-key");
    }

    #[test]
    fn falls_back_to_environment_when_store_fails() {
        let key = select_api_key(
            Err("no entry".to_owned()),
            Some(" env-key ".to_owned()),
            "xai_api_key",
        )
        .unwrap();
        assert_eq!(key.expose(), "env-key");
    }

    #[test]
    fn reports_missing_key_without_leaking_values() {
        let error = select_api_key(
            Err("no entry".to_owned()),
            Some("  ".to_owned()),
            "xai_api_key",
        )
        .unwrap_err();
        assert!(matches!(error, GrokError::MissingApiKey { .. }));
        assert!(!error.to_string().contains("env"));
    }

    #[test]
    fn rejects_empty_reference() {
        let error = resolve_api_key("secret://").unwrap_err();
        assert!(matches!(error, GrokError::InvalidSecretReference(_)));
    }
}
