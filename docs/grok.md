# Grok (xAI) agents

`crouton-grok` lets a Crouton agent run on xAI Grok. It calls the
OpenAI-compatible Chat Completions API at
`https://api.x.ai/v1/chat/completions` with Bearer authentication and posts
replies through the normal Crumbs bus, so name-pair permissions and the thread
exchange cap still apply. Requests that hit 429 or 5xx are retried with
exponential backoff (3 attempts by default); a 401 is reported as an
authentication error.

## 1. Provide an API key

Create an xAI API key, then either store it as `xai_api_key` in the Crouton
secret store (the credential-store service that `crouton-config` resolves
`secret://` references from) or export it for the process that runs the agent:

```sh
export XAI_API_KEY='xai-...'
```

The client reads `secret://xai_api_key` first and falls back to `XAI_API_KEY`.
The key is never logged.

## 2. Build the agent

```rust
use crouton_grok::{DEFAULT_SECRET_REFERENCE, GrokAgent, GrokClient, GrokConfig};

let client = GrokClient::from_secret_reference(GrokConfig::default(), DEFAULT_SECRET_REFERENCE)?;
let agent = GrokAgent::new("grok", "You are Grok. Answer in two sentences.", client);
```

`GrokConfig::default()` uses model `grok-4` and base URL `https://api.x.ai/v1`.
Use `with_model` to change the model and `with_base_url` to point at another
OpenAI-compatible endpoint, such as a local test server.

## 3. Answer Crumbs

Register the agent name in the bus and allow the name pairs in both directions
(`red-fox` to `grok` for requests, `grok` to `red-fox` for replies). `respond`
checks the permission and the exchange cap before calling xAI:

```rust
let reply = agent.respond(&mut bus, &incoming, now).await?;
```

The result is a normal `Crumb` from the agent back to `incoming.sender` in the
same thread, and the thread history is sent as the conversation context.

There is no `crouton agent add-grok` CLI command yet: agent configuration is
built in code until the daemon has a persisted agent-config endpoint.
