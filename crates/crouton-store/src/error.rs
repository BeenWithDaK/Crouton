use thiserror::Error;

/// Failures surfaced by [`crate::Store`]. Callers decide whether a storage
/// failure is fatal for the request they are serving.
#[derive(Debug, Error)]
pub enum StoreError {
    #[error("sqlite error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("filesystem error: {0}")]
    Io(#[from] std::io::Error),
    #[error("database schema version {found} is newer than supported version {supported}")]
    UnsupportedSchema { found: u32, supported: u32 },
    #[error("database schema version {0} is not a valid version number")]
    InvalidSchemaVersion(i64),
}
