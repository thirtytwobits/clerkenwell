//! Creating, reading, editing and deleting an application's collaborative
//! documents.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::future::Future;
use std::sync::Arc;

use clerkenwell_events::ChangeCursor;
use clerkenwell_schema::GeneratedCollaborationEntitySpec;
use clerkenwell_session::{AuthoringStates, Caller};
use clerkenwell_store::{
    CollaborationDeletion, CollaborationDocumentCreation, CollaborationDocumentDeletion,
    CollaborationDocumentEdit, CollaborationDocumentId, CollaborationDocumentRead,
    CollaborationDocumentSummary, CollaborationImportResult, CollaborationService,
    CollaborationTextEdit, CollaborationVersion, StoreError,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use crate::host::{Invalid, OperationsHost};
use crate::operation::{Call, Category, Effect, Kind, Refusal, TypedOperation, Visit};
use crate::refusals::{self, VALIDATION_FAILED};
use crate::scope::{DocumentInput, DocumentScope, VisitInputs};
use crate::CatalogueError;
use crate::{DOCUMENTS_READ, DOCUMENTS_WRITE};

/// The documents of one entity.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListInput {
    #[schemars(length(min = 1))]
    pub entity: String,
    /// The parameters that choose the store keeping the entity's documents,
    /// where it declares any.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub store: BTreeMap<String, String>,
}

/// One document.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GetInput {
    #[schemars(length(min = 1))]
    pub entity: String,
    #[schemars(length(min = 1))]
    pub id: String,
    /// The parameters that choose the store keeping the document, where its
    /// entity declares any.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub store: BTreeMap<String, String>,
}

/// A document to create.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateInput {
    #[schemars(length(min = 1))]
    pub entity: String,
    /// The id the document is kept under.
    #[schemars(length(min = 1))]
    pub id: String,
    /// The parameters that choose the store that keeps the document, where
    /// its entity declares any.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub store: BTreeMap<String, String>,
    /// Names the creation: a retry under it is answered with the result the
    /// creation was accepted with.
    #[schemars(length(min = 1))]
    pub operation_id: String,
    /// The document as its first version holds it.
    pub document: Value,
    /// Why the document is made.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub intent: Option<String>,
}

/// A document to delete.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DeleteInput {
    #[schemars(length(min = 1))]
    pub entity: String,
    #[schemars(length(min = 1))]
    pub id: String,
    /// The parameters that choose the store keeping the document, where its
    /// entity declares any.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub store: BTreeMap<String, String>,
    /// Names the deletion: a retry under it is answered with the change the
    /// deletion journalled.
    #[schemars(length(min = 1))]
    pub operation_id: String,
    /// Why the document is deleted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub intent: Option<String>,
}

/// A whole document, edited from the one read at `etag`.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EditInput {
    #[schemars(length(min = 1))]
    pub entity: String,
    #[schemars(length(min = 1))]
    pub id: String,
    /// The parameters that choose the store keeping the document, where its
    /// entity declares any.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub store: BTreeMap<String, String>,
    /// Names the edit: a retry under it is answered with the result the edit
    /// was accepted with.
    #[schemars(length(min = 1))]
    pub operation_id: String,
    /// The etag of the document as it was read.
    #[schemars(length(min = 1))]
    pub etag: String,
    /// The document as it was read, edited.
    pub document: Value,
    /// Why the change is made.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub intent: Option<String>,
}

/// A replacement of the text one text field held at a frontier.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EditTextInput {
    #[schemars(length(min = 1))]
    pub entity: String,
    #[schemars(length(min = 1))]
    pub id: String,
    /// The parameters that choose the store keeping the document, where its
    /// entity declares any.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub store: BTreeMap<String, String>,
    /// Names the edit: a retry under it is answered with the result the edit
    /// was accepted with.
    #[schemars(length(min = 1))]
    pub operation_id: String,
    /// The text field's path in the entity's collaboration plan.
    #[schemars(length(min = 1))]
    pub field_path: String,
    /// The identity of each keyed item on the field's path, by its variable.
    #[serde(default)]
    pub identities: BTreeMap<String, String>,
    /// The frontier of the document as it was read.
    #[schemars(length(min = 1))]
    pub frontier_base64: String,
    /// The text the field held at the frontier.
    pub read: String,
    pub replacement: String,
    /// Why the change is made.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub intent: Option<String>,
}

impl DocumentInput for ListInput {
    fn documents(&self) -> Vec<DocumentScope> {
        vec![self.scope()]
    }
}

impl ListInput {
    fn scope(&self) -> DocumentScope {
        DocumentScope::new(&self.entity, None, &self.store)
    }
}

impl DocumentInput for GetInput {
    fn documents(&self) -> Vec<DocumentScope> {
        vec![self.scope()]
    }
}

impl GetInput {
    fn scope(&self) -> DocumentScope {
        DocumentScope::new(&self.entity, Some(&self.id), &self.store)
    }
}

impl DocumentInput for CreateInput {
    fn documents(&self) -> Vec<DocumentScope> {
        vec![self.scope()]
    }
}

impl CreateInput {
    fn scope(&self) -> DocumentScope {
        DocumentScope::new(&self.entity, Some(&self.id), &self.store)
    }
}

impl DocumentInput for DeleteInput {
    fn documents(&self) -> Vec<DocumentScope> {
        vec![self.scope()]
    }
}

impl DeleteInput {
    fn scope(&self) -> DocumentScope {
        DocumentScope::new(&self.entity, Some(&self.id), &self.store)
    }
}

impl DocumentInput for EditInput {
    fn documents(&self) -> Vec<DocumentScope> {
        vec![self.scope()]
    }
}

impl EditInput {
    fn scope(&self) -> DocumentScope {
        DocumentScope::new(&self.entity, Some(&self.id), &self.store)
    }
}

impl DocumentInput for EditTextInput {
    fn documents(&self) -> Vec<DocumentScope> {
        vec![self.scope()]
    }
}

impl EditTextInput {
    fn scope(&self) -> DocumentScope {
        DocumentScope::new(&self.entity, Some(&self.id), &self.store)
    }
}

/// A document's version: the history it belongs to, and how far each of the
/// peers that wrote it has written.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DocumentVersion {
    pub incarnation: String,
    /// By peer, in decimal.
    pub peers: BTreeMap<String, u64>,
}

impl From<CollaborationVersion> for DocumentVersion {
    fn from(version: CollaborationVersion) -> Self {
        Self {
            incarnation: version.incarnation,
            peers: version
                .peers
                .into_iter()
                .map(|(peer, counter)| (peer.to_string(), counter))
                .collect(),
        }
    }
}

/// What a stored document is.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DocumentSummary {
    pub id: String,
    pub etag: String,
    pub generation: u64,
    pub version: DocumentVersion,
}

impl From<CollaborationDocumentSummary> for DocumentSummary {
    fn from(summary: CollaborationDocumentSummary) -> Self {
        Self {
            id: summary.document.resource_id,
            etag: summary.etag,
            generation: summary.generation,
            version: summary.version.into(),
        }
    }
}

/// The documents of one entity, in id order.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Documents {
    pub documents: Vec<DocumentSummary>,
}

/// A document as one read found it.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Document {
    pub document: Value,
    pub etag: String,
    pub generation: u64,
    pub version: DocumentVersion,
    /// The frontier a text edit names as the document it read.
    pub accepted_frontier_base64: String,
}

impl From<CollaborationDocumentRead> for Document {
    fn from(read: CollaborationDocumentRead) -> Self {
        Self {
            document: read.document,
            etag: read.summary.etag,
            generation: read.summary.generation,
            version: read.summary.version.into(),
            accepted_frontier_base64: read.accepted_frontier_base64,
        }
    }
}

/// The document a creation left accepted.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Created {
    pub document: Value,
    pub etag: String,
    pub generation: u64,
    pub version: DocumentVersion,
    /// The frontier a text edit names as the document it read.
    pub accepted_frontier_base64: String,
    /// Whether the call was a retry of a creation already accepted.
    pub duplicate: bool,
    /// The change the store journalled for the creation, as a reversal
    /// names it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub change: Option<ChangeCursor>,
}

impl From<CollaborationImportResult> for Created {
    fn from(imported: CollaborationImportResult) -> Self {
        Self {
            document: imported.materialized,
            etag: imported.etag,
            generation: imported.generation,
            version: imported.version.into(),
            accepted_frontier_base64: imported.accepted_frontier_base64,
            duplicate: imported.duplicate,
            change: imported.change,
        }
    }
}

/// What a deletion journalled.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Deleted {
    /// Whether the call was a retry of a deletion already made.
    pub duplicate: bool,
    /// The change the store journalled for the deletion, as a reversal
    /// names it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub change: Option<ChangeCursor>,
}

impl From<CollaborationDeletion> for Deleted {
    fn from(deleted: CollaborationDeletion) -> Self {
        Self {
            duplicate: deleted.duplicate,
            change: deleted.change,
        }
    }
}

/// The document an edit left accepted.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Edited {
    pub document: Value,
    pub etag: String,
    pub generation: u64,
    pub version: DocumentVersion,
    /// The frontier a text edit names as the document it read.
    pub accepted_frontier_base64: String,
    /// Whether the call was a retry of an edit already accepted.
    pub duplicate: bool,
    /// The change the store journalled for the edit, as a reversal names
    /// it. An edit that changed nothing has none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub change: Option<ChangeCursor>,
}

impl From<CollaborationImportResult> for Edited {
    fn from(imported: CollaborationImportResult) -> Self {
        Self {
            document: imported.materialized,
            etag: imported.etag,
            generation: imported.generation,
            version: imported.version.into(),
            accepted_frontier_base64: imported.accepted_frontier_base64,
            duplicate: imported.duplicate,
            change: imported.change,
        }
    }
}

pub(crate) const LIST: &str = "clerkenwell.document.list";
pub(crate) const GET: &str = "clerkenwell.document.get";
pub(crate) const CREATE: &str = "clerkenwell.document.create";
pub(crate) const EDIT: &str = "clerkenwell.document.edit";
pub(crate) const EDIT_TEXT: &str = "clerkenwell.document.editText";
pub(crate) const DELETE: &str = "clerkenwell.document.delete";

/// Why a creation or an edit was not committed: the store refused or failed
/// it, or the application refused the document it would leave.
pub(crate) enum EditFailure {
    Store(StoreError),
    Invalid(Invalid),
}

impl From<StoreError> for EditFailure {
    fn from(error: StoreError) -> Self {
        Self::Store(error)
    }
}

impl From<EditFailure> for Refusal {
    fn from(failure: EditFailure) -> Self {
        match failure {
            EditFailure::Store(error) => refusals::store(error),
            EditFailure::Invalid(invalid) => refusals::invalid(invalid),
        }
    }
}

/// A document operation: idempotent unless it says otherwise.
pub(crate) fn declared<I, O, F, Fut>(
    name: &str,
    description: &str,
    effect: Effect,
    scope: &str,
    run: F,
) -> TypedOperation<I, O>
where
    I: DocumentInput + JsonSchema,
    O: JsonSchema + 'static,
    F: Fn(Call, I) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<O, Refusal>> + Send + 'static,
{
    TypedOperation::declared(
        name,
        description,
        Kind::Document,
        effect,
        scope,
        I::documents,
        run,
    )
    .idempotent(true)
}

/// The name and input type of each operation [`visit`] gives.
pub(crate) fn inputs(visit: &mut impl VisitInputs) {
    crate::proposals::inputs(visit);
    crate::history::inputs(visit);
    crate::reversals::inputs(visit);
    visit.input::<ListInput>(LIST);
    visit.input::<GetInput>(GET);
    visit.input::<CreateInput>(CREATE);
    visit.input::<EditInput>(EDIT);
    visit.input::<EditTextInput>(EDIT_TEXT);
    visit.input::<DeleteInput>(DELETE);
}

/// The document operations over `authoring`'s stores.
pub(crate) fn visit(
    visit: &mut impl Visit,
    authoring: AuthoringStates,
    host: Arc<dyn OperationsHost>,
) -> Result<(), CatalogueError> {
    crate::proposals::visit(visit, &authoring, &host)?;
    crate::history::visit(visit, &authoring, &host)?;
    crate::reversals::visit(visit, &authoring, &host)?;
    let authoring = Arc::new(authoring);
    let (list_authoring, list_host) = (authoring.clone(), host.clone());
    let (get_authoring, get_host) = (authoring.clone(), host.clone());
    let (create_authoring, create_host) = (authoring.clone(), host.clone());
    let (edit_authoring, edit_host) = (authoring.clone(), host.clone());
    let (text_authoring, text_host) = (authoring.clone(), host.clone());
    let (delete_authoring, delete_host) = (authoring, host);
    visit.operation(declared(
        LIST,
        "The documents of one collaborative entity, each with its etag, generation and version.",
        Effect::Query,
        DOCUMENTS_READ,
        move |call: Call, input: ListInput| {
            let (authoring, host) = (list_authoring.clone(), list_host.clone());
            async move {
                let (plan, service) = store(
                    &authoring,
                    &*host,
                    call.caller()?,
                    &input.entity,
                    &input.store,
                )?;
                let summaries = service.summaries(plan.name).map_err(refusals::store)?;
                Ok(Documents {
                    documents: summaries.into_iter().map(DocumentSummary::from).collect(),
                })
            }
        },
    ))?;
    visit.operation(declared(
        GET,
        "A collaborative document as JSON, with its etag, generation, version and the frontier a text edit names.",
        Effect::Query,
        DOCUMENTS_READ,
        move |call: Call, input: GetInput| {
            let (authoring, host) = (get_authoring.clone(), get_host.clone());
            async move {
                let (plan, service, document) = located(
                    &authoring,
                    &*host,
                    call.caller()?,
                    &input.entity,
                    &input.id,
                    &input.store,
                )?;
                let read = service
                    .read_document(plan, &document)
                    .map_err(refusals::store)?
                    .ok_or_else(|| absent(&document))?;
                Ok(Document::from(read))
            }
        },
    ))?;
    visit.operation(
        declared(
            CREATE,
            "Creates a collaborative document: takes the document and the id it is kept under. An id its store holds is refused.",
            Effect::Mutation,
            DOCUMENTS_WRITE,
            move |call: Call, input: CreateInput| {
                let (authoring, host) = (create_authoring.clone(), create_host.clone());
                async move {
                    let actor = call.caller()?.principal().clone();
                    let (plan, service) =
                        store(&authoring, &*host, call.caller()?, &input.entity, &input.store)?;
                    creatable(plan, &input.id)?;
                    let scope = input.scope();
                    let created = service.create(
                        plan,
                        CollaborationDocumentCreation {
                            document: CollaborationDocumentId::new(plan.name, input.id),
                            operation_id: input.operation_id,
                            created: input.document,
                            actor,
                            intent: input.intent,
                        },
                        |candidate| host.validate(&scope, candidate).map_err(EditFailure::Invalid),
                    )?;
                    Ok(Created::from(created))
                }
            },
        )
        .refusal(VALIDATION_FAILED.0, VALIDATION_FAILED.1),
    )?;
    visit.operation(
        declared(
            EDIT,
            "Edits a whole collaborative document: takes the document as it was read, edited, and the etag it was read at. A document changed since is refused with the accepted document and its etag.",
            Effect::Mutation,
            DOCUMENTS_WRITE,
            move |call: Call, input: EditInput| {
                let (authoring, host) = (edit_authoring.clone(), edit_host.clone());
                async move {
                    let actor = call.caller()?.principal().clone();
                    let (plan, service, document) = located(
                        &authoring,
                        &*host,
                        call.caller()?,
                        &input.entity,
                        &input.id,
                        &input.store,
                    )?;
                    let scope = input.scope();
                    let edited = service.edit(
                        plan,
                        CollaborationDocumentEdit {
                            document,
                            operation_id: input.operation_id,
                            edited: input.document,
                            etag: input.etag,
                            actor,
                            intent: input.intent,
                        },
                        |candidate| host.validate(&scope, candidate).map_err(EditFailure::Invalid),
                    )?;
                    Ok(Edited::from(edited))
                }
            },
        )
        .refusal(VALIDATION_FAILED.0, VALIDATION_FAILED.1),
    )?;
    visit.operation(
        declared(
            EDIT_TEXT,
            "Replaces the text one text field of a collaborative document held at the frontier it was read at. Edits made since merge with it.",
            Effect::Mutation,
            DOCUMENTS_WRITE,
            move |call: Call, input: EditTextInput| {
                let (authoring, host) = (text_authoring.clone(), text_host.clone());
                async move {
                    let actor = call.caller()?.principal().clone();
                    let (plan, service, document) = located(
                        &authoring,
                        &*host,
                        call.caller()?,
                        &input.entity,
                        &input.id,
                        &input.store,
                    )?;
                    let scope = input.scope();
                    let edited = service.edit_text(
                        plan,
                        CollaborationTextEdit {
                            document,
                            operation_id: input.operation_id,
                            field_path: input.field_path,
                            identities: input.identities.into_iter().collect::<HashMap<_, _>>(),
                            frontier_base64: input.frontier_base64,
                            read: input.read,
                            replacement: input.replacement,
                            actor,
                            intent: input.intent,
                        },
                        |candidate| host.validate(&scope, candidate).map_err(EditFailure::Invalid),
                    )?;
                    Ok(Edited::from(edited))
                }
            },
        )
        // A retry is recognised while the store retains its operation; one
        // made after is prepared again at its frontier and merges with the
        // first.
        .idempotent(false)
        .refusal(VALIDATION_FAILED.0, VALIDATION_FAILED.1),
    )?;
    visit.operation(
        declared(
            DELETE,
            "Deletes a collaborative document. The store keeps its accepted state, which a reversal of the deletion's change restores.",
            Effect::Mutation,
            DOCUMENTS_WRITE,
            move |call: Call, input: DeleteInput| {
                let (authoring, host) = (delete_authoring.clone(), delete_host.clone());
                async move {
                    let actor = call.caller()?.principal().clone();
                    let (_, service, document) = located(
                        &authoring,
                        &*host,
                        call.caller()?,
                        &input.entity,
                        &input.id,
                        &input.store,
                    )?;
                    host.validate_deletion(&input.scope())
                        .map_err(refusals::invalid)?;
                    let deleted = service
                        .delete_document(CollaborationDocumentDeletion {
                            document: document.clone(),
                            operation_id: input.operation_id,
                            actor,
                            intent: input.intent,
                        })
                        .map_err(refusals::store)?
                        .ok_or_else(|| absent(&document))?;
                    Ok(Deleted::from(deleted))
                }
            },
        )
        .refusal(VALIDATION_FAILED.0, VALIDATION_FAILED.1),
    )?;
    Ok(())
}

/// The plan of `entity` and the store that keeps its documents, chosen by
/// `store`, the store parameters the entity declares, which `host` readies
/// for `caller`.
fn store(
    authoring: &AuthoringStates,
    host: &dyn OperationsHost,
    caller: &Caller,
    entity: &str,
    store: &BTreeMap<String, String>,
) -> Result<
    (
        &'static GeneratedCollaborationEntitySpec,
        CollaborationService,
    ),
    Refusal,
> {
    let plan = authoring.entity(entity).ok_or_else(|| {
        refusals::not_found(
            format!("No collaborative entity is named \"{entity}\"."),
            json!({ "entity": entity }),
        )
    })?;
    let declared: BTreeSet<&str> = plan.authoring_store_params.iter().copied().collect();
    if store.keys().map(String::as_str).collect::<BTreeSet<_>>() != declared {
        return Err(refusals::invalid_params(
            format!("{entity}'s store is chosen by {declared:?}."),
            json!({ "entity": entity, "store_params": declared }),
        ));
    }
    let params: Map<String, Value> = store
        .iter()
        .map(|(name, value)| (name.clone(), Value::String(value.clone())))
        .collect();
    let absent = || {
        refusals::not_found(
            format!("No store keeps {entity} documents with these store parameters."),
            json!({ "entity": entity }),
        )
    };
    let name = authoring
        .route(entity, &Value::Object(params))
        .ok_or_else(absent)?;
    host.ready_store(caller, &name)
        .map_err(refusals::unavailable)?;
    let service = authoring.stores().store(&name).ok_or_else(absent)?;
    Ok((plan, service))
}

/// The plan of `entity`, the store that keeps its document `id`, and the
/// document.
pub(crate) fn located(
    authoring: &AuthoringStates,
    host: &dyn OperationsHost,
    caller: &Caller,
    entity: &str,
    id: &str,
    store_params: &BTreeMap<String, String>,
) -> Result<
    (
        &'static GeneratedCollaborationEntitySpec,
        CollaborationService,
        CollaborationDocumentId,
    ),
    Refusal,
> {
    let (plan, service) = store(authoring, host, caller, entity, store_params)?;
    let document = CollaborationDocumentId::new(plan.name, id);
    if plan.authoring_document.is_some_and(|only| only != id) {
        return Err(absent(&document));
    }
    Ok((plan, service, document))
}

/// Refuses the creation of a document `id` of `plan`'s entity when the
/// entity has one document and `id` does not name that document.
fn creatable(plan: &GeneratedCollaborationEntitySpec, id: &str) -> Result<(), Refusal> {
    match plan.authoring_document {
        Some(only) if only != id => Err(refusals::invalid_params(
            format!("{} has one document, \"{only}\".", plan.name),
            json!({ "entity": plan.name, "id": only }),
        )),
        _ => Ok(()),
    }
}

/// The refusal of a document no store keeps.
fn absent(document: &CollaborationDocumentId) -> Refusal {
    let mut refusal = Refusal::new(
        "collaboration_document_not_found",
        Category::NotFound,
        format!(
            "No collaborative {} document exists for \"{}\".",
            document.entity, document.resource_id
        ),
    );
    refusal.details = Some(json!({
        "entity": document.entity,
        "resource_id": document.resource_id,
    }));
    refusal
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The plan of an entity whose one document is `document`, or of an
    /// entity whose documents are named by their ids.
    const fn plan(document: Option<&'static str>) -> GeneratedCollaborationEntitySpec {
        GeneratedCollaborationEntitySpec {
            name: "Catalogue",
            id_field: "catalogue_id",
            schema_version: 1,
            authoring_projection: "catalogue.authoringState",
            authoring_document: document,
            authoring_store_params: &[],
            import_mutation: "catalogue.importUpdate",
            root_container: "catalogue",
            fields: &[],
        }
    }

    #[test]
    fn an_entity_with_one_document_is_created_under_that_document_s_id_alone() {
        let catalogue = plan(Some("catalogue"));

        let refused = creatable(&catalogue, "shelf").expect_err("refused");

        assert_eq!(refused.code, "invalid_params");
        assert_eq!(refused.category, Category::InvalidInput);
        assert!(creatable(&catalogue, "catalogue").is_ok());
    }

    #[test]
    fn an_entity_whose_documents_are_named_by_their_ids_is_created_under_any_id() {
        let catalogue = plan(None);

        assert!(creatable(&catalogue, "shelf").is_ok());
        assert!(creatable(&catalogue, "catalogue").is_ok());
    }
}
