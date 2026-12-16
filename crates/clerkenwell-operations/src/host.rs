//! What the application supplies.

use clerkenwell_axum::RpcFailure;
use clerkenwell_schema::GeneratedTransportValue;
use clerkenwell_session::{Caller, ProjectionHost};
use clerkenwell_store::CollaborationCandidate;
use serde_json::Value;

use crate::scope::DocumentScope;

/// The application's stores and its document validation.
pub trait OperationsHost: Send + Sync + 'static {
    /// Readies the store `store` names for `caller`, before an operation of
    /// the caller looks the store up. The default readies nothing.
    fn ready_store(&self, caller: &Caller, store: &str) -> Result<(), Unavailable> {
        let _ = (caller, store);
        Ok(())
    }

    /// Judges `candidate`, the document an edit would leave and the document
    /// its store holds, as the application's imports judge it. `scope` names
    /// the document and the parameters that choose its store.
    fn validate(
        &self,
        scope: &DocumentScope,
        candidate: &CollaborationCandidate<'_>,
    ) -> Result<(), Invalid>;

    /// Judges the deletion of the document `scope` names, before the store
    /// deletes it: a deletion, or the reversal of the document's creation.
    /// The default accepts every deletion.
    fn validate_deletion(&self, scope: &DocumentScope) -> Result<(), Invalid> {
        let _ = scope;
        Ok(())
    }
}

/// Why the application refuses a document, as `validation_failed`.
#[derive(Debug, Clone, PartialEq)]
pub struct Invalid {
    pub message: String,
    pub details: Option<Value>,
}

impl Invalid {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            details: None,
        }
    }
}

/// Why the application cannot ready a store, as `store_unavailable`.
#[derive(Debug, Clone, PartialEq)]
pub struct Unavailable {
    pub message: String,
    pub details: Option<Value>,
}

impl Unavailable {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            details: None,
        }
    }
}

/// A projection host whose projections, mutations and commands Clerkenwell
/// offers as operations: one built on the transport types generated from its
/// definition, served by a [`clerkenwell_axum::ProjectionServer`].
pub trait GeneratedHost:
    ProjectionHost<
        Failure = RpcFailure,
        Snapshot: GeneratedTransportValue + 'static,
        Patch: Sync + 'static,
        Delivery: Sync + 'static,
        MutationResult: GeneratedTransportValue + 'static,
        CommandResult: GeneratedTransportValue + 'static,
        Announcement: 'static,
    > + Send
    + Sync
    + 'static
{
}

impl<A> GeneratedHost for A where
    A: ProjectionHost<
            Failure = RpcFailure,
            Snapshot: GeneratedTransportValue + 'static,
            Patch: Sync + 'static,
            Delivery: Sync + 'static,
            MutationResult: GeneratedTransportValue + 'static,
            CommandResult: GeneratedTransportValue + 'static,
            Announcement: 'static,
        > + Send
        + Sync
        + 'static
{
}
