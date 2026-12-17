//! Copyright (c) Scott A Dixon
//!
//! The reason codes log documents name their refusals with. A product's catalogue of reason codes
//! includes them.

/// A write or a read named a revision the document is not at, or a creation named a document
/// that exists.
pub const LOG_STALE: &str = "log_stale";

/// Another holder holds a log document a copy would write.
pub const LOG_HELD: &str = "log_held";

/// Data the store needs to read a log document is absent.
pub const LOG_MISSING: &str = "log_missing";

/// What is stored for a log document breaks the store's contract.
pub const LOG_INVALID: &str = "log_invalid";

/// Storage refused a read of a log document.
pub const LOG_INACCESSIBLE: &str = "log_inaccessible";

/// Another holder holds a document whose blobs a copy would write.
pub const BLOB_HELD: &str = "blob_held";

/// A blob a read names is absent.
pub const BLOB_MISSING: &str = "blob_missing";

/// A blob's bytes do not match the digest that names it.
pub const BLOB_CORRUPT: &str = "blob_corrupt";
