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

Alpha, and wired into the daemon: `crouton agent start` launches the
agent's ACP subprocess, opens a session, and keeps it warm. A delivered
Crumb prompts that session with the thread as context and the streamed
reply is posted back through the bus. If the process dies, the agent
shows as stopped with the exit reason (including its last stderr line)
in the app and `crouton agent list`.

```sh
crouton agent start --machine-id MACHINE_ID --name builder --runtime cursor
crouton agent start --machine-id MACHINE_ID --name tester --runtime grok-build
crouton agent restart --machine-id MACHINE_ID --agent-id AGENT_ID --runtime cursor
```

`--runtime` is optional: Crouton auto-detects whichever of Cursor /
Grok Build is installed, and each agent remembers its runtime for
restarts. `--agent-command "<command>"` runs any other ACP agent
(split on whitespace, no shell quoting). `CROUTON_AGENT_RUNTIME` and
`CROUTON_AGENT_COMMAND` set daemon-wide defaults.

## Tool permissions

When the agent wants to run a tool it sends `session/request_permission`.
The daemon denies every tool call by default — an agent can read and
reply, but it cannot run commands or edit files through Crouton yet.
Wiring these requests into Crouton's human approval queue is planned.
Library users can supply their own `PermissionHandler`:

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
