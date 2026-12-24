use crouton_core::{
    Agent, AgentStatus, ApprovalRequest, Crumb, Machine, MentionNotification, Permission, Project,
    Thread,
};
use crouton_store::{CrumbState, MIGRATIONS, SCHEMA_VERSION, Store, StoreError};
use rusqlite::{Connection, params};
use std::collections::BTreeSet;
use std::path::PathBuf;

struct TempDb {
    directory: PathBuf,
}

impl TempDb {
    fn new() -> Self {
        let directory =
            std::env::temp_dir().join(format!("crouton-store-test-{}", uuid::Uuid::new_v4()));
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

fn table_names(path: &std::path::Path) -> Vec<String> {
    let connection = Connection::open(path).unwrap();
    let mut statement = connection
        .prepare("SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY name")
        .unwrap();
    statement
        .query_map([], |row| row.get::<_, String>(0))
        .unwrap()
        .map(|row| row.unwrap())
        .collect()
}

fn sample_thread(id: &str) -> Thread {
    Thread {
        id: id.to_owned(),
        project_id: Some("project-1".to_owned()),
        exchange_count: 2,
        participants: BTreeSet::from(["human".to_owned(), "red-fox".to_owned()]),
        muted: false,
    }
}

fn sample_crumb(id: &str, thread_id: &str, exchange: usize) -> Crumb {
    Crumb {
        id: id.to_owned(),
        thread_id: thread_id.to_owned(),
        sender: "human".to_owned(),
        recipient: Some("red-fox".to_owned()),
        body: format!("message {exchange}"),
        machine_id: Some("machine-1".to_owned()),
        exchange,
        created_at: 1_700_000_000 + exchange as u64,
        requires_approval: false,
    }
}

#[test]
fn migrations_apply_on_a_fresh_database_and_are_idempotent() {
    let database = TempDb::new();
    let store = Store::open(database.path()).unwrap();
    assert_eq!(store.schema_version().unwrap(), SCHEMA_VERSION);
    let expected = [
        "agents",
        "approvals",
        "crumbs",
        "machine_tokens",
        "machines",
        "mentions",
        "mutes",
        "permissions",
        "projects",
        "schema_version",
        "threads",
    ];
    assert_eq!(table_names(&database.path()), expected);

    store
        .upsert_machine(&Machine {
            id: "machine-1".to_owned(),
            name: "laptop".to_owned(),
            address: None,
            online: true,
            last_seen_at: 1,
        })
        .unwrap();
    drop(store);

    let reopened = Store::open(database.path()).unwrap();
    assert_eq!(reopened.schema_version().unwrap(), SCHEMA_VERSION);
    assert_eq!(reopened.list_machines().unwrap().len(), 1);
    assert_eq!(table_names(&database.path()), expected);
}

#[test]
fn migrations_are_numbered_in_application_order() {
    let numbers: Vec<u32> = MIGRATIONS.iter().map(|(number, _)| *number).collect();
    let expected: Vec<u32> = (1..=SCHEMA_VERSION).collect();
    assert_eq!(numbers, expected);
}

#[test]
fn legacy_daemon_database_upgrades_without_losing_rows() {
    let database = TempDb::new();
    let path = database.path();
    let legacy_machine = Machine {
        id: "machine-legacy".to_owned(),
        name: "old-laptop".to_owned(),
        address: Some("http://old-laptop:7400".to_owned()),
        online: false,
        last_seen_at: 42,
    };
    let legacy_agent = Agent {
        id: "agent-legacy".to_owned(),
        name: "red-fox".to_owned(),
        machine_id: "machine-legacy".to_owned(),
        project_id: None,
        status: AgentStatus::Stopped,
        stopped_at: Some(43),
        pinned: true,
    };
    let legacy_project = Project {
        id: "project-legacy".to_owned(),
        name: "Crouton".to_owned(),
        accent_color: "#ff0000".to_owned(),
        default_machine_id: None,
        default_directory: None,
    };
    let legacy_permission = Permission {
        sender: "red-fox".to_owned(),
        recipient: "blue-heron".to_owned(),
        allowed: true,
    };
    {
        // Schema written by the daemon before crouton-store existed: no
        // schema_version table and no Crumbs tables.
        let connection = Connection::open(&path).unwrap();
        connection
            .execute_batch(
                "CREATE TABLE machines (id TEXT PRIMARY KEY NOT NULL, data TEXT NOT NULL);
                 CREATE TABLE agents (id TEXT PRIMARY KEY NOT NULL, data TEXT NOT NULL);
                 CREATE TABLE projects (id TEXT PRIMARY KEY NOT NULL, data TEXT NOT NULL);
                 CREATE TABLE permissions (id TEXT PRIMARY KEY NOT NULL, data TEXT NOT NULL);
                 CREATE TABLE machine_tokens (
                    machine_id TEXT PRIMARY KEY NOT NULL,
                    digest TEXT NOT NULL
                 );",
            )
            .unwrap();
        connection
            .execute(
                "INSERT INTO machines (id, data) VALUES (?1, ?2)",
                params![
                    legacy_machine.id,
                    serde_json::to_string(&legacy_machine).unwrap()
                ],
            )
            .unwrap();
        connection
            .execute(
                "INSERT INTO agents (id, data) VALUES (?1, ?2)",
                params![
                    legacy_agent.id,
                    serde_json::to_string(&legacy_agent).unwrap()
                ],
            )
            .unwrap();
        connection
            .execute(
                "INSERT INTO projects (id, data) VALUES (?1, ?2)",
                params![
                    legacy_project.id,
                    serde_json::to_string(&legacy_project).unwrap()
                ],
            )
            .unwrap();
        connection
            .execute(
                "INSERT INTO permissions (id, data) VALUES (?1, ?2)",
                params![
                    "[\"red-fox\",\"blue-heron\"]",
                    serde_json::to_string(&legacy_permission).unwrap()
                ],
            )
            .unwrap();
        connection
            .execute(
                "INSERT INTO machine_tokens (machine_id, digest) VALUES (?1, ?2)",
                params!["machine-legacy", "digest-value"],
            )
            .unwrap();
    }

    let store = Store::open(&path).unwrap();
    assert_eq!(store.schema_version().unwrap(), SCHEMA_VERSION);
    assert_eq!(store.list_machines().unwrap(), vec![legacy_machine]);
    assert_eq!(store.list_agents().unwrap(), vec![legacy_agent]);
    assert_eq!(store.list_projects().unwrap(), vec![legacy_project]);
    assert_eq!(store.list_permissions().unwrap(), vec![legacy_permission]);
    assert_eq!(
        store.list_machine_tokens().unwrap(),
        vec![("machine-legacy".to_owned(), "digest-value".to_owned())]
    );
    // The Crumbs tables exist and start empty on an adopted database.
    assert!(store.list_threads().unwrap().is_empty());
    assert!(store.list_crumbs().unwrap().is_empty());
}

#[test]
fn a_newer_schema_is_rejected_instead_of_downgraded() {
    let database = TempDb::new();
    let path = database.path();
    {
        let connection = Connection::open(&path).unwrap();
        connection
            .execute_batch(
                "CREATE TABLE schema_version (version INTEGER NOT NULL);
                 INSERT INTO schema_version (version) VALUES (99);",
            )
            .unwrap();
    }
    let error = Store::open(&path).unwrap_err();
    assert!(matches!(
        error,
        StoreError::UnsupportedSchema {
            found: 99,
            supported: SCHEMA_VERSION
        }
    ));
}

#[test]
fn every_entity_survives_closing_and_reopening_the_store() {
    let database = TempDb::new();
    let path = database.path();
    let machine = Machine {
        id: "machine-1".to_owned(),
        name: "laptop".to_owned(),
        address: Some("http://laptop:7400".to_owned()),
        online: true,
        last_seen_at: 10,
    };
    let agent = Agent {
        id: "agent-1".to_owned(),
        name: "red-fox".to_owned(),
        machine_id: "machine-1".to_owned(),
        project_id: Some("project-1".to_owned()),
        status: AgentStatus::Running,
        stopped_at: None,
        pinned: true,
    };
    let project = Project {
        id: "project-1".to_owned(),
        name: "Crouton".to_owned(),
        accent_color: "#336699".to_owned(),
        default_machine_id: Some("machine-1".to_owned()),
        default_directory: Some("/tmp/crouton".to_owned()),
    };
    let permission = Permission {
        sender: "red-fox".to_owned(),
        recipient: "blue-heron".to_owned(),
        allowed: true,
    };
    let thread = sample_thread("thread-1");
    let first = sample_crumb("crumb-1", "thread-1", 1);
    let second = sample_crumb("crumb-2", "thread-1", 2);
    let mention = MentionNotification {
        thread_id: "thread-1".to_owned(),
        mentioned_agent: "blue-heron".to_owned(),
        crumb_id: "crumb-1".to_owned(),
        created_at: first.created_at,
    };
    let mut pending_crumb = sample_crumb("crumb-pending", "thread-1", 3);
    pending_crumb.requires_approval = true;
    let approval = ApprovalRequest {
        id: "approval-1".to_owned(),
        crumb: pending_crumb,
        approved: None,
    };
    {
        let store = Store::open(&path).unwrap();
        store.upsert_machine(&machine).unwrap();
        store.upsert_agent(&agent).unwrap();
        store.upsert_project(&project).unwrap();
        store.upsert_permission(&permission).unwrap();
        store
            .save_machine_token("machine-1", "digest-value")
            .unwrap();
        store.upsert_thread(&thread).unwrap();
        store.set_mute("thread-1", true).unwrap();
        store.insert_crumb(&first, CrumbState::Delivered).unwrap();
        store.insert_crumb(&second, CrumbState::Delivered).unwrap();
        store.insert_mention(&mention).unwrap();
        store.insert_approval(&approval).unwrap();
        // A pending Crumb is stored with its approval but stays out of the feed.
        assert_eq!(store.list_crumbs().unwrap().len(), 2);
    }

    let store = Store::open(&path).unwrap();
    assert_eq!(store.list_machines().unwrap(), vec![machine]);
    assert_eq!(store.list_agents().unwrap(), vec![agent]);
    assert_eq!(store.list_projects().unwrap(), vec![project]);
    assert_eq!(store.list_permissions().unwrap(), vec![permission]);
    assert_eq!(
        store.list_machine_tokens().unwrap(),
        vec![("machine-1".to_owned(), "digest-value".to_owned())]
    );
    let stored_threads = store.list_threads().unwrap();
    assert_eq!(stored_threads.len(), 1);
    assert_eq!(stored_threads[0].id, "thread-1");
    assert_eq!(stored_threads[0].exchange_count, 2);
    assert!(stored_threads[0].muted);
    assert_eq!(stored_threads[0].participants, thread.participants);
    assert_eq!(store.list_crumbs().unwrap(), vec![first.clone(), second]);
    assert_eq!(
        store.list_thread_crumbs("thread-1").unwrap(),
        vec![first, sample_crumb("crumb-2", "thread-1", 2)]
    );
    assert_eq!(store.list_mentions().unwrap(), vec![mention]);
    assert_eq!(store.list_pending_approvals().unwrap(), vec![approval]);
    assert_eq!(
        store.list_mutes().unwrap(),
        vec![crouton_store::Mute {
            thread_id: "thread-1".to_owned(),
            muted: true
        }]
    );
}

#[test]
fn resolving_or_dropping_an_approval_updates_stored_state() {
    let database = TempDb::new();
    let path = database.path();
    let mut pending = sample_crumb("crumb-pending", "thread-1", 1);
    pending.requires_approval = true;
    let approval = ApprovalRequest {
        id: "approval-1".to_owned(),
        crumb: pending.clone(),
        approved: None,
    };
    let store = Store::open(&path).unwrap();
    store.insert_approval(&approval).unwrap();
    assert_eq!(store.list_pending_approvals().unwrap().len(), 1);

    let mut delivered = pending.clone();
    delivered.requires_approval = false;
    store
        .insert_crumb(&delivered, CrumbState::Delivered)
        .unwrap();
    store.delete_approval(&approval.id).unwrap();
    assert!(store.list_pending_approvals().unwrap().is_empty());
    assert_eq!(store.list_crumbs().unwrap(), vec![delivered]);

    store.delete_crumb(&approval.crumb.id).unwrap();
    assert!(store.list_crumbs().unwrap().is_empty());
}

#[test]
fn permission_rows_are_removed_with_the_original_identifier() {
    let store = Store::open(":memory:").unwrap();
    store
        .upsert_permission(&Permission {
            sender: "red-fox".to_owned(),
            recipient: "blue-heron".to_owned(),
            allowed: true,
        })
        .unwrap();
    assert_eq!(store.list_permissions().unwrap().len(), 1);
    store.remove_permission("red-fox", "blue-heron").unwrap();
    assert!(store.list_permissions().unwrap().is_empty());
}
