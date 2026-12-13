//! A principal's creation or deletion of a collaborative document, as one
//! authorised request.
//!
//! Each request names the operation it is: a retry under the same operation
//! id is answered as a duplicate. Each answers with the change the store
//! journalled, which `document.revert` reverses.

use std::collections::BTreeMap;

use clerkenwell_events::{ChangeCursor, Principal};
use clerkenwell_schema::GeneratedCollaborationEntitySpec;
use clerkenwell_store::{
    CollaborationCandidate, CollaborationDocumentCreation, CollaborationDocumentDeletion,
    CollaborationDocumentId, CollaborationService, StoreError,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

pub const CREATE: &str = "document.create";
pub const DELETE: &str = "document.delete";

/// A document, and the parameters that choose the store keeping it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DocumentTarget {
    #[schemars(length(min = 1))]
    pub entity: String,
    #[schemars(length(min = 1))]
    pub id: String,
    /// The parameters that choose the store keeping the document, where its
    /// entity declares any.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub store: BTreeMap<String, String>,
}

impl DocumentTarget {
    /// The document the target names.
    pub fn document(&self) -> CollaborationDocumentId {
        CollaborationDocumentId::new(&self.entity, &self.id)
    }
}

/// A document to create.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateRequest {
    #[schemars(length(min = 1))]
    pub entity: String,
    /// The id the document is kept under.
    #[schemars(length(min = 1))]
    pub id: String,
    /// The parameters that choose the store that keeps the document, where
    /// its entity declares any.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub store: BTreeMap<String, String>,
    /// Names the creation: a retry under it is answered as a duplicate.
    #[schemars(length(min = 1))]
    pub operation_id: String,
    /// The document as its first version holds it.
    pub document: Value,
    /// Why the document is made.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub intent: Option<String>,
}

impl CreateRequest {
    /// The document the creation makes.
    pub fn target(&self) -> DocumentTarget {
        DocumentTarget {
            entity: self.entity.clone(),
            id: self.id.clone(),
            store: self.store.clone(),
        }
    }
}

/// A document to delete.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DeleteRequest {
    #[schemars(length(min = 1))]
    pub entity: String,
    #[schemars(length(min = 1))]
    pub id: String,
    /// The parameters that choose the store keeping the document, where its
    /// entity declares any.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub store: BTreeMap<String, String>,
    /// Names the deletion: a retry under it is answered as a duplicate.
    #[schemars(length(min = 1))]
    pub operation_id: String,
    /// Why the document is deleted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub intent: Option<String>,
}

impl DeleteRequest {
    /// The document the deletion removes.
    pub fn target(&self) -> DocumentTarget {
        DocumentTarget {
            entity: self.entity.clone(),
            id: self.id.clone(),
            store: self.store.clone(),
        }
    }
}

/// The change a creation or a deletion journalled.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DocumentChanged {
    /// The change the store journalled, as a reversal names it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub change: Option<ChangeCursor>,
    /// Whether the request was a retry of one the store already made.
    pub duplicate: bool,
}

/// Creates the document `request` names as `actor`, and answers with the
/// change the store journalled. `plan` gives the plan of the request's
/// entity. `store` routes the request to the store that keeps the document,
/// once `actor` may write it. `validate` judges the document the creation
/// would leave. A document the store holds is refused as
/// `collaboration_document_exists`.
pub fn create<E: From<StoreError>>(
    request: CreateRequest,
    actor: &Principal,
    plan: impl FnOnce(&str) -> Result<&'static GeneratedCollaborationEntitySpec, E>,
    store: impl FnOnce(&DocumentTarget) -> Result<CollaborationService, E>,
    validate: impl Fn(&DocumentTarget, &CollaborationCandidate<'_>) -> Result<(), E>,
) -> Result<DocumentChanged, E> {
    let target = request.target();
    let plan = plan(&target.entity)?;
    let service = store(&target)?;
    let created = service.create(
        plan,
        CollaborationDocumentCreation {
            document: target.document(),
            operation_id: request.operation_id,
            created: request.document,
            actor: actor.clone(),
            intent: request.intent,
        },
        |candidate| validate(&target, candidate),
    )?;
    Ok(DocumentChanged {
        change: created.change,
        duplicate: created.duplicate,
    })
}

/// Deletes the document `request` names as `actor`, and answers with the
/// change the store journalled. `store` routes the request to the store that
/// keeps the document, once `actor` may write it. `validate` judges the
/// deletion before the store deletes the document. A document the store
/// does not hold is refused as `collaboration_document_not_found`.
pub fn delete<E: From<StoreError>>(
    request: DeleteRequest,
    actor: &Principal,
    store: impl FnOnce(&DocumentTarget) -> Result<CollaborationService, E>,
    validate: impl FnOnce(&DocumentTarget) -> Result<(), E>,
) -> Result<DocumentChanged, E> {
    let target = request.target();
    let service = store(&target)?;
    validate(&target)?;
    let deleted = service
        .delete_document(CollaborationDocumentDeletion {
            document: target.document(),
            operation_id: request.operation_id,
            actor: actor.clone(),
            intent: request.intent,
        })?
        .ok_or_else(|| {
            StoreError::not_found("The store holds no such document.")
                .with_data(json!({ "code": "collaboration_document_not_found" }))
        })?;
    Ok(DocumentChanged {
        change: deleted.change,
        duplicate: deleted.duplicate,
    })
}
