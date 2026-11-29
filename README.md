# Crouton

Crouton is an internal Rust app for coordinating coding agents across machines.

## Development status

The current alpha foundation is a Cargo workspace with a no-I/O `crouton-core`
crate. It defines machine, agent, project, thread, permission, and Crumb types;
an in-memory live bus; default-deny name-pair permissions; @mention notices;
cross-machine action approvals; a configurable per-thread exchange cap; and
12-hour stopped-agent grouping with pinning.

The daemon, hub transport, CLI, native UI, config sync, Keychain integration,
and two-machine flow are not implemented yet. See [PLAN.md](PLAN.md) for
milestone status and [DECISIONS.md](DECISIONS.md) for assumptions and blockers.

## Build and test

```sh
cargo test -p crouton-core
cargo test --workspace
cargo build --release
```

The current build has only been exercised on Linux. `opencode` is not installed
in the development environment, so no opencode server/SDK/CLI interface has
been verified.
