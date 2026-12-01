use serde_json::Value;
use std::{
    ffi::OsStr,
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Output},
};
use uuid::Uuid;

const KEYCHAIN_SERVICE: &str = "com.crouton.machine-token";
const OPERATOR_TOKEN_SERVICE: &str = "com.crouton.operator-token";
const OPENCODE_SECRET_SERVICE: &str = "com.crouton.opencode-secret";

pub fn store_machine_token(machine_id: &str, token: &str) -> Result<(), String> {
    keyring::Entry::new(KEYCHAIN_SERVICE, machine_id)
        .map_err(|error| error.to_string())?
        .set_password(token)
        .map_err(|error| error.to_string())
}

pub fn machine_token(machine_id: &str) -> Result<String, String> {
    if let Ok(token) = std::env::var("CROUTON_MACHINE_TOKEN") {
        return Ok(token);
    }
    keyring::Entry::new(KEYCHAIN_SERVICE, machine_id)
        .map_err(|error| error.to_string())?
        .get_password()
        .map_err(|error| error.to_string())
}

pub fn operator_token() -> Result<String, String> {
    if let Ok(token) = std::env::var("CROUTON_OPERATOR_TOKEN")
        && !token.trim().is_empty()
    {
        return Ok(token);
    }
    keyring::Entry::new(OPERATOR_TOKEN_SERVICE, "default")
        .map_err(|error| error.to_string())?
        .get_password()
        .and_then(|token| {
            if token.trim().is_empty() {
                Err(keyring::Error::NoEntry)
            } else {
                Ok(token)
            }
        })
        .map_err(|error| error.to_string())
}

pub fn store_operator_token(token: &str) -> Result<(), String> {
    if token.trim().is_empty() {
        return Err("operator token cannot be empty".to_owned());
    }
    keyring::Entry::new(OPERATOR_TOKEN_SERVICE, "default")
        .map_err(|error| error.to_string())?
        .set_password(token)
        .map_err(|error| error.to_string())
}

pub fn resolve_secret(name: &str) -> Result<String, String> {
    keyring::Entry::new(OPENCODE_SECRET_SERVICE, name)
        .map_err(|error| error.to_string())?
        .get_password()
        .map_err(|error| error.to_string())
}

pub fn config_repo() -> Result<PathBuf, String> {
    std::env::var_os("CROUTON_CONFIG_REPO")
        .map(PathBuf::from)
        .ok_or_else(|| "set CROUTON_CONFIG_REPO to the opencode config git repository".to_owned())
}

pub fn git_status(repo: &Path) -> Result<String, String> {
    let output = git(repo, ["status", "--short"])?;
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

pub fn pull_preview(repo: &Path) -> Result<(String, String), String> {
    git(repo, ["fetch", "--all", "--prune"])?;
    let upstream = String::from_utf8_lossy(
        &git(
            repo,
            ["rev-parse", "--abbrev-ref", "--symbolic-full-name", "@{u}"],
        )?
        .stdout,
    )
    .trim()
    .to_owned();
    let diff =
        String::from_utf8_lossy(&git(repo, ["diff", "--no-ext-diff", "HEAD", &upstream])?.stdout)
            .into_owned();
    Ok((upstream, diff))
}

pub fn apply_pull(repo: &Path, upstream: &str) -> Result<String, String> {
    let upstream_ref = validate_git_ref(upstream)?;
    let output = git(repo, ["merge", "--ff-only", &upstream_ref])?;
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

pub fn push(repo: &Path, commit_message: &str) -> Result<(), String> {
    ensure_overlay(repo)?;
    let secrets = find_secret_like_values(repo)?;
    if !secrets.is_empty() {
        return Err(format!(
            "refusing to push: possible committed secret(s):\n{}",
            secrets.join("\n")
        ));
    }
    let overlay = overlay_path(repo);
    let overlay_relative = format!(
        "hosts/{}",
        overlay
            .file_name()
            .ok_or_else(|| "invalid overlay path".to_owned())?
            .to_string_lossy()
    );
    let mut paths = vec![overlay_relative.as_str()];
    if repo.join("opencode.json").exists() {
        paths.push("opencode.json");
    }
    let mut status_args = vec!["status", "--short", "--"];
    status_args.extend(paths.iter().copied());
    let config_status = String::from_utf8_lossy(&git(repo, status_args)?.stdout).into_owned();
    if config_status.trim().is_empty() {
        git(repo, ["push"])?;
        return Ok(());
    }
    let mut add_args = vec!["add", "--"];
    add_args.extend(paths.iter().copied());
    git(repo, add_args)?;
    let mut commit_args = vec!["commit", "--only", "-m", commit_message, "--"];
    commit_args.extend(paths.iter().copied());
    git(repo, commit_args)?;
    git(repo, ["push"])?;
    Ok(())
}

pub fn overlay_path(repo: &Path) -> PathBuf {
    repo.join("hosts")
        .join(format!("{}.json", local_hostname()))
}

pub fn ensure_overlay(repo: &Path) -> Result<PathBuf, String> {
    let path = overlay_path(repo);
    let parent = path
        .parent()
        .ok_or_else(|| "invalid overlay path".to_owned())?;
    fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    match fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
    {
        Ok(mut file) => {
            use std::io::Write;
            file.write_all(b"{}\n").map_err(|error| error.to_string())?;
        }
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error.to_string()),
    }
    Ok(path)
}

pub fn effective_config(repo: &Path) -> Result<Value, String> {
    let shared = read_json_if_exists(&repo.join("opencode.json"))?;
    let overlay = read_json_if_exists(&ensure_overlay(repo)?)?;
    let mut config = shared;
    merge(&mut config, overlay);
    resolve_secret_references(&mut config)?;
    Ok(config)
}

pub fn materialize_effective_config() -> Result<Option<PathBuf>, String> {
    let Some(repo) = std::env::var_os("CROUTON_CONFIG_REPO").map(PathBuf::from) else {
        return Ok(None);
    };
    let config = effective_config(&repo)?;
    let path = std::env::temp_dir().join(format!(
        "crouton-{}-{}.json",
        std::process::id(),
        Uuid::new_v4()
    ));
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&path).map_err(|error| error.to_string())?;
    let contents = serde_json::to_string(&config).map_err(|error| error.to_string())?;
    if let Err(error) = file
        .write_all(contents.as_bytes())
        .and_then(|()| file.sync_all())
    {
        let _ = fs::remove_file(&path);
        return Err(error.to_string());
    }
    Ok(Some(path))
}

fn read_json_if_exists(path: &Path) -> Result<Value, String> {
    if !path.exists() {
        return Ok(Value::Object(Default::default()));
    }
    let text = fs::read_to_string(path).map_err(|error| error.to_string())?;
    serde_json::from_str(&text).map_err(|error| format!("{}: {error}", path.display()))
}

fn merge(target: &mut Value, overlay: Value) {
    match (target, overlay) {
        (Value::Object(target), Value::Object(overlay)) => {
            for (key, value) in overlay {
                merge(target.entry(key).or_insert(Value::Null), value);
            }
        }
        (target, overlay) => *target = overlay,
    }
}

fn resolve_secret_references(value: &mut Value) -> Result<(), String> {
    match value {
        Value::Object(values) => {
            for value in values.values_mut() {
                resolve_secret_references(value)?;
            }
        }
        Value::Array(values) => {
            for value in values {
                resolve_secret_references(value)?;
            }
        }
        Value::String(value) if value.starts_with("secret://") => {
            let name = value.trim_start_matches("secret://");
            if name.is_empty() {
                return Err("empty secret reference in opencode config".to_owned());
            }
            *value = resolve_secret(name)?;
        }
        _ => {}
    }
    Ok(())
}

pub fn find_secret_like_values(root: &Path) -> Result<Vec<String>, String> {
    let mut findings = Vec::new();
    scan_directory(root, root, &mut findings)?;
    Ok(findings)
}

fn scan_directory(root: &Path, directory: &Path, findings: &mut Vec<String>) -> Result<(), String> {
    for entry in fs::read_dir(directory).map_err(|error| error.to_string())? {
        let entry = entry.map_err(|error| error.to_string())?;
        let file_type = entry.file_type().map_err(|error| error.to_string())?;
        let path = entry.path();
        if file_type.is_dir() {
            if entry.file_name() != OsStr::new(".git") {
                scan_directory(root, &path, findings)?;
            }
            continue;
        }
        if !file_type.is_file() || path.extension() == Some(OsStr::new("lock")) {
            continue;
        }
        let contents = fs::read_to_string(&path).unwrap_or_default();
        if let Ok(value) = serde_json::from_str::<Value>(&contents) {
            let relative = path.strip_prefix(root).unwrap_or(&path);
            scan_json_secrets(&value, "", &format!("{}", relative.display()), findings);
            continue;
        }
        for (index, line) in contents.lines().enumerate() {
            let lowercase = line.to_ascii_lowercase();
            let key_looks_secret = ["api_key", "apikey", "access_token", "password", "secret"]
                .iter()
                .any(|key| lowercase.contains(key));
            let has_inline_secret = [
                "ghp_",
                "github_pat_",
                "sk-",
                "xoxb-",
                "-----begin private key",
            ]
            .iter()
            .any(|marker| lowercase.contains(marker));
            let placeholder =
                line.contains("secret://") || line.contains("${") || line.contains("***");
            if has_inline_secret || (key_looks_secret && !placeholder && has_nonempty_value(line)) {
                let relative = path.strip_prefix(root).unwrap_or(&path);
                findings.push(format!(
                    "{}:{}: possible secret value",
                    relative.display(),
                    index + 1
                ));
            }
        }
    }
    Ok(())
}

fn scan_json_secrets(value: &Value, parent: &str, path: &str, findings: &mut Vec<String>) {
    match value {
        Value::Object(object) => {
            for (key, value) in object {
                let key_path = if parent.is_empty() {
                    key.clone()
                } else {
                    format!("{parent}.{key}")
                };
                let key_looks_secret = ["api_key", "apikey", "access_token", "password", "secret"]
                    .iter()
                    .any(|marker| key.to_ascii_lowercase().contains(marker));
                if key_looks_secret
                    && value.as_str().is_some_and(|text| {
                        !text.is_empty()
                            && !text.starts_with("secret://")
                            && !text.contains("${")
                            && text != "***"
                    })
                {
                    findings.push(format!("{path}:{key_path}: possible secret value"));
                }
                scan_json_secrets(value, &key_path, path, findings);
            }
        }
        Value::Array(values) => {
            for (index, value) in values.iter().enumerate() {
                scan_json_secrets(value, &format!("{parent}[{index}]"), path, findings);
            }
        }
        Value::String(value)
            if [
                "ghp_",
                "github_pat_",
                "sk-",
                "xoxb-",
                "-----begin private key",
            ]
            .iter()
            .any(|marker| value.to_ascii_lowercase().contains(marker)) =>
        {
            findings.push(format!("{path}:{parent}: possible secret token"));
        }
        _ => {}
    }
}

fn has_nonempty_value(line: &str) -> bool {
    line.split_once(':')
        .or_else(|| line.split_once('='))
        .is_some_and(|(_, value)| {
            let value = value.trim().trim_matches(['"', '\'', ',', ' ']);
            !value.is_empty() && value != "null"
        })
}

fn local_hostname() -> String {
    let hostname = std::env::var("HOSTNAME")
        .ok()
        .filter(|hostname| !hostname.trim().is_empty())
        .or_else(|| {
            Command::new("hostname")
                .output()
                .ok()
                .filter(|output| output.status.success())
                .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_owned())
        })
        .filter(|hostname| !hostname.is_empty())
        .unwrap_or_else(|| "unknown-host".to_owned());
    let safe: String = hostname
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || matches!(character, '-' | '_' | '.') {
                character
            } else {
                '_'
            }
        })
        .collect();
    if safe == "." || safe == ".." {
        "unknown-host".to_owned()
    } else {
        safe
    }
}

fn validate_git_ref(reference: &str) -> Result<String, String> {
    if reference.is_empty()
        || reference.starts_with('-')
        || reference.contains(['\n', '\r', '\0'])
        || reference.split('/').any(|part| part == ".." || part == ".")
    {
        return Err("invalid upstream git reference".to_owned());
    }
    Ok(reference.to_owned())
}

fn git<I, S>(repo: &Path, arguments: I) -> Result<Output, String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let output = Command::new("git")
        .args(arguments)
        .current_dir(repo)
        .output()
        .map_err(|error| format!("could not run git: {error}"))?;
    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).trim().to_owned());
    }
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overlay_recursively_overrides_shared_json() {
        let mut shared: Value = serde_json::json!({
            "model": "shared",
            "provider": { "id": "shared", "options": { "temperature": 0.2 } }
        });
        merge(
            &mut shared,
            serde_json::json!({
                "provider": { "id": "local", "options": { "temperature": 0.7 } }
            }),
        );
        assert_eq!(
            shared,
            serde_json::json!({
                "model": "shared",
                "provider": { "id": "local", "options": { "temperature": 0.7 } }
            })
        );
    }

    #[test]
    fn secret_check_flags_plaintext_but_allows_named_references() {
        let root = std::env::temp_dir().join(format!(
            "crouton-config-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&root).unwrap();
        fs::write(
            root.join("opencode.json"),
            r#"{"api_key":"secret://provider-key","password":"insecure-value"}"#,
        )
        .unwrap();
        let findings = find_secret_like_values(&root).unwrap();
        assert_eq!(findings.len(), 1);
        assert!(findings[0].contains("opencode.json:password"));
        fs::remove_dir_all(root).unwrap();
    }
}
