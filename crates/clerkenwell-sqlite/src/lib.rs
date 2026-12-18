//! Copyright (c) Scott A Dixon
//!
//! A store held in one SQLite [`Database`]: [`SqliteCollaborationStorage`], an adapter of
//! [`CollaborationStoragePort`](clerkenwell_store::CollaborationStoragePort).

mod collaboration;
mod database;
pub mod reason_codes;

pub use collaboration::SqliteCollaborationStorage;
pub use database::{Database, Durability};
