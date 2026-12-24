//! Offline license verification for Crouton.
//!
//! A license is a signed, self-contained text block:
//!
//! ```text
//! -----BEGIN CROUTON LICENSE-----
//! <base64 of the UTF-8 JSON payload>
//! .<base64 of the 64-byte Ed25519 signature>
//! -----END CROUTON LICENSE-----
//! ```
//!
//! The signature covers the exact decoded payload bytes, so verification never
//! re-serializes the JSON. Verification is fully offline: the caller supplies
//! the trusted public keys, or uses [`verify_embedded`] with [`TRUSTED_KEYS`].

use std::fmt;
use std::path::{Path, PathBuf};

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use ed25519_dalek::{Signature, VerifyingKey};
use serde::{Deserialize, Deserializer};

/// Maximum accepted size of a license block, in bytes.
pub const MAX_LICENSE_BYTES: usize = 16 * 1024;

/// Payload format version understood by this crate.
const LICENSE_FORMAT: u32 = 1;

/// Product name every license must carry.
const PRODUCT: &str = "crouton";

/// Tolerated clock skew for `issued_at`, in seconds.
const MAX_CLOCK_SKEW_SECS: i64 = 86_400;

/// Public keys accepted by [`verify_embedded`].
///
/// The single `k1` entry is an all-zero placeholder. Release builds must
/// replace it with the real public key before the first sale; until then no
/// embedded license can verify and every install stays in the free trial.
pub const TRUSTED_KEYS: &[(&str, [u8; 32])] = &[("k1", [0u8; 32])];

/// True while [`TRUSTED_KEYS`] still holds the placeholder key.
///
/// Release builds must replace the placeholder key and set this to `false`
/// before the first sale.
pub const PLACEHOLDER_KEY_ACTIVE: bool = true;

/// Limits applied while running in the free trial.
pub const TRIAL_LIMITS: Limits = Limits {
    machines: Some(2),
    agents: Some(2),
    messages: Some(50),
};

/// Why an install is running in the free trial.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrialReason {
    /// No license file exists at the expected path.
    NoFile,
    /// A license file exists but did not verify.
    Invalid(LicenseError),
}

/// Result of loading a license from disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LicenseStatus {
    /// A license verified and is in force.
    Licensed(License),
    /// No usable license was found.
    Trial {
        /// Path that was inspected, kept for the human-readable message.
        path: PathBuf,
        /// Why the trial limits apply.
        reason: TrialReason,
    },
}

impl LicenseStatus {
    /// Limits that apply to this install.
    pub fn limits(&self) -> Limits {
        match self {
            Self::Licensed(license) => license.effective_limits(),
            Self::Trial { .. } => TRIAL_LIMITS,
        }
    }
}

impl fmt::Display for LicenseStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Licensed(license) => license.fmt(f),
            Self::Trial {
                reason: TrialReason::NoFile,
                ..
            } => write!(f, "Running in free trial ({TRIAL_LIMITS})."),
            Self::Trial {
                path,
                reason: TrialReason::Invalid(error),
            } => match error {
                LicenseError::Expired {
                    license_id,
                    expires_at,
                } => write!(
                    f,
                    "License {license_id} expired on {}; running in free trial.",
                    format_date(*expires_at)
                ),
                other => write!(
                    f,
                    "License file at {} is not valid ({other}); running in free trial.",
                    path.display()
                ),
            },
        }
    }
}

/// Resource limits attached to a license. `None` means unlimited.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// Maximum number of machines.
    pub machines: Option<u64>,
    /// Maximum number of agents.
    pub agents: Option<u64>,
    /// Maximum number of messages.
    pub messages: Option<u64>,
}

impl Limits {
    /// Limits with every dimension unlimited.
    pub const UNLIMITED: Self = Self {
        machines: None,
        agents: None,
        messages: None,
    };
}

impl fmt::Display for Limits {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fn one(value: Option<u64>, noun: &str) -> String {
            match value {
                Some(value) => format!("{value} {noun}"),
                None => format!("unlimited {noun}"),
            }
        }
        write!(
            f,
            "{}, {}, {}",
            one(self.machines, "machines"),
            one(self.agents, "agents"),
            one(self.messages, "messages")
        )
    }
}

/// Purchased edition.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tier {
    /// Single-person license.
    Individual,
    /// Multi-person license.
    Team,
}

impl Tier {
    /// Limits a tier grants when the payload carries no override.
    pub fn default_limits(self) -> Limits {
        match self {
            Self::Individual | Self::Team => Limits::UNLIMITED,
        }
    }

    /// Lowercase name as it appears in the payload.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Individual => "individual",
            Self::Team => "team",
        }
    }
}

impl fmt::Display for Tier {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A verified license.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct License {
    license_id: String,
    key_id: String,
    tier: Tier,
    licensee_name: String,
    licensee_email: Option<String>,
    issued_at: i64,
    expires_at: Option<i64>,
    updates_until: Option<i64>,
    order_ref: Option<String>,
    max_machines: Option<Option<u64>>,
    max_agents: Option<Option<u64>>,
    max_messages: Option<Option<u64>>,
}

impl License {
    /// Identifier of the license.
    pub fn license_id(&self) -> &str {
        &self.license_id
    }

    /// Identifier of the signing key that produced the license.
    pub fn key_id(&self) -> &str {
        &self.key_id
    }

    /// Purchased edition.
    pub fn tier(&self) -> Tier {
        self.tier
    }

    /// Name the license was issued to.
    pub fn licensee_name(&self) -> &str {
        &self.licensee_name
    }

    /// Optional contact address.
    pub fn licensee_email(&self) -> Option<&str> {
        self.licensee_email.as_deref()
    }

    /// Issue time in Unix seconds.
    pub fn issued_at(&self) -> i64 {
        self.issued_at
    }

    /// Expiry time in Unix seconds, or `None` for a perpetual license.
    pub fn expires_at(&self) -> Option<i64> {
        self.expires_at
    }

    /// End of the update window in Unix seconds. Informational only.
    pub fn updates_until(&self) -> Option<i64> {
        self.updates_until
    }

    /// Optional order reference.
    pub fn order_ref(&self) -> Option<&str> {
        self.order_ref.as_deref()
    }

    /// Limits in force, after applying payload overrides to the tier defaults.
    pub fn effective_limits(&self) -> Limits {
        let defaults = self.tier.default_limits();
        Limits {
            machines: self.max_machines.unwrap_or(defaults.machines),
            agents: self.max_agents.unwrap_or(defaults.agents),
            messages: self.max_messages.unwrap_or(defaults.messages),
        }
    }
}

impl fmt::Display for License {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Licensed to {} ({}).", self.licensee_name, self.tier)
    }
}

/// Reason a license block was rejected.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum LicenseError {
    /// The block could not be decoded or its payload could not be parsed.
    #[error("malformed license: {0}")]
    Malformed(String),
    /// The payload names a key the caller does not trust.
    #[error("unknown license key id {0}")]
    UnknownKey(String),
    /// The signature does not match the payload.
    #[error("license signature does not verify")]
    BadSignature,
    /// The payload is well formed but describes something unsupported.
    #[error("unsupported license: {0}")]
    Unsupported(String),
    /// The license was issued too far in the future.
    #[error("license was issued in the future")]
    NotYetValid,
    /// The license is past its expiry.
    #[error("license {license_id} expired on {}", format_date(*expires_at))]
    Expired {
        /// Identifier of the expired license.
        license_id: String,
        /// Expiry time in Unix seconds.
        expires_at: i64,
    },
}

/// Wire representation of the payload. Unknown fields are ignored.
///
/// This is the single definition shared by the signer and the verifier, so
/// both sides of the format cannot drift. The `signing` feature adds
/// serialization and [`LicensePayload::new`].
#[derive(Debug, Deserialize)]
#[cfg_attr(feature = "signing", derive(serde::Serialize))]
pub struct LicensePayload {
    /// Payload format version; always `1`.
    pub format: u32,
    /// Identifier of the signing key.
    pub key_id: String,
    /// Identifier of the license.
    pub license_id: String,
    /// Product name; always `crouton`.
    pub product: String,
    /// Purchased edition, `individual` or `team`.
    pub tier: String,
    /// Name the license is issued to.
    pub licensee_name: String,
    /// Optional contact address.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub licensee_email: Option<String>,
    /// Issue time in Unix seconds.
    pub issued_at: i64,
    /// Expiry time in Unix seconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<i64>,
    /// End of the update window in Unix seconds. Informational only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updates_until: Option<i64>,
    /// Machine cap; `None` uses the tier default, `Some(None)` is unlimited.
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub max_machines: Option<Option<u64>>,
    /// Agent cap; `None` uses the tier default, `Some(None)` is unlimited.
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub max_agents: Option<Option<u64>>,
    /// Message cap; `None` uses the tier default, `Some(None)` is unlimited.
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub max_messages: Option<Option<u64>>,
    /// Optional order reference.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub order_ref: Option<String>,
}

#[cfg(feature = "signing")]
impl LicensePayload {
    /// Builds a payload with the current format, product, and tier defaults.
    pub fn new(
        key_id: impl Into<String>,
        license_id: impl Into<String>,
        tier: Tier,
        licensee_name: impl Into<String>,
        issued_at: i64,
    ) -> Self {
        Self {
            format: LICENSE_FORMAT,
            key_id: key_id.into(),
            license_id: license_id.into(),
            product: PRODUCT.to_owned(),
            tier: tier.as_str().to_owned(),
            licensee_name: licensee_name.into(),
            licensee_email: None,
            issued_at,
            expires_at: None,
            updates_until: None,
            max_machines: None,
            max_agents: None,
            max_messages: None,
            order_ref: None,
        }
    }
}

/// Just enough of the payload to select a key before the signature is checked.
///
/// The key id is not authenticated by itself, but it only picks which public
/// key to test; a tampered key id can at most cause a signature failure.
#[derive(Debug, Deserialize)]
struct PayloadKeyId {
    key_id: String,
}

/// Distinguishes an absent field (`None`) from an explicit `null` (`Some(None)`).
fn present<'de, D>(deserializer: D) -> Result<Option<Option<u64>>, D::Error>
where
    D: Deserializer<'de>,
{
    Option::<u64>::deserialize(deserializer).map(Some)
}

/// Verifies a license block against the given trusted keys.
///
/// `keys` maps key ids to raw Ed25519 public keys. `now_unix` is the current
/// time in Unix seconds.
pub fn verify(
    text: &str,
    now_unix: i64,
    keys: &[(&str, [u8; 32])],
) -> Result<License, LicenseError> {
    let (payload_bytes, signature_bytes) = decode_block(text)?;

    let key_id: PayloadKeyId = serde_json::from_slice(&payload_bytes)
        .map_err(|error| LicenseError::Malformed(format!("payload json: {error}")))?;

    let key = keys
        .iter()
        .find(|(id, _)| *id == key_id.key_id)
        .map(|(_, key)| key)
        .ok_or(LicenseError::UnknownKey(key_id.key_id))?;

    let verifying_key = VerifyingKey::from_bytes(key).map_err(|_| LicenseError::BadSignature)?;
    let signature =
        Signature::from_slice(&signature_bytes).map_err(|_| LicenseError::BadSignature)?;
    verifying_key
        .verify_strict(&payload_bytes, &signature)
        .map_err(|_| LicenseError::BadSignature)?;

    // Only authenticated bytes are deserialized into the full payload.
    let payload: LicensePayload = serde_json::from_slice(&payload_bytes)
        .map_err(|error| LicenseError::Malformed(format!("payload json: {error}")))?;

    if payload.format != LICENSE_FORMAT {
        return Err(LicenseError::Unsupported(format!(
            "format {}",
            payload.format
        )));
    }
    if payload.product != PRODUCT {
        return Err(LicenseError::Unsupported(format!(
            "product {}",
            payload.product
        )));
    }
    let tier = match payload.tier.as_str() {
        "individual" => Tier::Individual,
        "team" => Tier::Team,
        other => return Err(LicenseError::Unsupported(format!("tier {other}"))),
    };
    if payload.issued_at > now_unix.saturating_add(MAX_CLOCK_SKEW_SECS) {
        return Err(LicenseError::NotYetValid);
    }
    if let Some(expires_at) = payload.expires_at
        && expires_at < now_unix
    {
        return Err(LicenseError::Expired {
            license_id: payload.license_id,
            expires_at,
        });
    }

    Ok(License {
        license_id: payload.license_id,
        key_id: payload.key_id,
        tier,
        licensee_name: payload.licensee_name,
        licensee_email: payload.licensee_email,
        issued_at: payload.issued_at,
        expires_at: payload.expires_at,
        updates_until: payload.updates_until,
        order_ref: payload.order_ref,
        max_machines: payload.max_machines,
        max_agents: payload.max_agents,
        max_messages: payload.max_messages,
    })
}

/// Verifies a license block against [`TRUSTED_KEYS`].
pub fn verify_embedded(text: &str, now_unix: i64) -> Result<License, LicenseError> {
    verify(text, now_unix, TRUSTED_KEYS)
}

/// Returns the key id named by a license block without checking its signature.
///
/// The key id only selects which public key to test, so it is safe to read
/// before verification. Callers that hold a raw public key with no key id of
/// its own use this to pair the two.
pub fn key_id_of(text: &str) -> Result<String, LicenseError> {
    let (payload_bytes, _) = decode_block(text)?;
    let payload: PayloadKeyId = serde_json::from_slice(&payload_bytes)
        .map_err(|error| LicenseError::Malformed(format!("payload json: {error}")))?;
    Ok(payload.key_id)
}

/// Loads and verifies the license at `path`.
///
/// Never fails: an unreadable, missing, or invalid file yields a trial status.
pub fn load_from_path(path: &Path, now_unix: i64) -> LicenseStatus {
    let trial = |reason| LicenseStatus::Trial {
        path: path.to_path_buf(),
        reason,
    };

    // Reject anything that is not a regular file before reading, so a
    // directory or FIFO cannot hang or confuse the load. Oversized files are
    // rejected from metadata too, so they are never read into memory.
    match std::fs::metadata(path) {
        Ok(metadata) if !metadata.is_file() => {
            return trial(TrialReason::Invalid(LicenseError::Malformed(
                "path is not a regular file".to_owned(),
            )));
        }
        Ok(metadata) if metadata.len() > MAX_LICENSE_BYTES as u64 => {
            return trial(TrialReason::Invalid(LicenseError::Malformed(format!(
                "file is larger than {MAX_LICENSE_BYTES} bytes"
            ))));
        }
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return trial(TrialReason::NoFile);
        }
        Err(error) => {
            return trial(TrialReason::Invalid(LicenseError::Malformed(format!(
                "cannot stat file: {error}"
            ))));
        }
    }

    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return trial(TrialReason::NoFile);
        }
        Err(error) => {
            return trial(TrialReason::Invalid(LicenseError::Malformed(format!(
                "cannot read file: {error}"
            ))));
        }
    };

    let text = match String::from_utf8(bytes) {
        Ok(text) => text,
        Err(_) => {
            return trial(TrialReason::Invalid(LicenseError::Malformed(
                "file is not valid UTF-8".to_owned(),
            )));
        }
    };

    match verify_embedded(&text, now_unix) {
        Ok(license) => LicenseStatus::Licensed(license),
        Err(error) => trial(TrialReason::Invalid(error)),
    }
}

/// Default license location: `crouton.lic` next to the database file.
pub fn default_license_path(db_path: &Path) -> PathBuf {
    db_path
        .parent()
        .unwrap_or_else(|| Path::new(""))
        .join("crouton.lic")
}

/// License location, honoring the `CROUTON_LICENSE_FILE` environment variable.
pub fn resolve_license_path(db_path: &Path) -> PathBuf {
    match std::env::var_os("CROUTON_LICENSE_FILE") {
        Some(value) if !value.is_empty() => PathBuf::from(value),
        _ => default_license_path(db_path),
    }
}

/// Splits a license block into payload bytes and signature bytes.
fn decode_block(text: &str) -> Result<(Vec<u8>, Vec<u8>), LicenseError> {
    if text.len() > MAX_LICENSE_BYTES {
        return Err(LicenseError::Malformed(format!(
            "block is larger than {MAX_LICENSE_BYTES} bytes"
        )));
    }

    let mut body = String::with_capacity(text.len());
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with("-----BEGIN") || line.starts_with("-----END") {
            continue;
        }
        body.extend(line.chars().filter(|c| !c.is_whitespace()));
    }

    let (payload, signature) = body
        .split_once('.')
        .ok_or_else(|| LicenseError::Malformed("missing '.' separator".to_owned()))?;
    if signature.contains('.') {
        return Err(LicenseError::Malformed(
            "more than one '.' separator".to_owned(),
        ));
    }
    if payload.is_empty() || signature.is_empty() {
        return Err(LicenseError::Malformed(
            "empty payload or signature".to_owned(),
        ));
    }

    let payload = STANDARD
        .decode(payload)
        .map_err(|error| LicenseError::Malformed(format!("payload base64: {error}")))?;
    let signature = STANDARD
        .decode(signature)
        .map_err(|error| LicenseError::Malformed(format!("signature base64: {error}")))?;
    Ok((payload, signature))
}

/// Produces a complete license block from raw payload bytes.
///
/// The base64 body is wrapped at 76 characters. This exists for the offline
/// signer and for tests; it is not part of the shipped application.
#[cfg(feature = "signing")]
pub fn sign_payload(payload_json: &[u8], key: &ed25519_dalek::SigningKey) -> String {
    use ed25519_dalek::Signer;

    let signature = key.sign(payload_json);
    let body = format!(
        "{}.{}",
        STANDARD.encode(payload_json),
        STANDARD.encode(signature.to_bytes())
    );

    let mut block = String::from("-----BEGIN CROUTON LICENSE-----\n");
    for chunk in body.as_bytes().chunks(76) {
        block.push_str(&String::from_utf8_lossy(chunk));
        block.push('\n');
    }
    block.push_str("-----END CROUTON LICENSE-----\n");
    block
}

/// Serializes a payload and returns the signed, armored license block.
///
/// The payload is serialized exactly once and the signature covers those exact
/// bytes, matching what [`verify`] checks. This exists for the offline signer.
#[cfg(feature = "signing")]
pub fn sign_license(
    payload: &LicensePayload,
    key: &ed25519_dalek::SigningKey,
) -> Result<String, LicenseError> {
    let payload_json = serde_json::to_vec(payload)
        .map_err(|error| LicenseError::Malformed(format!("payload json: {error}")))?;
    Ok(sign_payload(&payload_json, key))
}

/// Formats Unix seconds as `YYYY-MM-DD` (UTC), clamped to years 1..=9999.
fn format_date(unix_seconds: i64) -> String {
    const MIN_SECS: i64 = -62_135_596_800;
    const MAX_SECS: i64 = 253_402_300_799;

    let days = unix_seconds.clamp(MIN_SECS, MAX_SECS).div_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    format!("{year:04}-{month:02}-{day:02}")
}

/// Converts days since 1970-01-01 to a civil date (Howard Hinnant's algorithm).
fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let day_of_era = z - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let year = year_of_era + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_prime = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_prime + 2) / 5 + 1;
    let month = if month_prime < 10 {
        month_prime + 3
    } else {
        month_prime - 9
    };
    (if month <= 2 { year + 1 } else { year }, month, day)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::{Signer, SigningKey};

    const SEED: [u8; 32] = [7u8; 32];
    const OTHER_SEED: [u8; 32] = [9u8; 32];
    const ISSUED_AT: i64 = 1_700_000_000;

    fn signing_key(seed: [u8; 32]) -> SigningKey {
        SigningKey::from_bytes(&seed)
    }

    fn trusted(seed: [u8; 32]) -> [(&'static str, [u8; 32]); 1] {
        [("k1", signing_key(seed).verifying_key().to_bytes())]
    }

    fn block_for(payload: &str, seed: [u8; 32]) -> String {
        let signature = signing_key(seed).sign(payload.as_bytes());
        format!(
            "-----BEGIN CROUTON LICENSE-----\n{}\n.{}\n-----END CROUTON LICENSE-----\n",
            STANDARD.encode(payload),
            STANDARD.encode(signature.to_bytes())
        )
    }

    fn payload_with(extra: &str) -> String {
        format!(
            r#"{{"format":1,"key_id":"k1","license_id":"LIC-1","product":"crouton","tier":"individual","licensee_name":"Ada","licensee_email":"ada@example.com","issued_at":{ISSUED_AT}{extra}}}"#
        )
    }

    fn temp_dir(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("crouton-license-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    #[test]
    fn valid_license_roundtrips() {
        let payload = payload_with(
            r#","expires_at":1800000000,"updates_until":1750000000,"order_ref":"ORD-9""#,
        );
        let keys = trusted(SEED);

        let license = verify(&block_for(&payload, SEED), ISSUED_AT, &keys).expect("verifies");

        assert_eq!(license.license_id(), "LIC-1");
        assert_eq!(license.key_id(), "k1");
        assert_eq!(license.tier(), Tier::Individual);
        assert_eq!(license.licensee_name(), "Ada");
        assert_eq!(license.licensee_email(), Some("ada@example.com"));
        assert_eq!(license.issued_at(), ISSUED_AT);
        assert_eq!(license.expires_at(), Some(1_800_000_000));
        assert_eq!(license.updates_until(), Some(1_750_000_000));
        assert_eq!(license.order_ref(), Some("ORD-9"));
        assert_eq!(license.effective_limits(), Limits::UNLIMITED);
        assert_eq!(license.to_string(), "Licensed to Ada (individual).");
    }

    #[test]
    fn tampered_payload_is_rejected() {
        let payload = payload_with("");
        let keys = trusted(SEED);
        let tampered = payload.replace("\"Ada\"", "\"Eve\"");
        let block = block_for(&payload, SEED)
            .replace(&STANDARD.encode(&payload), &STANDARD.encode(&tampered));

        let error = verify(&block, ISSUED_AT, &keys).expect_err("rejects");

        assert_eq!(error, LicenseError::BadSignature);
    }

    #[test]
    fn wrong_key_id_is_rejected() {
        let payload = payload_with("").replace("\"k1\"", "\"k9\"");
        let keys = trusted(SEED);

        let error = verify(&block_for(&payload, SEED), ISSUED_AT, &keys).expect_err("rejects");

        assert_eq!(error, LicenseError::UnknownKey("k9".to_owned()));
    }

    #[test]
    fn unknown_signing_key_is_rejected() {
        let payload = payload_with("");
        let keys = trusted(OTHER_SEED);

        let error = verify(&block_for(&payload, SEED), ISSUED_AT, &keys).expect_err("rejects");

        assert_eq!(error, LicenseError::BadSignature);
    }

    #[test]
    fn expired_license_is_rejected() {
        let payload = payload_with(r#","expires_at":1700000100"#);
        let keys = trusted(SEED);

        let error = verify(&block_for(&payload, SEED), 1_700_000_200, &keys).expect_err("rejects");

        assert_eq!(
            error,
            LicenseError::Expired {
                license_id: "LIC-1".to_owned(),
                expires_at: 1_700_000_100,
            }
        );
        assert_eq!(error.to_string(), "license LIC-1 expired on 2023-11-14");
    }

    #[test]
    fn future_issue_time_is_rejected() {
        let payload = payload_with("");
        let keys = trusted(SEED);
        let block = block_for(&payload, SEED);

        let error = verify(&block, ISSUED_AT - 86_401, &keys).expect_err("rejects");
        assert_eq!(error, LicenseError::NotYetValid);

        assert!(verify(&block, ISSUED_AT - 86_400, &keys).is_ok());
    }

    #[test]
    fn wrong_product_is_rejected() {
        let payload = payload_with("").replace("\"crouton\"", "\"toaster\"");
        let keys = trusted(SEED);

        let error = verify(&block_for(&payload, SEED), ISSUED_AT, &keys).expect_err("rejects");

        assert_eq!(
            error,
            LicenseError::Unsupported("product toaster".to_owned())
        );
    }

    #[test]
    fn wrong_format_and_tier_are_rejected() {
        let keys = trusted(SEED);

        let format = payload_with("").replace("\"format\":1", "\"format\":2");
        assert_eq!(
            verify(&block_for(&format, SEED), ISSUED_AT, &keys).expect_err("rejects"),
            LicenseError::Unsupported("format 2".to_owned())
        );

        let tier = payload_with("").replace("\"individual\"", "\"enterprise\"");
        assert_eq!(
            verify(&block_for(&tier, SEED), ISSUED_AT, &keys).expect_err("rejects"),
            LicenseError::Unsupported("tier enterprise".to_owned())
        );
    }

    #[test]
    fn team_tier_is_accepted() {
        let payload = payload_with("").replace("\"individual\"", "\"team\"");
        let keys = trusted(SEED);

        let license = verify(&block_for(&payload, SEED), ISSUED_AT, &keys).expect("verifies");

        assert_eq!(license.tier(), Tier::Team);
        assert_eq!(license.effective_limits(), Limits::UNLIMITED);
    }

    #[test]
    fn garbage_and_oversized_input_are_malformed() {
        let keys = trusted(SEED);

        for text in [
            "garbage",
            "",
            "-----BEGIN CROUTON LICENSE-----\n\n-----END CROUTON LICENSE-----\n",
            "abc.def.ghi",
            "!!!.???",
            "payload-only.",
        ] {
            assert!(
                matches!(
                    verify(text, ISSUED_AT, &keys),
                    Err(LicenseError::Malformed(_))
                ),
                "expected malformed for {text:?}"
            );
        }

        let oversized = "A".repeat(MAX_LICENSE_BYTES + 1);
        assert!(matches!(
            verify(&oversized, ISSUED_AT, &keys),
            Err(LicenseError::Malformed(_))
        ));

        let valid = block_for(&payload_with(""), SEED);
        assert!(verify(&valid, ISSUED_AT, &keys).is_ok());
    }

    #[test]
    fn bad_signature_length_is_rejected() {
        let keys = trusted(SEED);
        let body = format!(
            "{}.{}",
            STANDARD.encode(payload_with("")),
            STANDARD.encode([0u8; 8])
        );

        assert_eq!(
            verify(&body, ISSUED_AT, &keys).expect_err("rejects"),
            LicenseError::BadSignature
        );
    }

    #[test]
    fn unknown_json_fields_are_ignored() {
        let payload = payload_with(r#","future_field":{"nested":[1,2,3]},"another":true"#);
        let keys = trusted(SEED);

        let license = verify(&block_for(&payload, SEED), ISSUED_AT, &keys).expect("verifies");

        assert_eq!(license.license_id(), "LIC-1");
    }

    #[test]
    fn limit_overrides_apply() {
        let keys = trusted(SEED);

        let overridden = payload_with(r#","max_machines":5,"max_agents":null"#);
        let license = verify(&block_for(&overridden, SEED), ISSUED_AT, &keys).expect("verifies");
        assert_eq!(
            license.effective_limits(),
            Limits {
                machines: Some(5),
                agents: None,
                messages: None,
            }
        );

        let defaults = payload_with("");
        let license = verify(&block_for(&defaults, SEED), ISSUED_AT, &keys).expect("verifies");
        assert_eq!(license.effective_limits(), Limits::UNLIMITED);
        assert_eq!(
            TRIAL_LIMITS,
            Limits {
                machines: Some(2),
                agents: Some(2),
                messages: Some(50),
            }
        );
        assert_eq!(
            TRIAL_LIMITS.to_string(),
            "2 machines, 2 agents, 50 messages"
        );
    }

    #[test]
    fn wrapped_base64_still_verifies() {
        let payload = payload_with(r#","max_messages":7"#);
        let signature = signing_key(SEED).sign(payload.as_bytes());
        let body = format!(
            "{}.{}",
            STANDARD.encode(&payload),
            STANDARD.encode(signature.to_bytes())
        );

        let mut wrapped = String::from("-----BEGIN CROUTON LICENSE-----\n");
        for chunk in body.as_bytes().chunks(20) {
            wrapped.push_str(&String::from_utf8_lossy(chunk));
            wrapped.push('\n');
        }
        wrapped.push_str("-----END CROUTON LICENSE-----\n");

        let license = verify(&wrapped, ISSUED_AT, &trusted(SEED)).expect("verifies");

        assert_eq!(license.effective_limits().messages, Some(7));
    }

    #[test]
    fn missing_file_is_a_trial() {
        let path = temp_dir("missing").join("absent.lic");

        let status = load_from_path(&path, ISSUED_AT);

        assert_eq!(
            status,
            LicenseStatus::Trial {
                path: path.clone(),
                reason: TrialReason::NoFile,
            }
        );
        assert_eq!(status.limits(), TRIAL_LIMITS);
        assert_eq!(
            status.to_string(),
            "Running in free trial (2 machines, 2 agents, 50 messages)."
        );
    }

    #[test]
    fn oversized_file_is_rejected_before_reading() {
        let path = temp_dir("oversized").join("crouton.lic");
        std::fs::write(&path, "A".repeat(MAX_LICENSE_BYTES + 1)).expect("write license");

        let status = load_from_path(&path, ISSUED_AT);

        let LicenseStatus::Trial {
            reason: TrialReason::Invalid(LicenseError::Malformed(message)),
            ..
        } = status
        else {
            panic!("expected malformed trial, got {status:?}");
        };
        assert!(
            message.contains("larger than"),
            "unexpected message: {message}"
        );
    }

    #[test]
    fn directory_path_is_rejected_before_reading() {
        let path = temp_dir("directory");

        let status = load_from_path(&path, ISSUED_AT);

        let LicenseStatus::Trial {
            reason: TrialReason::Invalid(LicenseError::Malformed(message)),
            ..
        } = status
        else {
            panic!("expected malformed trial, got {status:?}");
        };
        assert!(
            message.contains("not a regular file"),
            "unexpected message: {message}"
        );
    }

    #[test]
    fn signature_is_verified_before_payload_fields_are_parsed() {
        let keys = trusted(SEED);
        let incomplete = r#"{"key_id":"k1"}"#;

        // Valid JSON carrying only a key id, but signed by a key we do not trust:
        // the signature check runs before the missing fields are reported.
        assert_eq!(
            verify(&block_for(incomplete, OTHER_SEED), ISSUED_AT, &keys).expect_err("rejects"),
            LicenseError::BadSignature
        );

        // The same bytes signed correctly fail later, while parsing the payload.
        assert!(matches!(
            verify(&block_for(incomplete, SEED), ISSUED_AT, &keys),
            Err(LicenseError::Malformed(_))
        ));
    }

    #[test]
    fn invalid_file_is_a_trial_with_reason() {
        let path = temp_dir("invalid").join("crouton.lic");
        std::fs::write(&path, "not a license").expect("write license");

        let status = load_from_path(&path, ISSUED_AT);

        assert_eq!(status.limits(), TRIAL_LIMITS);
        let message = status.to_string();
        assert!(
            message.starts_with(&format!("License file at {} is not valid", path.display())),
            "unexpected message: {message}"
        );
        assert!(message.ends_with("; running in free trial."));
    }

    #[test]
    fn expired_file_reports_the_expiry_date() {
        let status = LicenseStatus::Trial {
            path: temp_dir("expired").join("crouton.lic"),
            reason: TrialReason::Invalid(LicenseError::Expired {
                license_id: "LIC-1".to_owned(),
                expires_at: 1_700_000_100,
            }),
        };

        assert_eq!(
            status.to_string(),
            "License LIC-1 expired on 2023-11-14; running in free trial."
        );
        assert_eq!(status.limits(), TRIAL_LIMITS);
    }

    #[test]
    fn licensed_status_reports_license_and_limits() {
        let payload = payload_with("");
        let license =
            verify(&block_for(&payload, SEED), ISSUED_AT, &trusted(SEED)).expect("verifies");

        let status = LicenseStatus::Licensed(license);

        assert_eq!(status.to_string(), "Licensed to Ada (individual).");
        assert_eq!(status.limits(), Limits::UNLIMITED);
    }

    #[test]
    fn default_and_resolved_paths() {
        let db = Path::new("/var/lib/crouton/crouton.db");
        assert_eq!(
            default_license_path(db),
            PathBuf::from("/var/lib/crouton/crouton.lic")
        );
        assert_eq!(
            default_license_path(Path::new("crouton.db")),
            PathBuf::from("crouton.lic")
        );
        assert_eq!(resolve_license_path(db), default_license_path(db));

        // SAFETY: no other test reads or writes this variable.
        unsafe {
            std::env::set_var("CROUTON_LICENSE_FILE", "/etc/crouton/custom.lic");
        }
        assert_eq!(
            resolve_license_path(db),
            PathBuf::from("/etc/crouton/custom.lic")
        );
        unsafe {
            std::env::remove_var("CROUTON_LICENSE_FILE");
        }
        assert_eq!(resolve_license_path(db), default_license_path(db));
    }

    #[test]
    fn dates_are_formatted_by_hand() {
        assert_eq!(format_date(0), "1970-01-01");
        assert_eq!(format_date(1_700_000_000), "2023-11-14");
        assert_eq!(format_date(1_704_067_200), "2024-01-01");
        assert_eq!(format_date(-1), "1969-12-31");
        assert_eq!(format_date(i64::MIN), "0001-01-01");
        assert_eq!(format_date(i64::MAX), "9999-12-31");
    }

    #[test]
    fn embedded_keys_are_placeholders() {
        assert_eq!(TRUSTED_KEYS.len(), 1);
        assert_eq!(TRUSTED_KEYS[0].0, "k1");
        if PLACEHOLDER_KEY_ACTIVE {
            assert_eq!(TRUSTED_KEYS[0].1, [0u8; 32]);
        }

        let payload = payload_with("");
        assert_eq!(
            verify_embedded(&block_for(&payload, SEED), ISSUED_AT).expect_err("rejects"),
            LicenseError::BadSignature
        );
    }

    #[cfg(feature = "signing")]
    #[test]
    fn signed_payload_roundtrips() {
        let payload = payload_with(r#","max_machines":3"#);

        let block = sign_payload(payload.as_bytes(), &signing_key(SEED));

        assert!(block.starts_with("-----BEGIN CROUTON LICENSE-----\n"));
        assert!(block.ends_with("-----END CROUTON LICENSE-----\n"));
        assert!(
            block
                .lines()
                .all(|line| line.len() <= 76 || line.starts_with("-----")),
            "base64 body must wrap at 76 characters"
        );

        let license = verify(&block, ISSUED_AT, &trusted(SEED)).expect("verifies");
        assert_eq!(license.effective_limits().machines, Some(3));
    }
}
