//! Clerkenwell's operations, for a front end to offer: a command line, an
//! MCP server, or another surface an application gives its people and
//! agents.
//!
//! The `clerkenwell` namespace creates, reads and edits an application's
//! collaborative documents, reverses their changes, reads their history and
//! proposals, and recovers its stores' documents. The namespace of the
//! application's definition holds one operation per projection, mutation and
//! command it declares, run by its server.
//!
//! An [`Operation`] describes one operation: its name, what it does, the
//! JSON Schemas of its input and result, the scope a caller needs, and each
//! code it refuses with. A [`Catalogue`] holds operations that take and give
//! JSON, and [`catalogue`] makes the one of a running server. A front end
//! that converts typed input itself implements [`Visit`] and takes each
//! [`TypedOperation`] from [`document_operations`] and [`recovery_operations`].
//! Another crate offers its own operations to the same front ends by giving
//! a [`Visit`] each [`TypedOperation`] it makes.
//!
//! The front end authenticates each call and gives the operation its
//! [`Caller`](clerkenwell_session::Caller) in a [`Call`]; no operation takes
//! a principal as a parameter. Every operation of this crate refuses a call
//! no principal makes with [`Refusal::unauthenticated`], before it runs. Before a call of a [`Kind::Document`]
//! operation, the front end asks the application whether the caller may
//! reach each [`DocumentScope`] the input names, and refuses one it may not
//! with [`Refusal::forbidden`]. An operation that reaches a store first has
//! [`OperationsHost::ready_store`] ready the store for the caller.
//!
//! A [`Refusal`] carries the code the store or the server refused with: a
//! document changed since the etag an edit read it at is refused as
//! `collaboration_revision`, with the accepted document and its etag.

mod catalogue;
pub mod documents;
mod generated;
pub mod history;
mod host;
mod operation;
mod proposals;
pub mod recovery;
mod refusals;
mod reversals;
mod scope;

use std::sync::Arc;

use clerkenwell_axum::ProjectionServer;
use clerkenwell_session::AuthoringStates;
use clerkenwell_store::CollaborationStores;

pub use catalogue::{Catalogue, Entry};
pub use host::{GeneratedHost, Invalid, OperationsHost, Unavailable};
pub use operation::{
    Call, CallFuture, Category, Dispatch, Effect, Kind, Operation, Records, Refusal,
    TypedOperation, Visit,
};
pub use scope::{DocumentInput, DocumentScope, VisitInputs};

/// The namespace of Clerkenwell's document and recovery operations.
pub const NAMESPACE: &str = "clerkenwell";

/// The scope a grant needs to list and read documents.
pub const DOCUMENTS_READ: &str = "clerkenwell:documents.read";
/// The scope a grant needs to create and edit documents, and to reverse
/// their changes.
pub const DOCUMENTS_WRITE: &str = "clerkenwell:documents.write";
/// The scope a grant needs to list stores, verify, export and audit
/// documents.
pub const RECOVERY_READ: &str = "clerkenwell:recovery.read";
/// The scope a grant needs to quarantine, repair and reindex documents.
pub const RECOVERY_ADMIN: &str = "clerkenwell:recovery.admin";
/// The scope a grant needs to reset a document.
pub const RECOVERY_RESET: &str = "clerkenwell:recovery.reset";

/// `clerkenwell.document.get` as an MCP resource template, for the
/// application to register on its MCP server: a document by its entity and
/// id, with the parameters that choose its store, where its entity declares
/// any, as query parameters.
pub const DOCUMENT_RESOURCE: (&str, &str) =
    (documents::GET, "clerkenwell://{entity}/{id}{?store*}");

/// A document's proposals as an MCP resource template.
pub const PROPOSALS_RESOURCE: (&str, &str) =
    (proposals::LIST, clerkenwell_session::proposals::RESOURCE);

/// Why a definition entry cannot be an operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CatalogueError {
    /// The operation's complete name.
    pub operation: String,
    pub reason: String,
}

impl std::fmt::Display for CatalogueError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "{} is not an operation: {}",
            self.operation, self.reason
        )
    }
}

impl std::error::Error for CatalogueError {}

/// Gives `visit` the document operations over the stores `authoring` keeps:
/// each document's proposals, history and reversal, then listing, reading,
/// creating, editing and deleting documents.
pub fn document_operations(
    authoring: AuthoringStates,
    host: Arc<dyn OperationsHost>,
    visit: &mut impl Visit,
) -> Result<(), CatalogueError> {
    documents::visit(visit, authoring, host)
}

/// Gives `visit` the name and the input type of each operation
/// [`document_operations`] gives, in the same order.
pub fn document_inputs(visit: &mut impl VisitInputs) {
    documents::inputs(visit);
}

/// Gives `visit` the recovery operations over `stores`. A process that
/// holds the stores under the application's exclusivity offers them without
/// a server.
pub fn recovery_operations(
    stores: CollaborationStores,
    host: Arc<dyn OperationsHost>,
    visit: &mut impl Visit,
) -> Result<(), CatalogueError> {
    recovery::visit(visit, stores, host)
}

/// One operation per projection, mutation and command of `server`'s
/// registry, under its namespace. A collaborative entity's authoring state
/// and import mutation carry encoded replica updates, so neither is an
/// operation. An entry whose schemas are not JSON Schema objects is refused.
pub fn generated_operations<A: GeneratedHost>(
    server: &Arc<ProjectionServer<A>>,
) -> Result<Vec<Entry>, CatalogueError> {
    generated::entries(server)
}

/// The operations of a running server: the document and recovery operations
/// over the stores its authoring states keep, where it serves any, then its
/// generated operations. A generated operation whose complete name another
/// operation has is refused.
pub fn catalogue<A: GeneratedHost>(
    server: &Arc<ProjectionServer<A>>,
    host: Arc<dyn OperationsHost>,
) -> Result<Catalogue, CatalogueError> {
    let mut catalogue = Catalogue::new();
    if let Some(authoring) = server.application().authoring_states() {
        document_operations(authoring.clone(), host.clone(), &mut catalogue)?;
        recovery_operations(authoring.stores().clone(), host, &mut catalogue)?;
    }
    for entry in generated_operations(server)? {
        catalogue.add(entry)?;
    }
    Ok(catalogue)
}
