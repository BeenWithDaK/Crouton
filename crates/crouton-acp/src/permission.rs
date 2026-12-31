use serde_json::Value;

/// One choice an ACP agent offers in a `session/request_permission` request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PermissionOption {
    pub option_id: String,
    pub name: String,
    /// ACP option kind: `allow_once`, `allow_always`, `reject_once`, or
    /// `reject_always`.
    pub kind: String,
}

/// A permission request from the agent, e.g. before running a tool.
#[derive(Clone, Debug)]
pub struct PermissionRequest {
    pub session_id: String,
    /// The raw `toolCall` object from the agent, kept untyped so new ACP
    /// fields do not break the adapter.
    pub tool_call: Value,
    pub options: Vec<PermissionOption>,
}

impl PermissionRequest {
    /// Human-readable title of the tool call, if the agent sent one.
    pub fn title(&self) -> Option<&str> {
        self.tool_call.get("title").and_then(Value::as_str)
    }
}

/// What to answer a [`PermissionRequest`] with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PermissionDecision {
    AllowOnce,
    AllowAlways,
    RejectOnce,
    RejectAlways,
    /// Tell the agent the prompt was cancelled instead of picking an option.
    Cancelled,
}

impl PermissionDecision {
    pub(crate) fn option_kind(self) -> Option<&'static str> {
        match self {
            Self::AllowOnce => Some("allow_once"),
            Self::AllowAlways => Some("allow_always"),
            Self::RejectOnce => Some("reject_once"),
            Self::RejectAlways => Some("reject_always"),
            Self::Cancelled => None,
        }
    }
}

/// Decides [`PermissionRequest`]s from an ACP agent.
///
/// This is the hook where Crouton's human approval queue will plug in.
/// Until that wiring exists, use [`DenyAllPermissions`] (the default) or
/// supply your own handler; nothing is auto-approved.
pub trait PermissionHandler: Send + Sync {
    fn decide(&self, request: &PermissionRequest) -> PermissionDecision;
}

/// Default handler: reject every tool call, once, without remembering it.
#[derive(Clone, Copy, Debug, Default)]
pub struct DenyAllPermissions;

impl PermissionHandler for DenyAllPermissions {
    fn decide(&self, _request: &PermissionRequest) -> PermissionDecision {
        PermissionDecision::RejectOnce
    }
}

impl<F> PermissionHandler for F
where
    F: Fn(&PermissionRequest) -> PermissionDecision + Send + Sync,
{
    fn decide(&self, request: &PermissionRequest) -> PermissionDecision {
        self(request)
    }
}
