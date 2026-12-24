#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used))]

//! SQLite persistence for Crouton. Every entity the hub keeps in memory has a
//! typed read/write path here, and migrations keep older database files usable.

mod error;
mod migrations;
mod store;

pub use error::StoreError;
pub use migrations::{MIGRATIONS, SCHEMA_VERSION};
pub use store::{CrumbState, Mute, Store};
