//! Offline Ed25519 license signer for Crouton.
//!
//! The signer reuses [`crouton_license`] for the payload struct, the armored
//! block format, and verification, so the signer and the verifier cannot
//! drift. It makes no network calls and never accepts key material as an
//! argument: keys are read from files, and the private key path may come from
//! `CROUTON_SIGNING_KEY_FILE`.

use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use crouton_license::{LicenseError, LicensePayload, Tier};
use ed25519_dalek::SigningKey;
use rand_core::OsRng;
use uuid::Uuid;

/// Prefix of a private key file.
pub const PRIVATE_KEY_PREFIX: &str = "crouton-ed25519-private-v1";

/// Prefix of a public key file.
pub const PUBLIC_KEY_PREFIX: &str = "crouton-ed25519-public-v1";

/// Default ledger file name, created beside the private key.
pub const DEFAULT_LEDGER_FILE: &str = "license-ledger.csv";

const LEDGER_HEADER: &str = "license_id,tier,name,email,order_ref,issued_at\n";

/// Signer error with a human-readable message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error(String);

impl Error {
    /// Creates an error with the given message.
    pub fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Error {}

impl From<LicenseError> for Error {
    fn from(error: LicenseError) -> Self {
        Self(error.to_string())
    }
}

/// Result alias used by this crate.
pub type Result<T> = std::result::Result<T, Error>;

fn fail<T>(message: impl Into<String>) -> Result<T> {
    Err(Error::new(message))
}

/// Paths of the key files written by [`keygen`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GeneratedKey {
    /// Key id embedded in both files.
    pub key_id: String,
    /// Path of the private key file.
    pub private_path: PathBuf,
    /// Path of the public key file.
    pub public_path: PathBuf,
}

/// Everything needed to issue one license.
#[derive(Debug, Clone)]
pub struct SignOptions {
    /// Private key file written by [`keygen`].
    pub key_path: PathBuf,
    /// Purchased edition.
    pub tier: Tier,
    /// Name the license is issued to.
    pub name: String,
    /// Optional contact address.
    pub email: Option<String>,
    /// Optional license id; one is generated when absent.
    pub license_id: Option<String>,
    /// Optional expiry in Unix seconds.
    pub expires_at: Option<i64>,
    /// Optional machine cap.
    pub max_machines: Option<u64>,
    /// Optional agent cap.
    pub max_agents: Option<u64>,
    /// Optional message cap.
    pub max_messages: Option<u64>,
    /// Optional order reference.
    pub order_ref: Option<String>,
    /// Optional ledger path; defaults beside the private key.
    pub ledger_path: Option<PathBuf>,
    /// License file to write. Must not exist.
    pub out_path: PathBuf,
}

/// What [`sign`] produced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignOutcome {
    /// License id written into the payload.
    pub license_id: String,
    /// Key id taken from the private key file.
    pub key_id: String,
    /// Path of the armored license file.
    pub out_path: PathBuf,
    /// Path of the ledger that was appended to.
    pub ledger_path: PathBuf,
}

/// Current time in Unix seconds.
pub fn now_unix() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or(0)
}

/// Generates an Ed25519 key pair and writes it to `out_dir`.
///
/// Refuses to overwrite existing key files. Refuses to write inside a git work
/// tree unless `force_in_repo` is set, which prints a loud warning.
pub fn keygen(out_dir: &Path, key_id: &str, force_in_repo: bool) -> Result<GeneratedKey> {
    validate_key_id(key_id)?;
    fs::create_dir_all(out_dir)
        .map_err(|error| Error::new(format!("cannot create {}: {error}", out_dir.display())))?;
    let out_dir = out_dir
        .canonicalize()
        .map_err(|error| Error::new(format!("cannot resolve {}: {error}", out_dir.display())))?;

    match git_work_tree(&out_dir) {
        Some(root) if !force_in_repo => {
            return fail(format!(
                "refusing to write signing keys inside git work tree {}; pass --force-in-repo to override",
                root.display()
            ));
        }
        Some(root) => {
            eprintln!(
                "warning: writing signing keys inside git work tree {}",
                root.display()
            );
            eprintln!("warning: never commit private keys; *.private.key is gitignored");
        }
        None => {}
    }

    let private_path = out_dir.join(format!("crouton-{key_id}.private.key"));
    let public_path = out_dir.join(format!("crouton-{key_id}.public.key"));
    if private_path.exists() || public_path.exists() {
        return fail(format!(
            "refusing to overwrite existing key files in {}",
            out_dir.display()
        ));
    }

    let signing_key = SigningKey::generate(&mut OsRng);
    let private_line = format!(
        "{PRIVATE_KEY_PREFIX}:{key_id}:{}\n",
        STANDARD.encode(signing_key.to_bytes())
    );
    let public_line = format!(
        "{PUBLIC_KEY_PREFIX}:{key_id}:{}\n",
        STANDARD.encode(signing_key.verifying_key().to_bytes())
    );

    write_new(&private_path, &private_line, Some(0o600))?;
    restrict_to_owner(&private_path)?;
    if let Err(error) = write_new(&public_path, &public_line, None) {
        let _ = fs::remove_file(&private_path);
        return Err(error);
    }

    Ok(GeneratedKey {
        key_id: key_id.to_owned(),
        private_path,
        public_path,
    })
}

/// Reads a private key file written by [`keygen`].
pub fn read_private_key(path: &Path) -> Result<(String, SigningKey)> {
    let text = fs::read_to_string(path)
        .map_err(|error| Error::new(format!("cannot read {}: {error}", path.display())))?;
    let (key_id, encoded) = split_key_text(text.trim(), PRIVATE_KEY_PREFIX)?;
    let seed = decode_32(encoded, "private key seed")?;
    Ok((key_id.to_owned(), SigningKey::from_bytes(&seed)))
}

/// Reads a public key file written by [`keygen`].
pub fn read_public_key(path: &Path) -> Result<(String, [u8; 32])> {
    let text = fs::read_to_string(path)
        .map_err(|error| Error::new(format!("cannot read {}: {error}", path.display())))?;
    let (key_id, encoded) = split_key_text(text.trim(), PUBLIC_KEY_PREFIX)?;
    Ok((key_id.to_owned(), decode_32(encoded, "public key")?))
}

/// Issues a license: builds the payload, signs it, and records it in the ledger.
///
/// `now` is the issue time in Unix seconds. The payload is serialized once by
/// [`crouton_license::sign_license`] and the signature covers those exact bytes.
///
/// The ledger row is appended before the license file is written, so a failed
/// ledger write leaves nothing behind and the command can simply be retried.
pub fn sign(options: &SignOptions, now: i64) -> Result<SignOutcome> {
    let (key_id, signing_key) = read_private_key(&options.key_path)?;

    if options.out_path.exists() {
        return fail(format!(
            "refusing to overwrite {}",
            options.out_path.display()
        ));
    }

    let license_id = options
        .license_id
        .clone()
        .unwrap_or_else(|| format!("LIC-{}", Uuid::new_v4()));

    let mut payload = LicensePayload::new(
        key_id.as_str(),
        license_id.as_str(),
        options.tier,
        options.name.as_str(),
        now,
    );
    payload.licensee_email = options.email.clone();
    payload.expires_at = options.expires_at;
    payload.max_machines = options.max_machines.map(Some);
    payload.max_agents = options.max_agents.map(Some);
    payload.max_messages = options.max_messages.map(Some);
    payload.order_ref = options.order_ref.clone();

    let block = crouton_license::sign_license(&payload, &signing_key)?;

    let ledger_path = options
        .ledger_path
        .clone()
        .unwrap_or_else(|| default_ledger_path(&options.key_path));
    append_ledger(&ledger_path, &payload)?;
    write_new(&options.out_path, &block, None)?;

    Ok(SignOutcome {
        license_id,
        key_id,
        out_path: options.out_path.clone(),
        ledger_path,
    })
}

/// Verifies a license block against an explicit public key or the embedded keys.
///
/// `public_key` is a path to a public key file, a `crouton-ed25519-public-v1`
/// line, or base64 of the raw 32-byte key. When it carries no key id, the key
/// id named by the block is used. Without `public_key`, [`crouton_license::TRUSTED_KEYS`]
/// is used.
pub fn verify_license(
    text: &str,
    public_key: Option<&str>,
    now: i64,
) -> Result<crouton_license::License> {
    let Some(spec) = public_key else {
        return Ok(crouton_license::verify_embedded(text, now)?);
    };

    let (key_id, bytes) = resolve_public_key(spec)?;
    let key_id = match key_id {
        Some(key_id) => key_id,
        None => crouton_license::key_id_of(text)?,
    };
    Ok(crouton_license::verify(
        text,
        now,
        &[(key_id.as_str(), bytes)],
    )?)
}

/// Renders the public key as a Rust byte array literal for `TRUSTED_KEYS`, plus base64.
pub fn pubkey_literal(key_path: &Path) -> Result<String> {
    let (key_id, signing_key) = read_private_key(key_path)?;
    let bytes = signing_key.verifying_key().to_bytes();

    let mut literal = format!("(\"{key_id}\", [\n");
    for chunk in bytes.chunks(8) {
        let values: Vec<String> = chunk.iter().map(|byte| format!("0x{byte:02x}")).collect();
        literal.push_str(&format!("    {},\n", values.join(", ")));
    }
    literal.push_str("])\n");
    Ok(format!("{literal}base64: {}\n", STANDARD.encode(bytes)))
}

/// Parses `--expires-at` as Unix seconds or `YYYY-MM-DD` (UTC midnight).
pub fn parse_expires_at(value: &str) -> Result<i64> {
    let value = value.trim();
    if !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit()) {
        return value
            .parse::<i64>()
            .map_err(|error| Error::new(format!("invalid unix timestamp {value}: {error}")));
    }

    let mut parts = value.split('-');
    let (Some(year), Some(month), Some(day), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return fail(format!(
            "invalid date {value}: expected YYYY-MM-DD or Unix seconds"
        ));
    };
    if year.len() != 4 || month.len() != 2 || day.len() != 2 {
        return fail(format!("invalid date {value}: expected YYYY-MM-DD"));
    }
    let year: i64 = year
        .parse()
        .map_err(|_| Error::new(format!("invalid year in {value}")))?;
    let month: i64 = month
        .parse()
        .map_err(|_| Error::new(format!("invalid month in {value}")))?;
    let day: i64 = day
        .parse()
        .map_err(|_| Error::new(format!("invalid day in {value}")))?;

    if !(1970..=9999).contains(&year) {
        return fail(format!("invalid year in {value}: expected 1970..=9999"));
    }
    if !(1..=12).contains(&month) {
        return fail(format!("invalid month in {value}"));
    }
    if !(1..=days_in_month(year, month)).contains(&day) {
        return fail(format!("invalid day in {value}"));
    }

    Ok(days_from_civil(year, month, day) * 86_400)
}

fn validate_key_id(key_id: &str) -> Result<()> {
    let valid = !key_id.is_empty()
        && key_id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    if valid {
        Ok(())
    } else {
        fail("key id must be non-empty and use only letters, digits, '-' or '_'")
    }
}

fn split_key_text<'a>(text: &'a str, prefix: &str) -> Result<(&'a str, &'a str)> {
    let rest = text
        .strip_prefix(prefix)
        .ok_or_else(|| Error::new(format!("expected a {prefix} line")))?;
    let rest = rest
        .strip_prefix(':')
        .ok_or_else(|| Error::new(format!("malformed {prefix} line")))?;
    let (key_id, encoded) = rest
        .split_once(':')
        .ok_or_else(|| Error::new(format!("malformed {prefix} line")))?;
    validate_key_id(key_id)?;
    Ok((key_id, encoded))
}

fn decode_32(encoded: &str, what: &str) -> Result<[u8; 32]> {
    let bytes = STANDARD
        .decode(encoded.trim())
        .map_err(|error| Error::new(format!("invalid base64 in {what}: {error}")))?;
    bytes
        .as_slice()
        .try_into()
        .map_err(|_| Error::new(format!("{what} must be 32 bytes")))
}

fn parse_public_key_text(text: &str) -> Result<(Option<String>, [u8; 32])> {
    let text = text.trim();
    if text.starts_with(PUBLIC_KEY_PREFIX) {
        let (key_id, encoded) = split_key_text(text, PUBLIC_KEY_PREFIX)?;
        return Ok((Some(key_id.to_owned()), decode_32(encoded, "public key")?));
    }
    Ok((None, decode_32(text, "public key")?))
}

fn resolve_public_key(spec: &str) -> Result<(Option<String>, [u8; 32])> {
    let path = Path::new(spec);
    if path.is_file() {
        let text = fs::read_to_string(path)
            .map_err(|error| Error::new(format!("cannot read {}: {error}", path.display())))?;
        parse_public_key_text(&text)
    } else {
        parse_public_key_text(spec)
    }
}

fn git_work_tree(dir: &Path) -> Option<PathBuf> {
    dir.ancestors()
        .find(|path| path.join(".git").exists())
        .map(Path::to_path_buf)
}

fn default_ledger_path(key_path: &Path) -> PathBuf {
    key_path
        .parent()
        .unwrap_or_else(|| Path::new(""))
        .join(DEFAULT_LEDGER_FILE)
}

fn append_ledger(path: &Path, payload: &LicensePayload) -> Result<()> {
    let needs_header = match fs::metadata(path) {
        Ok(metadata) => metadata.len() == 0,
        Err(error) if error.kind() == io::ErrorKind::NotFound => true,
        Err(error) => {
            return fail(format!("cannot stat ledger {}: {error}", path.display()));
        }
    };

    let mut contents = String::new();
    if needs_header {
        contents.push_str(LEDGER_HEADER);
    }
    contents.push_str(&format!(
        "{},{},{},{},{},{}\n",
        csv_field(&payload.license_id),
        csv_field(&payload.tier),
        csv_field(&payload.licensee_name),
        csv_field(payload.licensee_email.as_deref().unwrap_or("")),
        csv_field(payload.order_ref.as_deref().unwrap_or("")),
        payload.issued_at
    ));

    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .map_err(|error| Error::new(format!("cannot open ledger {}: {error}", path.display())))?;
    file.write_all(contents.as_bytes())
        .map_err(|error| Error::new(format!("cannot write ledger {}: {error}", path.display())))
}

fn csv_field(value: &str) -> String {
    if value.chars().any(|c| matches!(c, ',' | '"' | '\n' | '\r')) {
        format!("\"{}\"", value.replace('"', "\"\""))
    } else {
        value.to_owned()
    }
}

fn write_new(path: &Path, contents: &str, mode: Option<u32>) -> Result<()> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    if let Some(mode) = mode {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(mode);
    }
    #[cfg(not(unix))]
    let _ = mode;

    let mut file = options.open(path).map_err(|error| {
        if error.kind() == io::ErrorKind::AlreadyExists {
            Error::new(format!("refusing to overwrite {}", path.display()))
        } else {
            Error::new(format!("cannot create {}: {error}", path.display()))
        }
    })?;
    file.write_all(contents.as_bytes())
        .map_err(|error| Error::new(format!("cannot write {}: {error}", path.display())))?;
    file.sync_all()
        .map_err(|error| Error::new(format!("cannot flush {}: {error}", path.display())))
}

#[cfg(unix)]
fn restrict_to_owner(path: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600)).map_err(|error| {
        Error::new(format!(
            "cannot set permissions on {}: {error}",
            path.display()
        ))
    })
}

#[cfg(not(unix))]
fn restrict_to_owner(_path: &Path) -> Result<()> {
    Ok(())
}

fn is_leap_year(year: i64) -> bool {
    (year % 4 == 0 && year % 100 != 0) || year % 400 == 0
}

fn days_in_month(year: i64, month: i64) -> i64 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if is_leap_year(year) => 29,
        2 => 28,
        _ => 0,
    }
}

fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let year_of_era = year - era * 400;
    let month_prime = (month + 9) % 12;
    let day_of_year = (153 * month_prime + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}
