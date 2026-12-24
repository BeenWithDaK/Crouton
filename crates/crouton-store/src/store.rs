use crate::{StoreError, migrations};
use crouton_core::{
    Agent, ApprovalRequest, Crumb, Machine, MentionNotification, Permission, Project, Thread,
};
use parking_lot::Mutex;
use rusqlite::{Connection, Row, params};
use serde::Serialize;
use serde::de::DeserializeOwned;
use std::collections::BTreeSet;
use std::path::Path;

/// Whether a Crumb has been handed to the thread feed yet. Cross-machine
/// actions are stored as [`CrumbState::Pending`] until an operator resolves them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CrumbState {
    Delivered,
    Pending,
}

impl CrumbState {
    fn delivered(self) -> bool {
        matches!(self, Self::Delivered)
    }
}

/// Mute state for one thread. A thread without a row is not muted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mute {
    pub thread_id: String,
    pub muted: bool,
}

const UPSERT_MACHINE: &str = "INSERT OR REPLACE INTO machines (id, data) VALUES (?1, ?2)";
const UPSERT_AGENT: &str = "INSERT OR REPLACE INTO agents (id, data) VALUES (?1, ?2)";
const UPSERT_PROJECT: &str = "INSERT OR REPLACE INTO projects (id, data) VALUES (?1, ?2)";
const UPSERT_PERMISSION: &str = "INSERT OR REPLACE INTO permissions (id, data) VALUES (?1, ?2)";
const UPSERT_MACHINE_TOKEN: &str =
    "INSERT OR REPLACE INTO machine_tokens (machine_id, digest) VALUES (?1, ?2)";
const UPSERT_THREAD: &str = "
    INSERT OR REPLACE INTO threads (id, project_id, exchange_count, participants)
    VALUES (?1, ?2, ?3, ?4)";
const UPSERT_CRUMB: &str = "
    INSERT OR REPLACE INTO crumbs
        (id, thread_id, sender, recipient, body, machine_id, exchange, created_at,
         requires_approval, delivered)
    VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)";
const UPSERT_MENTION: &str = "
    INSERT OR REPLACE INTO mentions (crumb_id, thread_id, mentioned_agent, created_at)
    VALUES (?1, ?2, ?3, ?4)";
const UPSERT_APPROVAL: &str =
    "INSERT OR REPLACE INTO approvals (id, crumb_id, approved) VALUES (?1, ?2, ?3)";
const UPSERT_MUTE: &str = "INSERT OR REPLACE INTO mutes (thread_id, muted) VALUES (?1, ?2)";
const SELECT_DELIVERED_CRUMBS: &str = "
    SELECT id, thread_id, sender, recipient, body, machine_id, exchange, created_at,
           requires_approval
    FROM crumbs WHERE delivered = 1 ORDER BY rowid";
const SELECT_THREAD_CRUMBS: &str = "
    SELECT id, thread_id, sender, recipient, body, machine_id, exchange, created_at,
           requires_approval
    FROM crumbs WHERE thread_id = ?1 AND delivered = 1 ORDER BY exchange, rowid";
const SELECT_THREADS: &str = "
    SELECT t.id, t.project_id, t.exchange_count, t.participants, COALESCE(m.muted, 0)
    FROM threads t LEFT JOIN mutes m ON m.thread_id = t.id ORDER BY t.id";
const SELECT_PENDING_APPROVALS: &str = "
    SELECT a.id, a.approved, c.id, c.thread_id, c.sender, c.recipient, c.body,
           c.machine_id, c.exchange, c.created_at, c.requires_approval
    FROM approvals a JOIN crumbs c ON c.id = a.crumb_id
    WHERE a.approved IS NULL ORDER BY a.rowid";

/// SQLite-backed persistence for Crouton state.
///
/// Opening a store runs any pending migrations, so both fresh and legacy
/// database files are ready to use before the first query.
pub struct Store {
    connection: Mutex<Connection>,
}

impl std::fmt::Debug for Store {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("Store").finish_non_exhaustive()
    }
}

impl Store {
    pub fn open(path: impl AsRef<Path>) -> Result<Self, StoreError> {
        let path = path.as_ref();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let mut connection = Connection::open(path)?;
        migrations::migrate(&mut connection)?;
        Ok(Self {
            connection: Mutex::new(connection),
        })
    }

    pub fn schema_version(&self) -> Result<u32, StoreError> {
        migrations::schema_version(&self.connection.lock())
    }

    pub fn upsert_machine(&self, machine: &Machine) -> Result<(), StoreError> {
        self.save_record(UPSERT_MACHINE, &machine.id, machine)
    }

    pub fn list_machines(&self) -> Result<Vec<Machine>, StoreError> {
        self.load_records("SELECT data FROM machines ORDER BY rowid")
    }

    pub fn upsert_agent(&self, agent: &Agent) -> Result<(), StoreError> {
        self.save_record(UPSERT_AGENT, &agent.id, agent)
    }

    pub fn list_agents(&self) -> Result<Vec<Agent>, StoreError> {
        self.load_records("SELECT data FROM agents ORDER BY rowid")
    }

    pub fn upsert_project(&self, project: &Project) -> Result<(), StoreError> {
        self.save_record(UPSERT_PROJECT, &project.id, project)
    }

    pub fn list_projects(&self) -> Result<Vec<Project>, StoreError> {
        self.load_records("SELECT data FROM projects ORDER BY rowid")
    }

    pub fn upsert_permission(&self, permission: &Permission) -> Result<(), StoreError> {
        self.save_record(
            UPSERT_PERMISSION,
            &permission_id(&permission.sender, &permission.recipient)?,
            permission,
        )
    }

    pub fn remove_permission(&self, sender: &str, recipient: &str) -> Result<(), StoreError> {
        self.connection.lock().execute(
            "DELETE FROM permissions WHERE id = ?1",
            params![permission_id(sender, recipient)?],
        )?;
        Ok(())
    }

    pub fn list_permissions(&self) -> Result<Vec<Permission>, StoreError> {
        self.load_records("SELECT data FROM permissions ORDER BY rowid")
    }

    pub fn save_machine_token(&self, machine_id: &str, digest: &str) -> Result<(), StoreError> {
        self.connection
            .lock()
            .execute(UPSERT_MACHINE_TOKEN, params![machine_id, digest])?;
        Ok(())
    }

    pub fn list_machine_tokens(&self) -> Result<Vec<(String, String)>, StoreError> {
        let connection = self.connection.lock();
        let mut statement =
            connection.prepare("SELECT machine_id, digest FROM machine_tokens ORDER BY rowid")?;
        let rows = statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
        let mut tokens = Vec::new();
        for row in rows {
            tokens.push(row?);
        }
        Ok(tokens)
    }

    pub fn insert_crumb(&self, crumb: &Crumb, state: CrumbState) -> Result<(), StoreError> {
        insert_crumb(&self.connection.lock(), crumb, state)
    }

    pub fn delete_crumb(&self, crumb_id: &str) -> Result<(), StoreError> {
        self.connection
            .lock()
            .execute("DELETE FROM crumbs WHERE id = ?1", params![crumb_id])?;
        Ok(())
    }

    /// Every delivered Crumb in the order it entered the feed.
    pub fn list_crumbs(&self) -> Result<Vec<Crumb>, StoreError> {
        let connection = self.connection.lock();
        let mut statement = connection.prepare(SELECT_DELIVERED_CRUMBS)?;
        let rows = statement.query_map([], |row| crumb_from_row(row, 0))?;
        let mut crumbs = Vec::new();
        for row in rows {
            crumbs.push(row?);
        }
        Ok(crumbs)
    }

    pub fn list_thread_crumbs(&self, thread_id: &str) -> Result<Vec<Crumb>, StoreError> {
        let connection = self.connection.lock();
        let mut statement = connection.prepare(SELECT_THREAD_CRUMBS)?;
        let rows = statement.query_map(params![thread_id], |row| crumb_from_row(row, 0))?;
        let mut crumbs = Vec::new();
        for row in rows {
            crumbs.push(row?);
        }
        Ok(crumbs)
    }

    pub fn upsert_thread(&self, thread: &Thread) -> Result<(), StoreError> {
        let participants = serde_json::to_string(&thread.participants)?;
        self.connection.lock().execute(
            UPSERT_THREAD,
            params![
                thread.id,
                thread.project_id,
                thread.exchange_count as i64,
                participants
            ],
        )?;
        Ok(())
    }

    pub fn list_threads(&self) -> Result<Vec<Thread>, StoreError> {
        let connection = self.connection.lock();
        let mut statement = connection.prepare(SELECT_THREADS)?;
        let rows = statement.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, Option<String>>(1)?,
                row.get::<_, i64>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, i64>(4)?,
            ))
        })?;
        let mut threads = Vec::new();
        for row in rows {
            let (id, project_id, exchange_count, participants, muted) = row?;
            threads.push(Thread {
                id,
                project_id,
                exchange_count: exchange_count as usize,
                participants: serde_json::from_str::<BTreeSet<String>>(&participants)?,
                muted: muted != 0,
            });
        }
        Ok(threads)
    }

    pub fn insert_mention(&self, mention: &MentionNotification) -> Result<(), StoreError> {
        self.connection.lock().execute(
            UPSERT_MENTION,
            params![
                mention.crumb_id,
                mention.thread_id,
                mention.mentioned_agent,
                mention.created_at as i64
            ],
        )?;
        Ok(())
    }

    pub fn list_mentions(&self) -> Result<Vec<MentionNotification>, StoreError> {
        let connection = self.connection.lock();
        let mut statement = connection.prepare(
            "SELECT thread_id, mentioned_agent, crumb_id, created_at FROM mentions ORDER BY rowid",
        )?;
        let rows = statement.query_map([], |row| {
            Ok(MentionNotification {
                thread_id: row.get(0)?,
                mentioned_agent: row.get(1)?,
                crumb_id: row.get(2)?,
                created_at: row.get::<_, i64>(3)? as u64,
            })
        })?;
        let mut mentions = Vec::new();
        for row in rows {
            mentions.push(row?);
        }
        Ok(mentions)
    }

    /// Stores an approval together with the Crumb it gates. The Crumb stays out
    /// of the feed until the approval is resolved and stored as delivered.
    pub fn insert_approval(&self, approval: &ApprovalRequest) -> Result<(), StoreError> {
        let mut connection = self.connection.lock();
        let transaction = connection.transaction()?;
        insert_crumb(&transaction, &approval.crumb, CrumbState::Pending)?;
        transaction.execute(
            UPSERT_APPROVAL,
            params![
                approval.id,
                approval.crumb.id,
                approval.approved.map(i64::from)
            ],
        )?;
        transaction.commit()?;
        Ok(())
    }

    pub fn list_pending_approvals(&self) -> Result<Vec<ApprovalRequest>, StoreError> {
        let connection = self.connection.lock();
        let mut statement = connection.prepare(SELECT_PENDING_APPROVALS)?;
        let rows = statement.query_map([], |row| {
            Ok(ApprovalRequest {
                id: row.get(0)?,
                approved: row.get::<_, Option<i64>>(1)?.map(|value| value != 0),
                crumb: crumb_from_row(row, 2)?,
            })
        })?;
        let mut approvals = Vec::new();
        for row in rows {
            approvals.push(row?);
        }
        Ok(approvals)
    }

    pub fn delete_approval(&self, approval_id: &str) -> Result<(), StoreError> {
        self.connection
            .lock()
            .execute("DELETE FROM approvals WHERE id = ?1", params![approval_id])?;
        Ok(())
    }

    pub fn set_mute(&self, thread_id: &str, muted: bool) -> Result<(), StoreError> {
        self.connection
            .lock()
            .execute(UPSERT_MUTE, params![thread_id, i64::from(muted)])?;
        Ok(())
    }

    pub fn list_mutes(&self) -> Result<Vec<Mute>, StoreError> {
        let connection = self.connection.lock();
        let mut statement =
            connection.prepare("SELECT thread_id, muted FROM mutes ORDER BY thread_id")?;
        let rows = statement.query_map([], |row| {
            Ok(Mute {
                thread_id: row.get(0)?,
                muted: row.get::<_, i64>(1)? != 0,
            })
        })?;
        let mut mutes = Vec::new();
        for row in rows {
            mutes.push(row?);
        }
        Ok(mutes)
    }

    fn save_record<T: Serialize>(
        &self,
        query: &str,
        id: &str,
        value: &T,
    ) -> Result<(), StoreError> {
        let json = serde_json::to_string(value)?;
        self.connection.lock().execute(query, params![id, json])?;
        Ok(())
    }

    fn load_records<T: DeserializeOwned>(&self, query: &str) -> Result<Vec<T>, StoreError> {
        let connection = self.connection.lock();
        let mut statement = connection.prepare(query)?;
        let rows = statement.query_map([], |row| row.get::<_, String>(0))?;
        let mut records = Vec::new();
        for row in rows {
            records.push(serde_json::from_str(&row?)?);
        }
        Ok(records)
    }
}

fn insert_crumb(
    connection: &Connection,
    crumb: &Crumb,
    state: CrumbState,
) -> Result<(), StoreError> {
    connection.execute(
        UPSERT_CRUMB,
        params![
            crumb.id,
            crumb.thread_id,
            crumb.sender,
            crumb.recipient,
            crumb.body,
            crumb.machine_id,
            crumb.exchange as i64,
            crumb.created_at as i64,
            i64::from(crumb.requires_approval),
            i64::from(state.delivered()),
        ],
    )?;
    Ok(())
}

fn crumb_from_row(row: &Row<'_>, offset: usize) -> rusqlite::Result<Crumb> {
    Ok(Crumb {
        id: row.get(offset)?,
        thread_id: row.get(offset + 1)?,
        sender: row.get(offset + 2)?,
        recipient: row.get(offset + 3)?,
        body: row.get(offset + 4)?,
        machine_id: row.get(offset + 5)?,
        exchange: row.get::<_, i64>(offset + 6)? as usize,
        created_at: row.get::<_, i64>(offset + 7)? as u64,
        requires_approval: row.get::<_, i64>(offset + 8)? != 0,
    })
}

fn permission_id(sender: &str, recipient: &str) -> Result<String, StoreError> {
    Ok(serde_json::to_string(&(sender, recipient))?)
}
