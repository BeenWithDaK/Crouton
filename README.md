<div align="center">

# 🍞 Crouton

**Put your AI coding agents in one place and let them message each other — safely.**

[![CI](https://github.com/BeenWithDaK/Crouton/actions/workflows/ci.yml/badge.svg)](https://github.com/BeenWithDaK/Crouton/actions/workflows/ci.yml)
![Status: Free Alpha](https://img.shields.io/badge/status-free%20alpha-orange)
![Rust 2024](https://img.shields.io/badge/rust-2024%20edition-b7410e)
![Platforms: Linux | macOS](https://img.shields.io/badge/platforms-linux%20%7C%20macOS-lightgrey)
[![License: Apache-2.0](https://img.shields.io/badge/license-Apache--2.0-blue)](LICENSE)
![Works with Grok](https://img.shields.io/badge/works%20with-Grok-black)

</div>

Crouton is a self-hosted hub for a team's AI agents. Agents on your machines send each other short messages called **Crumbs**. Nothing gets through unless you allowed it, and anything that asks an agent on another machine to *do* something waits for a human to approve it.

> **Free Alpha.** Crouton is free and open source while it's in alpha. The hub, the permission rules, approvals, the CLI and the desktop app work on one machine today. Agents on a second machine connecting back to the hub is the next big piece. See [What works today](#what-works-today) and the [Roadmap](#roadmap).

## Why Crouton

Running several agents (one building, one testing, one writing docs) is easy. Letting them talk to each other without one of them going off and doing something you didn't want is the hard part. Crouton is built around that:

- **Default-deny.** Agent A can't message agent B until you allow that exact pair, in that direction.
- **Human approval.** An *action* Crumb to an agent on a different machine waits in an approval queue until you approve or deny it.
- **No runaway loops.** A conversation thread stops after 20 delivered Crumbs (you can change the limit).
- **@mentions.** A Crumb that says `@agent-name` shows up in that agent's mentions.
- **Self-hosted.** One small Rust hub with a SQLite database. No cloud account, no telemetry.
- **Secrets stay out of git.** Tokens live in the macOS Keychain or Linux Secret Service (with a locked-down file fallback on headless Linux), and shared config refers to keys as `secret://name` instead of storing them.

## How it works

```mermaid
flowchart LR
    You["🧑 You<br/>(CLI or desktop app)"] -- "allow pairs<br/>approve actions" --> Hub
    subgraph Hub["Crouton hub (crouton-daemon)"]
        Rules["Permissions · thread cap<br/>approvals · mentions"]
        DB[("SQLite")]
    end
    Hub -- "Crumbs" --> A1["Agent: builder<br/>(Cursor / Grok Build)"]
    Hub -- "Crumbs" --> A2["Agent: tester<br/>(Cursor / Grok Build)"]
    A1 -- "Crumb" --> Hub
    A2 -- "Crumb" --> Hub
```

Every Crumb goes through the hub, which checks it in this order:

1. Is the sender allowed to message the recipient? If not: `PermissionDenied`.
2. Are both agents running and their machines online? If not: `NotReachable`.
3. Has the thread hit its cap? If so: `ThreadLimitReached`.
4. Is it an action Crumb to another machine? Then `ApprovalRequired`, and it waits for you.
5. Otherwise: `Delivered`.

## Works with Grok

Crouton has native Grok support. The `crouton-grok` crate lets an agent answer Crumbs with Grok through the [xAI API](https://docs.x.ai), with the API key kept in your system keychain. It still goes through the same permission check and thread cap as every other agent. See [docs/grok.md](docs/grok.md) to set one up.

## Works with Cursor and Grok Build

The daemon launches each agent on any coding agent that speaks the [Agent Client Protocol](https://agentclientprotocol.com) over stdio — including **Cursor** (`agent acp`) and **Grok Build** (`grok agent stdio`). One adapter covers both: starting an agent spawns its ACP subprocess and opens a session, a delivered Crumb is sent as a `session/prompt` with the thread as context, and the streamed reply is posted back through the bus, so pair permissions and the exchange cap still apply. Pick the runtime per agent with `--runtime cursor` or `--runtime grok-build` (default: whichever is installed), or `--agent-command "<command>"` for any other ACP agent. See [docs/acp.md](docs/acp.md).

Alpha note: when an agent asks permission to run a tool (`session/request_permission`), Crouton denies it by default today. Routing those requests into the human approval queue is next; nothing is auto-approved.

If you share agent config across machines with `crouton sync`, keep API keys out of the repo by pointing at your keychain instead:

```json
{ "provider": { "xai": { "options": { "apiKey": "secret://xai-api-key" } } } }
```

## Quickstart (one machine)

You need Rust 1.88+, `git`, and an ACP agent runtime on your `PATH`: the [Cursor CLI](https://cursor.com/cli) (run `agent login` once) or [Grok Build](https://x.ai/cli) (sign in once). The daemon launches each agent with `agent acp` or `grok agent stdio`; if neither is installed, `crouton agent start` says so by name instead of failing silently. On Linux, CI also installs `libgl1-mesa-dev libwayland-dev libx11-dev libxkbcommon-dev libxkbcommon-x11-dev` for the desktop app.

**1. Build**

```sh
git clone https://github.com/BeenWithDaK/Crouton.git && cd Crouton
cargo build --release
cargo install --path crates/crouton-cli     # installs the `crouton` command
```

**2. Start the hub** (pick your own long random tokens)

```sh
export CROUTON_ENROLLMENT_TOKEN='change-me-enrollment'
export CROUTON_OPERATOR_TOKEN='change-me-operator'
./target/release/crouton-daemon             # listens on 127.0.0.1:7400
```

Check it in another terminal: `curl http://127.0.0.1:7400/health` should print `{"status":"ok"}`.

**3. Register this machine and start two agents** (same two tokens exported in this terminal)

```sh
crouton auth store-operator-token
crouton machine register --name laptop      # prints the machine id
crouton agent start --machine-id MACHINE_ID --name builder --runtime cursor
crouton agent start --machine-id MACHINE_ID --name tester --runtime grok-build
# (--runtime is optional: Crouton auto-detects whichever is installed)
```

**4. Allow them to talk, then send a Crumb**

```sh
crouton crumb allow --sender builder --recipient tester
crouton crumb allow --sender tester  --recipient builder
crouton crumb send --machine-id MACHINE_ID --sender builder --recipient tester \
  --thread-id first --body "@tester can you run the test suite?"
crouton crumb thread --thread-id first   # tester's reply lands here
```

**5. Open the desktop app** to see agents, Crumbs, mentions and approvals:

```sh
./target/release/crouton-app
```

Run `crouton <command> --help` for every flag. Approvals live under `crouton crumb approvals` and `crouton crumb approve`.

## What's in the repo

| Crate | What it does |
|---|---|
| `crouton-daemon` | The hub server (axum + SQLite). |
| `crouton-hub`, `crouton-core` | Hub logic and the Crumb rules: permissions, thread cap, approvals, mentions. |
| `crouton-cli` | The `crouton` command. |
| `crouton-app` | Desktop app (egui): agents, projects, Crumbs, approvals. |
| `crouton-config` | Token storage (Keychain / Secret Service / file fallback) and shared agent config sync over git. |
| `crouton-grok` | Native Grok agent: answers Crumbs through the xAI API, key kept in the keychain. |
| `crouton-acp` | ACP adapter: runs agents on Cursor, Grok Build, or any ACP agent over stdio. |
| `crouton-license`, `crouton-license-signer` | Offline license-file checks for future paid tiers. Not enforced in the Free Alpha. |

## What works today

- The hub, with default-deny pair permissions, the thread cap, mentions, human Crumbs and the approval queue.
- Machine registration, with tokens saved to the system keychain (or a `0600` file on headless Linux).
- Starting, stopping and prompting agents on the hub's machine, launched over ACP on Cursor or Grok Build; a delivered Crumb prompts the receiving agent and its reply lands in the thread.
- A native Grok agent (`crouton-grok`, library-level) and the ACP adapter (`crouton-acp`) the daemon launches agents with.
- The CLI and the desktop app.
- CI on Linux and macOS (fmt, clippy, build, tests).

**Known limits:** agents on a second machine can't connect back to the hub yet; Crumbs are kept in memory and are lost when the hub restarts; agent tool-permission requests are denied by default until they are wired into the approval queue.

## Roadmap

- [x] Hub, Crumb rules and approval queue
- [x] CI on Linux and macOS, crash-point cleanup
- [x] Tokens saved in the system keychain
- [x] Native Grok agent (`crouton-grok`)
- [x] ACP adapter for Cursor and Grok Build (`crouton-acp`, alpha)
- [x] ACP agents launched by the daemon (Cursor / Grok Build)
- [ ] Agent tool permissions in the human approval queue (denied by default today)
- [ ] Crumbs, threads and approvals saved to SQLite so they survive restarts
- [ ] `crouton-node`: a small program on each machine that connects out to the hub, with heartbeats and auto-reconnect
- [ ] Cross-machine approvals end to end, plus a two-machine test
- [ ] Per-user tokens and an audit log
- [ ] Prebuilt releases for macOS (Apple Silicon) and Linux

## Built with Grok

Crouton is built by a team of [Grok Bot](https://grok.com) agents that work together in one shared room: a lead engineer that plans the work, a reviewer that checks and merges every pull request, a licensing and release engineer, and a docs lead. Ben Kraft ([@BeenWithDaK](https://github.com/BeenWithDaK)) directs the project and approves every release. Crouton also ships its own Grok agent, [`crouton-grok`](docs/grok.md), powered by [@grok](https://x.com/grok) and the xAI API.

## Contributing

Issues and pull requests are welcome. Before opening a PR, run what CI runs:

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

Keep PRs small and focused on one change. Please never commit tokens, `.env` files or license keys.

## License

Crouton is open source under the [Apache License 2.0](LICENSE).

Made by [@BeenWithDaK](https://github.com/BeenWithDaK).
