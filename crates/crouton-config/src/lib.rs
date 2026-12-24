#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used))]

use serde_json::Value;
use std::{
    collections::BTreeMap,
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
const SECRETS_FILE_NAME: &str = "secrets.json";
const CONFIG_DIR_ENV: &str = "CROUTON_CONFIG_DIR";
const SECRET_BACKEND_ENV: &str = "CROUTON_SECRET_BACKEND";

type SecretMap = BTreeMap<String, BTreeMap<String, String>>;

pub fn store_machine_token(machine_id: &str, token: &str) -> Result<(), String> {
    store_secret(KEYCHAIN_SERVICE, machine_id, token)
}

pub fn machine_token(machine_id: &str) -> Result<String, String> {
    if let Ok(token) = std::env::var("CROUTON_MACHINE_TOKEN") {
        return Ok(token);
    }
    load_secret(KEYCHAIN_SERVICE, machine_id)
}

pub fn operator_token() -> Result<String, String> {
    if let Ok(token) = std::env::var("CROUTON_OPERATOR_TOKEN")
        && !token.trim().is_empty()
    {
        return Ok(token);
    }
    let token = load_secret(OPERATOR_TOKEN_SERVICE, "default")?;
    if token.trim().is_empty() {
        return Err(keyring::Error::NoEntry.to_string());
    }
    Ok(token)
}

pub fn store_operator_token(token: &str) -> Result<(), String> {
    if token.trim().is_empty() {
        return Err("operator token cannot be empty".to_owned());
    }
    store_secret(OPERATOR_TOKEN_SERVICE, "default", token)
}

pub fn resolve_secret(name: &str) -> Result<String, String> {
    load_secret(OPENCODE_SECRET_SERVICE, name)
}

fn store_secret(service: &str, account: &str, secret: &str) -> Result<(), String> {
    if file_backend_requested() {
        return file_store_set(&secrets_path()?, service, account, secret);
    }
    match keyring::Entry::new(service, account).and_then(|entry| entry.set_password(secret)) {
        Ok(()) => Ok(()),
        Err(error) if backend_unavailable(&error) => {
            file_store_set(&secrets_path()?, service, account, secret)
        }
        Err(error) => Err(error.to_string()),
    }
}

fn load_secret(service: &str, account: &str) -> Result<String, String> {
    if file_backend_requested() {
        return file_store_get(&secrets_path()?, service, account);
    }
    match keyring::Entry::new(service, account).and_then(|entry| entry.get_password()) {
        Ok(secret) => Ok(secret),
        Err(error) if backend_unavailable(&error) => {
            file_store_get(&secrets_path()?, service, account)
        }
        Err(error) => Err(error.to_string()),
    }
}

fn backend_unavailable(error: &keyring::Error) -> bool {
    // Only Linux has a supported headless case with no Secret Service; elsewhere a
    // backend failure should surface rather than downgrade secrets to a plain file.
    cfg!(target_os = "linux")
        && matches!(
            error,
            keyring::Error::NoStorageAccess(_) | keyring::Error::PlatformFailure(_)
        )
}

fn file_backend_requested() -> bool {
    std::env::var(SECRET_BACKEND_ENV).is_ok_and(|backend| backend.eq_ignore_ascii_case("file"))
}

fn config_dir() -> Result<PathBuf, String> {
    if let Some(dir) = std::env::var_os(CONFIG_DIR_ENV).filter(|dir| !dir.is_empty()) {
        return Ok(PathBuf::from(dir));
    }
    if let Some(dir) = std::env::var_os("XDG_CONFIG_HOME").filter(|dir| !dir.is_empty()) {
        return Ok(PathBuf::from(dir).join("crouton"));
    }
    let home = std::env::var_os("HOME")
        .filter(|home| !home.is_empty())
        .ok_or_else(|| format!("set {CONFIG_DIR_ENV} or HOME to locate the crouton config dir"))?;
    Ok(PathBuf::from(home).join(".config").join("crouton"))
}

fn secrets_path() -> Result<PathBuf, String> {
    Ok(config_dir()?.join(SECRETS_FILE_NAME))
}

fn file_store_set(path: &Path, service: &str, account: &str, secret: &str) -> Result<(), String> {
    let parent = path
        .parent()
        .ok_or_else(|| "invalid secrets file path".to_owned())?;
    create_private_dir(parent)?;
    let _lock = lock_secrets(path)?;
    let mut secrets = read_secrets(path)?;
    secrets
        .entry(service.to_owned())
        .or_default()
        .insert(account.to_owned(), secret.to_owned());
    write_secrets(path, &secrets)
}

// Held across the whole read-modify-write so concurrent writers cannot drop each
// other's entries; the advisory lock is released when the returned file drops.
fn lock_secrets(path: &Path) -> Result<fs::File, String> {
    let lock_path = lock_path(path);
    let mut options = fs::OpenOptions::new();
    options.write(true).create(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let file = options
        .open(&lock_path)
        .map_err(|error| format!("{}: {error}", lock_path.display()))?;
    fs4::FileExt::lock(&file).map_err(|error| format!("{}: {error}", lock_path.display()))?;
    Ok(file)
}

fn lock_path(path: &Path) -> PathBuf {
    let mut name = path
        .file_name()
        .map(OsStr::to_os_string)
        .unwrap_or_default();
    name.push(".lock");
    path.with_file_name(name)
}

fn file_store_get(path: &Path, service: &str, account: &str) -> Result<String, String> {
    read_secrets(path)?
        .get(service)
        .and_then(|accounts| accounts.get(account))
        .cloned()
        .ok_or_else(|| keyring::Error::NoEntry.to_string())
}

fn read_secrets(path: &Path) -> Result<SecretMap, String> {
    match fs::read(path) {
        Ok(contents) => serde_json::from_slice(&contents)
            .map_err(|error| format!("{}: {error}", path.display())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(SecretMap::new()),
        Err(error) => Err(error.to_string()),
    }
}

fn write_secrets(path: &Path, secrets: &SecretMap) -> Result<(), String> {
    let parent = path
        .parent()
        .ok_or_else(|| "invalid secrets file path".to_owned())?;
    let contents = serde_json::to_vec_pretty(secrets).map_err(|error| error.to_string())?;
    let temp = temp_path(path, parent);
    create_private_file(&temp, &contents)?;
    fs::rename(&temp, path).map_err(|error| {
        let _ = fs::remove_file(&temp);
        error.to_string()
    })
}

fn temp_path(path: &Path, parent: &Path) -> PathBuf {
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    parent.join(format!(".{name}.{}.tmp", Uuid::new_v4().simple()))
}

fn create_private_dir(dir: &Path) -> Result<(), String> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(dir).map_err(|error| error.to_string())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))
            .map_err(|error| error.to_string())?;
    }
    Ok(())
}

fn create_private_file(path: &Path, contents: &[u8]) -> Result<(), String> {
    let mut options = fs::OpenOptions::new();
    // create_new fails on an existing path, including a symlink, so a planted
    // link cannot redirect the secrets to another file.
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options
        .open(path)
        .map_err(|error| format!("{}: {error}", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(fs::Permissions::from_mode(0o600))
            .map_err(|error| error.to_string())?;
    }
    if let Err(error) = file.write_all(contents).and_then(|()| file.sync_all()) {
        let _ = fs::remove_file(path);
        return Err(error.to_string());
    }
    Ok(())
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

    fn temp_config_dir(label: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!(
            "crouton-secrets-{}-{nanos}-{label}",
            std::process::id()
        ))
    }

    fn secret_helper_command(dir: &Path, action: &str) -> Command {
        let exe = std::env::current_exe().unwrap();
        let mut command = Command::new(exe);
        command
            .args([
                "--exact",
                "tests::secret_file_helper",
                "--ignored",
                "--nocapture",
            ])
            .env(CONFIG_DIR_ENV, dir)
            .env(SECRET_BACKEND_ENV, "file")
            .env("CROUTON_TEST_SECRET_ACTION", action)
            .env("CROUTON_TEST_SECRET_OUTPUT", dir.join("read-token"))
            .env_remove("CROUTON_MACHINE_TOKEN");
        command
    }

    fn run_secret_helper(dir: &Path, action: &str, token_env: Option<&str>) -> Output {
        let mut command = secret_helper_command(dir, action);
        if let Some(token) = token_env {
            command.env("CROUTON_MACHINE_TOKEN", token);
        }
        command.output().unwrap()
    }

    #[test]
    #[ignore = "helper process for the cross-process secret tests"]
    fn secret_file_helper() {
        let output = std::env::var_os("CROUTON_TEST_SECRET_OUTPUT")
            .map(PathBuf::from)
            .expect("helper needs CROUTON_TEST_SECRET_OUTPUT");
        match std::env::var("CROUTON_TEST_SECRET_ACTION").as_deref() {
            Ok("write") => store_machine_token("machine-process", "process-token").unwrap(),
            Ok("write-many") => {
                let prefix = std::env::var("CROUTON_TEST_SECRET_PREFIX")
                    .expect("helper needs CROUTON_TEST_SECRET_PREFIX");
                for index in 0..CONCURRENT_WRITER_ENTRIES {
                    store_machine_token(&format!("{prefix}-{index}"), "shared-token").unwrap();
                }
            }
            Ok("read") => {
                let token = machine_token("machine-process").unwrap();
                fs::write(output, token).unwrap();
            }
            other => panic!("unexpected secret helper action: {other:?}"),
        }
    }

    fn read_helper_token(dir: &Path) -> String {
        fs::read_to_string(dir.join("read-token")).unwrap()
    }

    const CONCURRENT_WRITERS: usize = 8;
    const CONCURRENT_WRITER_ENTRIES: usize = 10;

    #[test]
    fn concurrent_writers_keep_every_entry() {
        use std::process::Stdio;
        let dir = temp_config_dir("concurrent");
        let mut children = Vec::new();
        for writer in 0..CONCURRENT_WRITERS {
            let mut command = secret_helper_command(&dir, "write-many");
            command
                .env("CROUTON_TEST_SECRET_PREFIX", format!("writer-{writer}"))
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            children.push((writer, command.spawn().unwrap()));
        }
        for (writer, child) in children {
            let output = child.wait_with_output().unwrap();
            assert!(
                output.status.success(),
                "writer {writer} failed: {}",
                String::from_utf8_lossy(&output.stderr)
            );
        }
        let secrets = read_secrets(&dir.join(SECRETS_FILE_NAME)).unwrap();
        let accounts = secrets.get(KEYCHAIN_SERVICE).unwrap();
        assert_eq!(
            accounts.len(),
            CONCURRENT_WRITERS * CONCURRENT_WRITER_ENTRIES
        );
        for writer in 0..CONCURRENT_WRITERS {
            for index in 0..CONCURRENT_WRITER_ENTRIES {
                assert!(
                    accounts.contains_key(&format!("writer-{writer}-{index}")),
                    "writer {writer} entry {index} was lost"
                );
            }
        }
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    #[cfg(unix)]
    fn temp_file_does_not_follow_planted_symlink() {
        let dir = temp_config_dir("symlink");
        create_private_dir(&dir).unwrap();
        let target = dir.join("symlink-target");
        let planted = dir.join("planted.tmp");
        std::os::unix::fs::symlink(&target, &planted).unwrap();
        assert!(create_private_file(&planted, b"planted-secret").is_err());
        assert!(
            !target.exists(),
            "secrets were written through the planted symlink"
        );
        assert!(
            fs::symlink_metadata(&planted)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    #[cfg(unix)]
    fn write_secrets_replaces_a_symlinked_target_without_following_it() {
        let dir = temp_config_dir("symlink-target");
        create_private_dir(&dir).unwrap();
        let path = dir.join(SECRETS_FILE_NAME);
        let outside = dir.join("outside.json");
        fs::write(&outside, b"{}").unwrap();
        std::os::unix::fs::symlink(&outside, &path).unwrap();
        file_store_set(&path, KEYCHAIN_SERVICE, "machine-link", "link-token").unwrap();
        assert_eq!(fs::read(&outside).unwrap(), b"{}");
        assert!(
            !fs::symlink_metadata(&path)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(
            file_store_get(&path, KEYCHAIN_SERVICE, "machine-link").unwrap(),
            "link-token"
        );
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn machine_token_persists_across_processes_with_file_backend() {
        let dir = temp_config_dir("persist");
        let write = run_secret_helper(&dir, "write", None);
        assert!(
            write.status.success(),
            "write helper failed: {}",
            String::from_utf8_lossy(&write.stderr)
        );
        let read = run_secret_helper(&dir, "read", None);
        assert!(
            read.status.success(),
            "read helper failed: {}",
            String::from_utf8_lossy(&read.stderr)
        );
        assert_eq!(read_helper_token(&dir), "process-token");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn machine_token_env_override_wins_over_file_backend() {
        let dir = temp_config_dir("env");
        let write = run_secret_helper(&dir, "write", None);
        assert!(
            write.status.success(),
            "write helper failed: {}",
            String::from_utf8_lossy(&write.stderr)
        );
        let read = run_secret_helper(&dir, "read", Some("env-token"));
        assert!(
            read.status.success(),
            "read helper failed: {}",
            String::from_utf8_lossy(&read.stderr)
        );
        assert_eq!(read_helper_token(&dir), "env-token");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn secrets_file_is_private_on_unix() {
        let dir = temp_config_dir("perms");
        let path = dir.join(SECRETS_FILE_NAME);
        file_store_set(&path, KEYCHAIN_SERVICE, "machine-perms", "perm-token").unwrap();
        assert_eq!(
            file_store_get(&path, KEYCHAIN_SERVICE, "machine-perms").unwrap(),
            "perm-token"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let file_mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(file_mode, 0o600);
            let dir_mode = fs::metadata(&dir).unwrap().permissions().mode() & 0o777;
            assert_eq!(dir_mode, 0o700);
        }
        fs::remove_dir_all(&dir).unwrap();
    }
}
