use crouton_acp::{AcpAgent, AcpClient, AcpConfig, PermissionDecision, PermissionRequest};
use crouton_core::{CrumbsBus, SendResult};
use std::{path::PathBuf, sync::Arc};

fn mock_config() -> AcpConfig {
    let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/mock_acp.py");
    AcpConfig::new(
        "python3",
        vec![fixture.to_string_lossy().into_owned()],
        std::env::temp_dir(),
    )
}

#[tokio::test]
async fn initialize_prompt_streams_reply_and_denies_permission_by_default() {
    let mut client = AcpClient::connect(&mock_config()).await.unwrap();
    assert_eq!(
        client
            .agent_info
            .as_ref()
            .and_then(|info| info.get("name"))
            .and_then(|name| name.as_str()),
        Some("mock-acp")
    );
    let session_id = client.new_session().await.unwrap();
    let outcome = client.prompt(&session_id, "hi").await.unwrap();
    client.shutdown().await;
    assert_eq!(outcome.stop_reason, "end_turn");
    assert_eq!(outcome.permission_requests, 1);
    assert_eq!(outcome.text, "Hello from mock. permission:no-once");
}

#[tokio::test]
async fn permission_handler_can_allow_once() {
    let handler = Arc::new(|request: &PermissionRequest| {
        assert_eq!(request.title(), Some("Run tests"));
        PermissionDecision::AllowOnce
    });
    let mut client = AcpClient::connect_with_permissions(&mock_config(), handler)
        .await
        .unwrap();
    let session_id = client.new_session().await.unwrap();
    let outcome = client.prompt(&session_id, "hi").await.unwrap();
    client.shutdown().await;
    assert_eq!(outcome.text, "Hello from mock. permission:yes-once");
}

#[tokio::test]
async fn acp_agent_answers_a_crumb_through_the_bus() {
    let mut bus = CrumbsBus::new(20);
    for name in ["red-fox", "mock"] {
        bus.register_agent(name, "machine-1").unwrap();
    }
    bus.set_permission("red-fox", "mock", true);
    bus.set_permission("mock", "red-fox", true);
    let incoming = match bus.send("red-fox", "mock", "thread-1", "run the tests?", false, 1) {
        SendResult::Delivered(crumb) => crumb,
        other => panic!("expected delivery, got {other:?}"),
    };
    let agent = AcpAgent::new("mock", "be concise", mock_config());
    let reply = agent.respond(&mut bus, &incoming, 2).await.unwrap();
    assert_eq!(reply.sender, "mock");
    assert_eq!(reply.recipient.as_deref(), Some("red-fox"));
    assert_eq!(reply.body, "Hello from mock. permission:no-once");
}
