//! Copyright (c) Scott A Dixon
//!
//! Clerkenwell's filesystem operations, under the `filesystem` namespace: the workspace's status
//! and documents, its upgrades and recovery, and the engine's journals. Each operation runs
//! against the workspace under its lease, in the daemon or in-process.
//!
//! [`WorkspaceOps::operations`] gives each operation to a front end as `clerkenwell-operations`
//! describes one, so a front end that offers that crate's operations offers these.
//!
//! Operations reach Clerkenwell through the product's gate, which has decided whether the
//! principal may run them. Clerkenwell does not judge principals.

pub mod codes;
pub mod formats;
pub mod lease;
pub mod operations;
pub mod workspace;

pub use formats::{DocumentFormat, FormatStatus, Upgrade};
pub use lease::{Holder, Lease, MemoryHold, MemoryLock};
pub use operations::{Entity, WorkspaceOps, NAMESPACE};
pub use workspace::{FileWorkspace, MemoryWorkspace, Workspace};
