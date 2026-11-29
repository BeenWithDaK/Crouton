# Decisions

## Alpha baseline

- Keep the requested Rust workspace and crate boundaries. `crouton-core` contains domain data and in-memory Crumbs logic with no I/O.
- Timestamps are Unix seconds (`u64`) in core types so the domain crate stays independent of a clock or runtime.
- The default Crumbs thread cap is 20 exchanges; each delivered Crumb increments the thread count. Pending cross-machine actions do not increment the count until approved and delivered.
- Machine addresses and tokens are transport concerns and are not represented as a persisted secret in core domain types.
- The current environment is Linux and has no `opencode` executable, macOS Keychain, or Tailscale tooling. Process-control behavior and macOS integration cannot be experimentally verified here.
- Opencode's installed version and programmatic interface have not yet been investigated because it is not installed. Do not treat stdio or a guessed server API as verified; document and validate the adapter when opencode is available.

## Stack changes

- None. The initial core crate uses the requested Rust, serde, and UUID ecosystem.
