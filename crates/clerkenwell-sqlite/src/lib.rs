//! Copyright (c) Scott A Dixon
//!
//! A store held in one SQLite [`Database`]: [`SqliteCollaborationStorage`], an adapter of
//! [`CollaborationStoragePort`](clerkenwell_store::CollaborationStoragePort), and
//! [`SqliteLogStore`], an adapter of [`LogStore`](clerkenwell_fs_logs::LogStore), and
//! [`SqliteWorking`], what a [`PortableWorkspace`](clerkenwell_portable::PortableWorkspace) is
//! edited in.

mod collaboration;
mod database;
mod logs;
pub mod reason_codes;
mod working;

pub use collaboration::SqliteCollaborationStorage;
pub use database::Database;
pub use logs::SqliteLogStore;
pub use working::SqliteWorking;
