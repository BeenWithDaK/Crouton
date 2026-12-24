# crouton-license

Offline Ed25519 license verification for Crouton. No network access, no
registry calls: a license is a signed text block and the trusted public keys
are compiled in.

## Format

The default file name is `crouton.lic`:

```text
-----BEGIN CROUTON LICENSE-----
<base64 of the UTF-8 JSON payload, optionally wrapped at 76 characters>
.<base64 of the 64-byte Ed25519 signature>
-----END CROUTON LICENSE-----
```

The signature covers the exact decoded payload bytes, so the payload is never
re-serialized during verification. Parsing strips the `BEGIN`/`END` lines and
all whitespace, splits the remainder on the single `.`, base64-decodes both
halves, verifies, and only then parses the JSON. Input over 16 KiB is rejected.

## Payload

```json
{
  "format": 1,
  "key_id": "k1",
  "license_id": "LIC-2026-0001",
  "product": "crouton",
  "tier": "individual",
  "licensee_name": "Ada Lovelace",
  "licensee_email": "ada@example.com",
  "issued_at": 1767225600,
  "expires_at": 1800000000,
  "updates_until": 1790000000,
  "max_machines": 4,
  "max_agents": null,
  "max_messages": 500,
  "order_ref": "ORD-1234"
}
```

- `format` must be `1`, `product` must be `crouton`, and `tier` must be
  `individual` or `team`.
- `issued_at`, `expires_at`, and `updates_until` are Unix seconds.
  `expires_at` and `updates_until` are optional; `updates_until` is
  informational and not enforced.
- `max_machines`, `max_agents`, and `max_messages` are `Option<Option<u64>>`:
  a missing field uses the tier default, an explicit `null` means unlimited,
  and a number sets the cap. Both tiers default to unlimited.
- Unknown fields are ignored, so the payload can grow without breaking old
  clients.

## Verification

```rust
use crouton_license::{load_from_path, resolve_license_path, verify};

let status = load_from_path(&resolve_license_path(db_path), now_unix);
println!("{status} limits: {}", status.limits());
```

`verify(text, now_unix, keys)` reports `Malformed`, `UnknownKey`,
`BadSignature`, `Unsupported`, `NotYetValid`, or `Expired`. `load_from_path`
never fails: a missing file, an unreadable file, or an invalid block yields
`LicenseStatus::Trial`, which applies `TRIAL_LIMITS` (2 machines, 2 agents,
50 messages).

`TRUSTED_KEYS` currently holds a single all-zero placeholder key and
`PLACEHOLDER_KEY_ACTIVE` is `true`. Release builds must replace the key and
clear the flag before the first sale; until then every install stays in the
free trial.

## Signing

The `signing` feature (off by default) adds
`sign_payload(payload_json, signing_key)`, which emits a complete block with
the base64 body wrapped at 76 characters. It exists for the offline signer and
for tests, not for the shipped application.

```sh
cargo test -p crouton-license --all-features
```
