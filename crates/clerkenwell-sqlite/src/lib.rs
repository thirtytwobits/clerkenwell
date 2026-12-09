//! Copyright (c) Scott A Dixon
//!
//! A store held in one SQLite [`Database`]: [`SqliteCollaborationStorage`], an adapter of
//! [`CollaborationStoragePort`](clerkenwell_store::CollaborationStoragePort), and
//! [`SqliteLogStore`], an adapter of [`LogStore`](clerkenwell_fs_logs::LogStore).

mod collaboration;
mod database;
mod logs;

pub use collaboration::SqliteCollaborationStorage;
pub use database::Database;
pub use logs::SqliteLogStore;
