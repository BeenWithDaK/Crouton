use axum::{
    Router,
    extract::State,
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::post,
};
use crouton_core::{Crumb, CrumbsBus, SendResult};
use crouton_grok::{AgentError, ApiKey, GrokAgent, GrokClient, GrokConfig, GrokError};
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
    time::Duration,
};

#[derive(Clone)]
struct MockState {
    responses: Arc<Mutex<VecDeque<(StatusCode, String)>>>,
    requests: Arc<Mutex<Vec<RecordedRequest>>>,
}

#[derive(Clone)]
struct RecordedRequest {
    authorization: Option<String>,
    body: Value,
}

struct MockServer {
    base_url: String,
    state: MockState,
    task: tokio::task::JoinHandle<()>,
}

impl MockServer {
    async fn start(responses: Vec<(StatusCode, String)>) -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let state = MockState {
            responses: Arc::new(Mutex::new(responses.into())),
            requests: Arc::new(Mutex::new(Vec::new())),
        };
        let app = Router::new()
            .route("/v1/chat/completions", post(handle))
            .with_state(state.clone());
        let task = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        Self {
            base_url: format!("http://{addr}/v1"),
            state,
            task,
        }
    }

    fn request_count(&self) -> usize {
        self.state.requests.lock().unwrap().len()
    }

    fn requests(&self) -> Vec<RecordedRequest> {
        self.state.requests.lock().unwrap().clone()
    }
}

impl Drop for MockServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn handle(State(state): State<MockState>, headers: HeaderMap, body: String) -> Response {
    let request = RecordedRequest {
        authorization: headers
            .get(header::AUTHORIZATION)
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned),
        body: serde_json::from_str(&body).unwrap_or(Value::Null),
    };
    state.requests.lock().unwrap().push(request);
    let (status, body) = state
        .responses
        .lock()
        .unwrap()
        .pop_front()
        .unwrap_or_else(|| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                r#"{"error":"unexpected request"}"#.to_owned(),
            )
        });
    (status, [(header::CONTENT_TYPE, "application/json")], body).into_response()
}

fn completion_body(content: &str) -> String {
    json!({
        "id": "chatcmpl-test",
        "object": "chat.completion",
        "choices": [{
            "index": 0,
            "message": { "role": "assistant", "content": content },
            "finish_reason": "stop"
        }]
    })
    .to_string()
}

fn client(server: &MockServer) -> GrokClient {
    GrokClient::new(
        GrokConfig::default()
            .with_base_url(&server.base_url)
            .with_retry_base_delay(Duration::from_millis(1))
            .with_timeout(Duration::from_secs(5)),
        ApiKey::new("test-key"),
    )
    .unwrap()
}

fn bus_with_limit(limit: usize) -> CrumbsBus {
    let mut bus = CrumbsBus::new(limit);
    bus.register_agent("grok", "machine-a").unwrap();
    bus.register_agent("red-fox", "machine-a").unwrap();
    bus.set_permission("red-fox", "grok", true);
    bus.set_permission("grok", "red-fox", true);
    bus
}

fn deliver(bus: &mut CrumbsBus, body: &str) -> Crumb {
    match bus.send("red-fox", "grok", "thread-1", body, false, 10) {
        SendResult::Delivered(crumb) => crumb,
        other => panic!("expected delivery, got {other:?}"),
    }
}

#[tokio::test]
async fn replies_through_the_bus_with_thread_context() {
    let server = MockServer::start(vec![(StatusCode::OK, completion_body("Grok here"))]).await;
    let agent = GrokAgent::new("grok", "You are Grok", client(&server));
    let mut bus = bus_with_limit(20);
    let incoming = deliver(&mut bus, "ping");

    let reply = agent.respond(&mut bus, &incoming, 11).await.unwrap();

    assert_eq!(reply.sender, "grok");
    assert_eq!(reply.recipient.as_deref(), Some("red-fox"));
    assert_eq!(reply.thread_id, "thread-1");
    assert_eq!(reply.body, "Grok here");
    assert_eq!(reply.exchange, 2);
    assert!(!reply.requires_approval);
    assert_eq!(bus.thread_messages("thread-1").len(), 2);

    assert_eq!(server.request_count(), 1);
    let requests = server.requests();
    assert_eq!(
        requests[0].authorization.as_deref(),
        Some("Bearer test-key")
    );
    assert_eq!(requests[0].body["model"], "grok-4");
    assert_eq!(requests[0].body["messages"][0]["role"], "system");
    assert_eq!(requests[0].body["messages"][0]["content"], "You are Grok");
    assert_eq!(requests[0].body["messages"][1]["role"], "user");
    assert_eq!(requests[0].body["messages"][1]["content"], "red-fox: ping");
}

#[tokio::test]
async fn retries_rate_limited_requests() {
    let server = MockServer::start(vec![
        (
            StatusCode::TOO_MANY_REQUESTS,
            r#"{"error":"slow down"}"#.to_owned(),
        ),
        (StatusCode::OK, completion_body("Grok here")),
    ])
    .await;
    let agent = GrokAgent::new("grok", "You are Grok", client(&server));
    let mut bus = bus_with_limit(20);
    let incoming = deliver(&mut bus, "ping");

    let reply = agent.respond(&mut bus, &incoming, 11).await.unwrap();

    assert_eq!(reply.body, "Grok here");
    assert_eq!(server.request_count(), 2);
}

#[tokio::test]
async fn retries_server_errors_until_attempts_run_out() {
    let server = MockServer::start(vec![
        (StatusCode::INTERNAL_SERVER_ERROR, "boom".to_owned()),
        (StatusCode::BAD_GATEWAY, "still down".to_owned()),
        (StatusCode::SERVICE_UNAVAILABLE, "gone".to_owned()),
    ])
    .await;
    let agent = GrokAgent::new("grok", "You are Grok", client(&server));
    let mut bus = bus_with_limit(20);
    let incoming = deliver(&mut bus, "ping");

    let error = agent.respond(&mut bus, &incoming, 11).await.unwrap_err();

    assert!(matches!(
        error,
        AgentError::Grok(GrokError::ServerError {
            status: 503,
            attempts: 3
        })
    ));
    assert_eq!(server.request_count(), 3);
    assert_eq!(bus.thread_messages("thread-1").len(), 1);
}

#[tokio::test]
async fn maps_unauthorized_without_retrying() {
    let server = MockServer::start(vec![(
        StatusCode::UNAUTHORIZED,
        r#"{"error":"bad key"}"#.to_owned(),
    )])
    .await;
    let agent = GrokAgent::new("grok", "You are Grok", client(&server));
    let mut bus = bus_with_limit(20);
    let incoming = deliver(&mut bus, "ping");

    let error = agent.respond(&mut bus, &incoming, 11).await.unwrap_err();

    assert!(matches!(error, AgentError::Grok(GrokError::Unauthorized)));
    assert_eq!(server.request_count(), 1);
    assert_eq!(bus.thread_messages("thread-1").len(), 1);
}

#[tokio::test]
async fn cap_reached_skips_the_api_call() {
    let server = MockServer::start(Vec::new()).await;
    let agent = GrokAgent::new("grok", "You are Grok", client(&server));
    let mut bus = bus_with_limit(1);
    let incoming = deliver(&mut bus, "ping");

    let error = agent.respond(&mut bus, &incoming, 11).await.unwrap_err();

    assert!(matches!(
        error,
        AgentError::ThreadCapReached { limit: 1, .. }
    ));
    assert_eq!(server.request_count(), 0);
    assert_eq!(bus.thread_messages("thread-1").len(), 1);
}

#[tokio::test]
async fn permission_denied_skips_the_api_call() {
    let server = MockServer::start(Vec::new()).await;
    let agent = GrokAgent::new("grok", "You are Grok", client(&server));
    let mut bus = CrumbsBus::new(20);
    bus.register_agent("grok", "machine-a").unwrap();
    bus.register_agent("red-fox", "machine-a").unwrap();
    bus.set_permission("red-fox", "grok", true);
    let incoming = deliver(&mut bus, "ping");

    let error = agent.respond(&mut bus, &incoming, 11).await.unwrap_err();

    assert!(matches!(error, AgentError::PermissionDenied { .. }));
    assert_eq!(server.request_count(), 0);
    assert_eq!(bus.thread_messages("thread-1").len(), 1);
}
