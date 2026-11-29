use crouton_core::SendResult;
use crouton_hub::{Hub, HubError, MachineRegistration};

fn register(hub: &Hub, name: &str, now: u64) -> MachineRegistration {
    hub.register_machine(name, Some(format!("http://{name}:7400")), "enroll", now)
        .unwrap()
}

#[test]
fn machine_enrollment_issues_and_rotates_machine_token() {
    let hub = Hub::new("enroll");
    let first = register(&hub, "laptop", 100);
    assert!(
        hub.heartbeat(&first.machine.id, "wrong-token", 101)
            .is_err()
    );
    assert_eq!(
        hub.heartbeat(
            &first.machine.id,
            first.machine_token.as_deref().unwrap(),
            101
        )
        .unwrap()
        .last_seen_at,
        101
    );
    let rejoined = register(&hub, "laptop", 102);
    assert_eq!(rejoined.machine.id, first.machine.id);
    assert_ne!(rejoined.machine_token, first.machine_token);
    assert!(
        hub.heartbeat(
            &first.machine.id,
            first.machine_token.as_deref().unwrap(),
            103
        )
        .is_err()
    );
}

#[test]
fn restored_machine_tokens_authenticate_from_persisted_digests() {
    let original = Hub::new("enrollment");
    let registration = original
        .register_machine("mac", None, "enrollment", 1)
        .unwrap();
    let token = registration.machine_token.unwrap();
    let digest = original
        .machine_token_digest(&registration.machine.id)
        .unwrap();
    assert!(!digest.contains(&token));

    let restored = Hub::new("enrollment");
    restored.restore(
        vec![registration.machine.clone()],
        vec![],
        vec![],
        vec![],
        vec![(registration.machine.id.clone(), digest)],
        2,
    );
    assert!(
        restored
            .heartbeat(&registration.machine.id, &token, 3)
            .is_ok()
    );
}

#[test]
fn agent_names_are_fleet_unique_even_across_machines() {
    let hub = Hub::new("enroll");
    let first = register(&hub, "laptop", 10);
    let second = register(&hub, "desktop", 10);
    hub.start_agent(
        &first.machine.id,
        first.machine_token.as_deref().unwrap(),
        "brave-otter".into(),
        None,
        11,
    )
    .unwrap();
    assert_eq!(
        hub.start_agent(
            &second.machine.id,
            second.machine_token.as_deref().unwrap(),
            "brave-otter".into(),
            None,
            11,
        ),
        Err(HubError::DuplicateAgentName)
    );
}

#[test]
fn generated_agent_names_use_adjective_noun_form() {
    let hub = Hub::new("enroll");
    let name = hub.generate_agent_name().unwrap();
    assert_eq!(name.split('-').count(), 2);
}

#[test]
fn stale_machine_agents_are_unreachable_to_live_senders() {
    let hub = Hub::new("enroll");
    let sender_machine = register(&hub, "laptop", 100);
    let recipient_machine = register(&hub, "desktop", 101);
    hub.start_agent(
        &sender_machine.machine.id,
        sender_machine.machine_token.as_deref().unwrap(),
        "red-fox".into(),
        None,
        100,
    )
    .unwrap();
    hub.start_agent(
        &recipient_machine.machine.id,
        recipient_machine.machine_token.as_deref().unwrap(),
        "blue-heron".into(),
        None,
        101,
    )
    .unwrap();
    hub.set_permission("red-fox", "blue-heron", true);
    hub.heartbeat(
        &sender_machine.machine.id,
        sender_machine.machine_token.as_deref().unwrap(),
        140,
    )
    .unwrap();
    assert_eq!(
        hub.send_crumb_from_machine(
            &sender_machine.machine.id,
            sender_machine.machine_token.as_deref().unwrap(),
            "red-fox",
            "blue-heron",
            "thread",
            "hello",
            false,
            140,
        ),
        Ok(SendResult::NotReachable)
    );
}
