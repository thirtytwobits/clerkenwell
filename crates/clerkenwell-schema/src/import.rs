//! A generated import mutation, apart from the document it addresses.
//!
//! The generator declares the same parameters and result for every import
//! mutation it generates: the parameters address a document and carry a
//! [`CollaborationImportUpdate`], and the result names the document and
//! carries a [`CollaborationImportAcknowledgement`]. Generated bindings
//! convert their types to and from these, and a store converts these to and
//! from its own.

use clerkenwell_events::ChangeCursor;

use crate::CollaborationExchangeMode;

/// The update a generated import mutation's parameters carry: every parameter
/// but those that address the document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CollaborationImportUpdate {
    /// The id the writer gives the import.
    pub operation_id: String,
    /// The layout version the update's operations are written in.
    pub collaboration_schema_version: i64,
    /// The etag an etag fence expects the accepted document to be read at.
    /// `None` under a frontier fence.
    pub expected_etag: Option<String>,
    /// Whether the import creates the document or edits it.
    pub exchange_mode: CollaborationExchangeMode,
    /// The frontier the update's operations follow.
    pub base_frontier_base64: Option<String>,
    /// The operations to import.
    pub update_base64: String,
    /// The nonce of every peer block the update's operations are written under.
    pub peer_nonces: Vec<String>,
    /// Why the writer made the change.
    pub intent: Option<String>,
}

/// What an import left accepted, as a generated import mutation's result
/// carries it: every member but the document's id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CollaborationImportAcknowledgement {
    /// The id of the import.
    pub operation_id: String,
    /// Whether the store had already accepted the import.
    pub duplicate: bool,
    /// The layout version the accepted document's operations are written in.
    pub collaboration_schema_version: u32,
    /// The accepted state's etag.
    pub etag: String,
    /// The frontier of the accepted state.
    pub accepted_frontier_base64: String,
    /// The accepted operations the writer lacks: those beyond its base
    /// frontier and the update it sent.
    pub missing_update_base64: String,
    /// The change the store journalled for the import. `None` when the
    /// import changed nothing, and when the store no longer retains the
    /// operation of a duplicate.
    pub change: Option<ChangeCursor>,
}
