use crouton_core::{Permission, SendResult};
use crouton_hub::{Hub, HubError, MachineRegistration};
use crouton_store::Store;
use std::path::{Path, PathBuf};
use std::sync::Arc;

struct TempDb {
    directory: PathBuf,
}

impl TempDb {
    fn new() -> Self {
        let directory =
            std::env::temp_dir().join(format!("crouton-hub-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&directory).unwrap();
        Self { directory }
    }

    fn path(&self) -> PathBuf {
        self.directory.join("crouton.sqlite3")
    }
}

impl Drop for TempDb {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.directory);
    }
}

fn open_hub(path: &Path, exchange_limit: usize) -> (Arc<Store>, Hub) {
    let store = Arc::new(Store::open(path).unwrap());
    let hub = Hub::with_store("enroll", exchange_limit, store.clone());
    (store, hub)
}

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

#[test]
fn crumbs_and_approvals_survive_a_hub_restart() {
    let database = TempDb::new();
    let path = database.path();
    let approval_id = {
        let (store, hub) = open_hub(&path, 20);
        let laptop = register(&hub, "laptop", 10);
        let desktop = register(&hub, "desktop", 10);
        let laptop_token = laptop.machine_token.clone().unwrap();
        let desktop_token = desktop.machine_token.clone().unwrap();
        store.upsert_machine(&laptop.machine).unwrap();
        store.upsert_machine(&desktop.machine).unwrap();
        for machine in [&laptop.machine, &desktop.machine] {
            let digest = hub.machine_token_digest(&machine.id).unwrap();
            store.save_machine_token(&machine.id, &digest).unwrap();
        }

        let red = hub
            .start_agent(
                &laptop.machine.id,
                &laptop_token,
                "red-fox".to_owned(),
                None,
                10,
            )
            .unwrap();
        let blue = hub
            .start_agent(
                &laptop.machine.id,
                &laptop_token,
                "blue-heron".to_owned(),
                None,
                10,
            )
            .unwrap();
        let green = hub
            .start_agent(
                &desktop.machine.id,
                &desktop_token,
                "green-otter".to_owned(),
                None,
                10,
            )
            .unwrap();
        for agent in [&red, &blue, &green] {
            store.upsert_agent(agent).unwrap();
        }
        for (sender, recipient) in [("red-fox", "blue-heron"), ("red-fox", "green-otter")] {
            hub.set_permission(sender, recipient, true);
            store
                .upsert_permission(&Permission {
                    sender: sender.to_owned(),
                    recipient: recipient.to_owned(),
                    allowed: true,
                })
                .unwrap();
        }

        let delivered = hub
            .send_crumb_from_machine(
                &laptop.machine.id,
                &laptop_token,
                "red-fox",
                "blue-heron",
                "thread-local",
                "hello",
                false,
                11,
            )
            .unwrap();
        assert!(matches!(delivered, SendResult::Delivered(_)));
        assert!(hub.set_thread_muted("thread-local", true).unwrap());

        let pending = hub
            .send_crumb_from_machine(
                &laptop.machine.id,
                &laptop_token,
                "red-fox",
                "green-otter",
                "thread-remote",
                "deploy",
                true,
                12,
            )
            .unwrap();
        let SendResult::ApprovalRequired(approval) = pending else {
            panic!("cross-machine action should require approval");
        };
        approval.id
    };

    let (store, hub) = open_hub(&path, 20);
    hub.restore_from_store(100).unwrap();

    let feed = hub.feed();
    assert_eq!(feed.len(), 1);
    assert_eq!(feed[0].body, "hello");
    let thread = hub
        .thread("thread-local")
        .expect("thread should be restored");
    assert_eq!(thread.exchange_count, 1);
    assert!(thread.muted);
    assert_eq!(hub.thread_messages("thread-local").len(), 1);

    let approvals = hub.approvals();
    assert_eq!(approvals.len(), 1);
    assert_eq!(approvals[0].id, approval_id);
    assert_eq!(approvals[0].crumb.body, "deploy");
    assert!(
        hub.thread("thread-remote").is_none(),
        "a pending action must not create a delivered thread"
    );

    // Resolving the restored approval writes the Crumb through as delivered.
    for agent in hub.agents() {
        if agent.name == "red-fox" || agent.name == "green-otter" {
            hub.restart_agent(&agent.id).unwrap();
        }
    }
    let resolved = hub.resolve_approval(&approval_id, true).unwrap();
    assert!(matches!(resolved, Some(SendResult::Delivered(_))));
    assert!(hub.approvals().is_empty());
    assert_eq!(hub.feed().len(), 2);
    assert_eq!(hub.thread("thread-remote").unwrap().exchange_count, 1);
    assert!(store.list_pending_approvals().unwrap().is_empty());
    assert_eq!(store.list_crumbs().unwrap().len(), 2);
}
