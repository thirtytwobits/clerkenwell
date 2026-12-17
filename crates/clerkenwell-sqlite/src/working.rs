//! Copyright (c) Scott A Dixon
//!
//! What a portable workspace is edited in when its store and its log documents are held in one
//! SQLite database.

use crate::{Database, SqliteCollaborationStorage, SqliteLogStore};
use clerkenwell_fs_kernel::leases::Leases;
use clerkenwell_fs_kernel::WallClock;
use clerkenwell_fs_logs::{BlobStore, LogStore};
use clerkenwell_portable::{Replacement, Working};
use clerkenwell_store::{StoreError, StoreResult, WorkingStorage};
use std::sync::Arc;

/// What a portable workspace is edited in: a store's documents and log documents held in one
/// [`Database`], and blobs kept in a blob store beside it.
///
/// The [`Database`] is held against every other connection, so a second process fails to open
/// it for as long as the workspace's process has it open, and the exclusions a workspace keeps
/// in its process's memory cover every writer of its documents and its log documents.
///
/// The blob store and the leases are the caller's. A blob store that keeps its blobs as files
/// is held against a second process by the leases that fence its writes:
/// [`FileLeases`](clerkenwell_fs_kernel::leases::FileLeases) hold the root of the files, and
/// leases kept in memory do not.
///
/// The replacement is one database beside this one, which holds the replacement's documents
/// and its log documents. An adoption replaces this database's envelopes, journal blocks,
/// change log and log documents with the replacement database's in one transaction.
#[derive(Debug, Clone)]
pub struct SqliteWorking {
    database: Database,
    documents: Arc<SqliteCollaborationStorage>,
    logs: Arc<SqliteLogStore>,
    blobs: Arc<dyn BlobStore>,
    leases: Arc<dyn Leases>,
    clock: WallClock,
}

impl SqliteWorking {
    /// The documents and log documents `database` holds, with the blobs `blobs` keeps.
    /// `leases` fence the writes of the log documents and of `blobs`, and the log documents'
    /// records are recorded on `clock`.
    pub fn new(
        database: Database,
        blobs: Arc<dyn BlobStore>,
        leases: Arc<dyn Leases>,
        clock: WallClock,
    ) -> Self {
        Self {
            documents: Arc::new(SqliteCollaborationStorage::new(database.clone())),
            logs: Arc::new(SqliteLogStore::new(
                database.clone(),
                leases.clone(),
                clock.clone(),
            )),
            database,
            blobs,
            leases,
            clock,
        }
    }
}

impl Working for SqliteWorking {
    fn documents(&self) -> Arc<dyn WorkingStorage> {
        self.documents.clone()
    }

    fn logs(&self) -> Arc<dyn LogStore> {
        self.logs.clone()
    }

    fn blobs(&self) -> Arc<dyn BlobStore> {
        self.blobs.clone()
    }

    fn leases(&self) -> Arc<dyn Leases> {
        self.leases.clone()
    }

    fn replacement(&self) -> StoreResult<Replacement> {
        let replacement = self
            .database
            .replacement()
            .map_err(|error| StoreError::internal(error.to_string()))?;
        Ok(Replacement {
            documents: Arc::new(SqliteCollaborationStorage::new(replacement.clone())),
            logs: Arc::new(SqliteLogStore::new(
                replacement,
                self.leases.clone(),
                self.clock.clone(),
            )),
        })
    }

    fn adopt(&self, expected: Option<&[u8]>, log_end: u64, record: &[u8]) -> StoreResult<bool> {
        self.documents.adopt(expected, log_end, record)
    }
}
