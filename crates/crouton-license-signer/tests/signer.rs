use std::fs;
use std::path::Path;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use crouton_license::{Tier, verify};
use crouton_license_signer::{
    GeneratedKey, SignOptions, keygen, parse_expires_at, read_public_key, sign, verify_license,
};

const ISSUED_AT: i64 = 1_700_000_000;

fn generate_keys(temp: &Path) -> GeneratedKey {
    keygen(&temp.join("keys"), "k1", false).expect("keygen")
}

fn sign_options(private_key: &Path, out: &Path) -> SignOptions {
    SignOptions {
        key_path: private_key.to_path_buf(),
        tier: Tier::Team,
        name: "Ada Lovelace".to_owned(),
        email: Some("ada@example.com".to_owned()),
        license_id: Some("LIC-TEST-1".to_owned()),
        expires_at: None,
        max_machines: Some(4),
        max_agents: None,
        max_messages: Some(500),
        order_ref: Some("ORD-1".to_owned()),
        ledger_path: None,
        out_path: out.to_path_buf(),
    }
}

fn public_key_path(keys: &GeneratedKey) -> String {
    keys.public_path
        .to_str()
        .expect("public key path is utf-8")
        .to_owned()
}

fn flip_payload_byte(text: &str) -> String {
    let body: String = text
        .lines()
        .filter(|line| !line.starts_with("-----"))
        .collect::<Vec<_>>()
        .join("");
    let (payload, signature) = body.split_once('.').expect("separator");
    let mut bytes = STANDARD.decode(payload).expect("payload base64");
    // Keep the JSON valid and the key id intact so the signature is what fails.
    let position = bytes
        .iter()
        .position(|byte| *byte == b'A')
        .expect("name byte");
    bytes[position] = b'E';
    format!(
        "-----BEGIN CROUTON LICENSE-----\n{}\n.{}\n-----END CROUTON LICENSE-----\n",
        STANDARD.encode(&bytes),
        signature
    )
}

#[test]
fn keygen_sign_verify_roundtrip() {
    let temp = tempfile::tempdir().expect("tempdir");
    let keys = generate_keys(temp.path());
    let out = temp.path().join("crouton.lic");

    let outcome = sign(&sign_options(&keys.private_path, &out), ISSUED_AT).expect("sign");
    assert_eq!(outcome.license_id, "LIC-TEST-1");
    assert_eq!(outcome.key_id, "k1");

    let text = fs::read_to_string(&out).expect("read license");
    let license = verify_license(&text, Some(&public_key_path(&keys)), ISSUED_AT + 10)
        .expect("verify with the matching public key");

    assert_eq!(license.license_id(), "LIC-TEST-1");
    assert_eq!(license.key_id(), "k1");
    assert_eq!(license.tier(), Tier::Team);
    assert_eq!(license.licensee_name(), "Ada Lovelace");
    assert_eq!(license.licensee_email(), Some("ada@example.com"));
    assert_eq!(license.issued_at(), ISSUED_AT);
    assert_eq!(license.order_ref(), Some("ORD-1"));
    assert_eq!(license.effective_limits().machines, Some(4));
    assert_eq!(license.effective_limits().messages, Some(500));

    let ledger = fs::read_to_string(&outcome.ledger_path).expect("read ledger");
    assert!(ledger.starts_with("license_id,tier,name,email,order_ref,issued_at\n"));
    assert!(
        ledger.contains("LIC-TEST-1,team,Ada Lovelace,ada@example.com,ORD-1,1700000000\n"),
        "unexpected ledger: {ledger}"
    );
}

#[test]
fn tampered_payload_byte_is_rejected() {
    let temp = tempfile::tempdir().expect("tempdir");
    let keys = generate_keys(temp.path());
    let out = temp.path().join("crouton.lic");
    sign(&sign_options(&keys.private_path, &out), ISSUED_AT).expect("sign");

    let text = fs::read_to_string(&out).expect("read license");
    let tampered = flip_payload_byte(&text);

    let error = verify_license(&tampered, Some(&public_key_path(&keys)), ISSUED_AT + 10)
        .expect_err("rejects a tampered payload");
    assert!(
        error.to_string().contains("signature"),
        "unexpected error: {error}"
    );
}

#[test]
fn keygen_refuses_to_overwrite() {
    let temp = tempfile::tempdir().expect("tempdir");
    let keys = generate_keys(temp.path());

    let error = keygen(keys.private_path.parent().expect("parent"), "k1", false)
        .expect_err("refuses to overwrite");
    assert!(
        error.to_string().contains("overwrite"),
        "unexpected error: {error}"
    );
}

#[test]
fn keygen_refuses_git_work_tree_unless_forced() {
    let temp = tempfile::tempdir().expect("tempdir");
    fs::create_dir(temp.path().join(".git")).expect("create .git");
    let out_dir = temp.path().join("keys");

    let error = keygen(&out_dir, "k1", false).expect_err("refuses inside a git work tree");
    assert!(
        error.to_string().contains("git work tree"),
        "unexpected error: {error}"
    );

    let generated = keygen(&out_dir, "k1", true).expect("forced keygen");
    assert!(generated.private_path.is_file());
    assert!(generated.public_path.is_file());
}

#[test]
fn sign_output_verifies_with_crouton_license() {
    let temp = tempfile::tempdir().expect("tempdir");
    let keys = generate_keys(temp.path());
    let out = temp.path().join("crouton.lic");
    sign(&sign_options(&keys.private_path, &out), ISSUED_AT).expect("sign");

    let text = fs::read_to_string(&out).expect("read license");
    let (key_id, public) = read_public_key(&keys.public_path).expect("read public key");

    let license = verify(&text, ISSUED_AT + 10, &[(key_id.as_str(), public)])
        .expect("verifies with crouton_license::verify");

    assert_eq!(license.licensee_name(), "Ada Lovelace");
    assert_eq!(license.key_id(), "k1");
}

#[test]
fn sign_refuses_to_overwrite_output() {
    let temp = tempfile::tempdir().expect("tempdir");
    let keys = generate_keys(temp.path());
    let out = temp.path().join("crouton.lic");

    sign(&sign_options(&keys.private_path, &out), ISSUED_AT).expect("sign");
    let error = sign(&sign_options(&keys.private_path, &out), ISSUED_AT)
        .expect_err("refuses to overwrite the license");
    assert!(
        error.to_string().contains("overwrite"),
        "unexpected error: {error}"
    );
}

#[cfg(unix)]
#[test]
fn private_key_file_is_owner_only() {
    use std::os::unix::fs::PermissionsExt;

    let temp = tempfile::tempdir().expect("tempdir");
    let keys = generate_keys(temp.path());

    let mode = fs::metadata(&keys.private_path)
        .expect("private key metadata")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(mode, 0o600);
}

#[test]
fn expires_at_accepts_unix_seconds_and_dates() {
    assert_eq!(parse_expires_at("1800000000").expect("unix"), 1_800_000_000);
    assert_eq!(parse_expires_at("2024-01-01").expect("date"), 1_704_067_200);
    assert!(parse_expires_at("2024-02-30").is_err());
    assert!(parse_expires_at("not-a-date").is_err());
}

#[test]
fn failed_ledger_write_leaves_no_license_file() {
    let temp = tempfile::tempdir().expect("tempdir");
    let keys = generate_keys(temp.path());
    let out = temp.path().join("crouton.lic");

    let mut options = sign_options(&keys.private_path, &out);
    options.ledger_path = Some(temp.path().join("missing").join("license-ledger.csv"));

    let error = sign(&options, ISSUED_AT).expect_err("ledger write fails");
    assert!(
        error.to_string().contains("ledger"),
        "unexpected error: {error}"
    );
    assert!(
        !out.exists(),
        "a failed ledger write must not leave a license"
    );

    let outcome = sign(&sign_options(&keys.private_path, &out), ISSUED_AT).expect("retry succeeds");
    assert!(outcome.out_path.is_file());
}
