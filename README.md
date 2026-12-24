# Crouton

Crouton is an internal Rust app for coordinating coding agents and live Crumbs
across computers.

## Alpha status

This repository now has a Cargo workspace with:

- `crouton-core`: domain types, an in-memory Crumbs bus, default-deny
  name-pair permissions, mentions, action approvals, thread exchange caps,
  and stopped-agent grouping.
- `crouton-store`: versioned SQLite migrations and the typed persistence API
  for machines, agents, projects, permissions, Crumbs, threads, mentions,
  approvals, and mutes.
- `crouton-hub` and `crouton-daemon`: machine enrollment/heartbeats, Axum
  JSON/SSE endpoints, and an OpenCode server-mode process adapter. The hub
  writes Crumbs, threads, mentions, approvals, and mutes through to the store
  and reloads them on startup.
- `crouton-cli`: machine, agent, project, Crumb, and git config-sync commands.
- `crouton-app`: an egui sidebar, projects, agent grouping/pinning, Crumbs
  inbox/chats, approvals, and human messages.
- `crouton-config`: Keychain-backed machine tokens and named secrets, overlay
  merging, git sync helpers, and a pre-push secret check.

This is an alpha foundation, not a verified two-machine release. In particular,
the daemon currently owns an in-process hub and agent process manager; remote
machine-to-hub relay and automatic reconnect/backoff are not yet implemented.
The app polls the OpenCode message list instead of proxying its output event
stream. See [PLAN.md](PLAN.md) and [DECISIONS.md](DECISIONS.md) for exact status.

## Build and test

Requires stable Rust and Cargo. The native app uses eframe/egui; daemon
configuration uses `rusqlite`; `git` and `opencode` are external executables.

Install the CLI from a checkout with `cargo install --path crates/crouton-cli`.

```sh
cargo fmt --all -- --check
cargo test --workspace
cargo build --release
```

The current environment used for development was Linux. A macOS release build,
macOS Keychain behavior, and an installed OpenCode version have not been
verified here.

## Run locally

Set a private enrollment token and choose a tailnet address (the default bind
address is loopback):

```sh
export CROUTON_ENROLLMENT_TOKEN='a-long-random-enrollment-token'
export CROUTON_OPERATOR_TOKEN='a-different-long-random-token'
export CROUTON_LISTEN_ADDR='127.0.0.1:7400'
cargo run -p crouton-daemon
```

The operator token is required for human actions such as changing permissions,
approving actions, posting human Crumbs, and viewing the inbox. On each client
machine, store the same token in its platform credential store:

```sh
CROUTON_OPERATOR_TOKEN='the-same-long-random-token' crouton auth store-operator-token
```

The CLI and desktop app read it from that credential store (or from
`CROUTON_OPERATOR_TOKEN` if set). Machine-token digests, Crumbs, threads,
mentions, approvals, and mutes are stored in SQLite so they survive a daemon
restart; raw machine tokens stay in the platform credential store. A database
written by an earlier build is migrated in place on startup. Keep the enrollment and operator tokens out
of source control. Machines enrolled before token-digest persistence was added
must register again once to rotate and persist their token.

The daemon reads `CROUTON_DB` or uses
`~/.local/share/crouton/crouton.sqlite3`. Set `CROUTON_THREAD_EXCHANGE_LIMIT`
to change the default 20-message thread cap. Set `CROUTON_SERVER` for the
desktop app and `--server` for the CLI if the server is not at localhost.

Enroll a machine and use its identifier in agent commands:

```sh
crouton --server http://127.0.0.1:7400 machine register \
  --name laptop --address http://127.0.0.1:7400
crouton --server http://127.0.0.1:7400 machine list
crouton --server http://127.0.0.1:7400 agent start \
  --machine-id MACHINE_ID --name brave-otter
```

Machine tokens are saved through the platform credential store. On Linux
development/testing, `CROUTON_MACHINE_TOKEN` can be used when a Secret Service
is unavailable. Agent start requires `opencode` on `PATH`.

The current CLI also provides `agent list|stop|restart|prompt|output`, `project
list|create`, and `crumb allow|revoke|send|human|feed|mentions|approvals|approve
|thread|mute`. Agent-to-agent messages are denied until the exact name pair is
allowed. Mark action messages with `--is-action`; cross-machine delivery then
waits in the approval queue.

## Config sync

Point `CROUTON_CONFIG_REPO` at a git clone containing shared `opencode.json`.
Crouton creates `hosts/<hostname>.json` as the per-machine overlay. Object
properties are recursively overlaid; values such as `"api_key":
"secret://provider-api-key"` are resolved from the platform credential store
under service `com.crouton.opencode-secret`.

```sh
crouton sync status
crouton sync pull   # displays a diff and asks before fast-forwarding
crouton sync push   # refuses suspected plaintext secrets; commits only shared/host config files
```

## OpenCode integration

The adapter uses the documented headless server interface: it starts
`opencode serve`, creates a session, submits prompts through `prompt_async`, and
reads session messages. `OPENCODE_SERVER_PASSWORD` is passed as HTTP Basic
authentication when set. The machine used for development did not have
`opencode` installed, so these commands and response shapes still need testing
against the installed version.
