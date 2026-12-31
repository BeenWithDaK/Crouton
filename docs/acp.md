# Cursor and Grok Build agents (ACP)

`crouton-acp` lets a Crouton agent run on any coding agent that speaks the
[Agent Client Protocol](https://agentclientprotocol.com) over stdio. One
adapter covers both:

- **Cursor**: `agent acp` (log in first with `agent login`)
- **Grok Build**: `grok agent stdio`

Crouton spawns the agent as a subprocess and speaks JSON-RPC 2.0 to it:
`initialize`, `session/new`, then `session/prompt` with the Crumb thread as
the prompt. Streamed `session/update` text becomes the reply Crumb, posted
through the normal Crumbs bus, so name-pair permissions and the thread
exchange cap still apply.

## Status

Alpha, library-level. There is no `crouton agent add-acp` CLI command yet,
and the daemon does not launch ACP agents yet; agent configuration is built
in code, the same as `crouton-grok` today. Each reply starts a fresh agent
process and session.

## Tool permissions

When the agent wants to run a tool it sends `session/request_permission`.
Crouton routes that to a `PermissionHandler`. The default handler denies
every tool call. Wiring these requests into Crouton's human approval queue
is planned; until then, supply your own handler if you want to allow
anything:

```rust
use crouton_acp::{AcpAgent, AcpConfig, PermissionDecision, PermissionRequest};
use std::path::PathBuf;
use std::sync::Arc;

let agent = AcpAgent::new(
    "builder",
    "You are the builder agent. Answer in two sentences.",
    AcpConfig::grok_build(PathBuf::from("/path/to/project")),
)
.with_permission_handler(Arc::new(|request: &PermissionRequest| {
    eprintln!("agent wants to: {:?}", request.title());
    PermissionDecision::RejectOnce
}));
```

Swap `AcpConfig::grok_build(...)` for `AcpConfig::cursor(...)` to run the
same agent on Cursor. Any other ACP agent works with
`AcpConfig::new(program, args, cwd)`.

## Answer Crumbs

Register the agent name in the bus and allow the name pairs in both
directions, then:

```rust
let reply = agent.respond(&mut bus, &incoming, now).await?;
```

The result is a normal `Crumb` from the agent back to `incoming.sender` in
the same thread.
