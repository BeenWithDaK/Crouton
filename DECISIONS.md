# Decisions

## Alpha baseline

- Keep the requested Rust workspace and crate boundaries. `crouton-core` contains domain data and in-memory Crumbs logic with no I/O.
- Timestamps are Unix seconds (`u64`) in core types so the domain crate stays independent of a clock or runtime.
- The default Crumbs thread cap is 20 exchanges; each delivered Crumb increments the thread count. Pending cross-machine actions do not increment the count until approved and delivered.
- Machine addresses and tokens are transport concerns and are not represented as a persisted secret in core domain types. The hub stores only SHA-256 digests of machine tokens in SQLite; raw tokens stay in the platform credential store.
- Human/operator API routes use a separate bearer token configured through `CROUTON_OPERATOR_TOKEN`; clients may store it in the platform credential store.
- The current environment is Linux and has no `opencode` executable, macOS Keychain, or Tailscale tooling. Process-control behavior and macOS integration cannot be experimentally verified here.
- OpenCode's official server documentation describes `opencode serve`, health/session REST endpoints, `prompt_async`, and server events. The adapter uses that interface instead of stdio, but the installed version is unknown and the adapter remains unverified until tested against a real installation.
- The daemon uses one in-process hub plus a local OpenCode process manager for this alpha slice. It does not yet relay agent start/prompt/output commands to a daemon on another machine or implement reconnect backoff.
- OpenCode output is read from the session message endpoint by polling; the daemon exposes an SSE update signal for Crouton state changes but does not proxy OpenCode's own event stream.
- `crouton-store` owns all SQLite persistence. A `schema_version` table records numbered migrations that are applied in order inside a transaction; migration 1 creates the daemon's original record tables and the Crumbs tables, and uses `IF NOT EXISTS` so databases written before `schema_version` existed are adopted without dropping rows. Later migrations (for example `license_usage`) append to the same list.
- SQLite stores machine, agent, project, and permission JSON records, machine-token digests, and typed Crumbs, threads, mentions, approvals, and mutes. The hub writes those entities through to the store and reloads them on startup, so the thread exchange count survives a restart; startup still marks previously running agents stopped.

## Stack changes

- None. The initial core crate uses the requested Rust, serde, and UUID ecosystem.
