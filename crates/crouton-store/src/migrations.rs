use crate::StoreError;
use rusqlite::{Connection, params};

/// Schema version written by this build. Bump it and append to [`MIGRATIONS`]
/// when a new numbered migration is added (for example `license_usage`).
pub const SCHEMA_VERSION: u32 = 1;

/// Numbered migrations in application order. Every entry must be non-destructive:
/// a database written by an older build is upgraded in place, never recreated.
pub const MIGRATIONS: &[(u32, &str)] = &[(1, MIGRATION_1)];

/// Migration 1 creates the daemon's original record tables and the Crumbs tables.
///
/// The original tables use `IF NOT EXISTS` so a database written before
/// `schema_version` existed is adopted as-is: its rows stay readable and no data
/// is dropped while the new Crumbs tables are added alongside it.
const MIGRATION_1: &str = "
    CREATE TABLE IF NOT EXISTS machines (
        id TEXT PRIMARY KEY NOT NULL,
        data TEXT NOT NULL
    );
    CREATE TABLE IF NOT EXISTS agents (
        id TEXT PRIMARY KEY NOT NULL,
        data TEXT NOT NULL
    );
    CREATE TABLE IF NOT EXISTS projects (
        id TEXT PRIMARY KEY NOT NULL,
        data TEXT NOT NULL
    );
    CREATE TABLE IF NOT EXISTS permissions (
        id TEXT PRIMARY KEY NOT NULL,
        data TEXT NOT NULL
    );
    CREATE TABLE IF NOT EXISTS machine_tokens (
        machine_id TEXT PRIMARY KEY NOT NULL,
        digest TEXT NOT NULL
    );

    CREATE TABLE IF NOT EXISTS threads (
        id TEXT PRIMARY KEY NOT NULL,
        project_id TEXT,
        exchange_count INTEGER NOT NULL,
        participants TEXT NOT NULL
    );
    CREATE TABLE IF NOT EXISTS crumbs (
        id TEXT PRIMARY KEY NOT NULL,
        thread_id TEXT NOT NULL,
        sender TEXT NOT NULL,
        recipient TEXT,
        body TEXT NOT NULL,
        machine_id TEXT,
        exchange INTEGER NOT NULL,
        created_at INTEGER NOT NULL,
        requires_approval INTEGER NOT NULL,
        delivered INTEGER NOT NULL
    );
    CREATE INDEX IF NOT EXISTS crumbs_thread_id ON crumbs (thread_id);
    CREATE TABLE IF NOT EXISTS mentions (
        crumb_id TEXT NOT NULL,
        thread_id TEXT NOT NULL,
        mentioned_agent TEXT NOT NULL,
        created_at INTEGER NOT NULL,
        PRIMARY KEY (crumb_id, mentioned_agent)
    );
    CREATE TABLE IF NOT EXISTS approvals (
        id TEXT PRIMARY KEY NOT NULL,
        crumb_id TEXT NOT NULL,
        approved INTEGER
    );
    CREATE TABLE IF NOT EXISTS mutes (
        thread_id TEXT PRIMARY KEY NOT NULL,
        muted INTEGER NOT NULL
    );
";

/// Applies pending migrations in order, each inside its own transaction, and
/// returns the resulting schema version.
pub(crate) fn migrate(connection: &mut Connection) -> Result<u32, StoreError> {
    connection.execute_batch(
        "PRAGMA journal_mode = WAL;
         CREATE TABLE IF NOT EXISTS schema_version (version INTEGER NOT NULL);
         INSERT INTO schema_version (version)
            SELECT 0 WHERE NOT EXISTS (SELECT 1 FROM schema_version);",
    )?;
    let mut version = schema_version(connection)?;
    if version > SCHEMA_VERSION {
        return Err(StoreError::UnsupportedSchema {
            found: version,
            supported: SCHEMA_VERSION,
        });
    }
    for (number, sql) in MIGRATIONS {
        if *number <= version {
            continue;
        }
        let transaction = connection.transaction()?;
        transaction.execute_batch(sql)?;
        transaction.execute(
            "UPDATE schema_version SET version = ?1",
            params![i64::from(*number)],
        )?;
        transaction.commit()?;
        version = *number;
    }
    Ok(version)
}

pub(crate) fn schema_version(connection: &Connection) -> Result<u32, StoreError> {
    let mut statement = connection.prepare("SELECT version FROM schema_version LIMIT 1")?;
    let mut rows = statement.query([])?;
    let Some(row) = rows.next()? else {
        return Ok(0);
    };
    let version: i64 = row.get(0)?;
    u32::try_from(version).map_err(|_| StoreError::InvalidSchemaVersion(version))
}
