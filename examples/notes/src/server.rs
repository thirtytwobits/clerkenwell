//! The notes definition served over the projection protocol.
//!
//! A client creates notes, subscribes to a note's authoring state and sends
//! the operations its replica recorded. The session delivers every note's
//! authoring state from the store, and every subscriber to a note takes its
//! new authoring state when any client's operations are accepted.
//! The same store announcements refresh the title and status rows in `notes.list`.

use std::num::NonZeroUsize;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use axum::http::request::Parts;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use clerkenwell_axum::RpcFailure;
use clerkenwell_doc::CollaborationReplica;
use clerkenwell_events::{ActorKind, Principal};
use clerkenwell_schema::CollaborationExchangeMode;
use clerkenwell_session::transport::ProjectionErrorCode;
use clerkenwell_session::{
    announce_store_changes, AnnouncementFeed, AuthoringStates, Held, ModificationCounter, Modified,
    NumberedSnapshot, ProjectionFailure, ProjectionHost, ProjectionRefusal, ProjectionRegistry,
    ProjectionSubscription,
};
use clerkenwell_store::{
    CollaborationDocumentId, CollaborationImportRequest, CollaborationService, CollaborationStores,
    ImportFence, StoreError,
};
use serde::de::DeserializeOwned;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::model::{
    CollaborationImportFence, NoteCreateParams, NoteDeleteParams, NoteDeleteResult,
    NoteMutationResult, NoteSummary, NotesListParams, NotesListPatch, NotesListPatchKind,
    NotesListSnapshot, ProjectionTransportCommandResult, ProjectionTransportMutationResult,
    ProjectionTransportPatch, ProjectionTransportSnapshot, ReplicaUpdateParams,
    ReplicaUpdateResult, GENERATED_COLLABORATION_SPECS, GENERATED_COMMAND_SPECS,
    GENERATED_ENTITY_AUTHORING_SPECS, GENERATED_MUTATION_SPECS, GENERATED_PROJECTION_SPECS,
    NAMESPACE, NOTES_LIST_PROJECTION, NOTE_CREATE_MUTATION, NOTE_DELETE_COMMAND, NOTE_ENTITY,
    NOTE_IMPORT_UPDATE_MUTATION,
};
use crate::storage::MemoryStorage;
use crate::{peer_key, validate, COMMIT_POLICY, NOTE};

/// Mutations, or changes to notes, a connection of the example's server may
/// fall behind before it resynchronises.
pub const PUBLICATION_WINDOW: NonZeroUsize = match NonZeroUsize::new(256) {
    Some(window) => window,
    None => panic!("the publication window is non-zero"),
};

/// Commands the example's server runs at once.
pub const COMMAND_LIMIT: NonZeroUsize = match NonZeroUsize::new(16) {
    Some(limit) => limit,
    None => panic!("the command limit is non-zero"),
};

/// The store that keeps every note.
pub const NOTES_STORE: &str = "notes";

static REGISTRY: ProjectionRegistry = ProjectionRegistry::new(
    NAMESPACE,
    GENERATED_PROJECTION_SPECS,
    GENERATED_MUTATION_SPECS,
    GENERATED_COMMAND_SPECS,
    GENERATED_ENTITY_AUTHORING_SPECS,
);

/// Notes kept in a store, served to every connection.
pub struct NotesServer {
    service: CollaborationService,
    authoring: AuthoringStates,
    modifications: Arc<ModificationCounter>,
    announcements: Arc<AnnouncementFeed<()>>,
    created: AtomicU64,
}

impl Default for NotesServer {
    /// Notes kept in a new store.
    fn default() -> Self {
        let stores =
            CollaborationStores::new(GENERATED_COLLABORATION_SPECS, COMMIT_POLICY, peer_key());
        let service = stores
            .register(NOTES_STORE, MemoryStorage::default())
            .expect("a new set holds no other store");
        let modifications = Arc::new(ModificationCounter::default());
        let announcements = Arc::new(AnnouncementFeed::default());
        announce_store_changes(
            stores.changes(),
            &[NOTE_ENTITY],
            modifications.clone(),
            announcements.clone(),
            |_| Some(()),
        );
        Self {
            service,
            authoring: AuthoringStates::new(stores, GENERATED_COLLABORATION_SPECS, |_, _| {
                Some(NOTES_STORE.to_owned())
            }),
            modifications,
            announcements,
            created: AtomicU64::new(1),
        }
    }
}

impl NotesServer {
    /// The store every note is kept in.
    pub fn service(&self) -> &CollaborationService {
        &self.service
    }

    /// The visible fields of each stored note, in resource ID order.
    fn list(&self) -> Result<Vec<NoteSummary>, RpcFailure> {
        let mut notes = Vec::new();
        for summary in self.service.summaries(NOTE.name).map_err(refused)? {
            if let Some(read) = self
                .service
                .read_document(NOTE, &summary.document)
                .map_err(refused)?
            {
                let row = json!({
                    "note_id": summary.document.resource_id,
                    "title": read.document["title"],
                    "status": read.document["status"]
                });
                notes.push(serde_json::from_value(row).map_err(|err| {
                    refused(StoreError::internal(format!(
                        "Invalid stored note summary: {err}"
                    )))
                })?);
            }
        }
        Ok(notes)
    }

    /// Creates a note `principal` titles, written under a block of peers
    /// allocated to it.
    fn create(
        &self,
        principal: &Principal,
        params: NoteCreateParams,
    ) -> Result<NoteMutationResult, RpcFailure> {
        let note_id = format!("note-{}", self.created.fetch_add(1, Ordering::Relaxed));
        let document = note(&note_id);
        let seed = json!({ "title": params.title, "body": "", "status": "draft" });
        let block = self.service.allocate_peers(principal, &document);
        let created = CollaborationReplica::from_document(NOTE, &seed, block.base)
            .and_then(|replica| replica.export_update_base64())
            .map_err(|error| {
                RpcFailure::new(ProjectionErrorCode::InvalidParams, error.to_string(), None)
            })?;
        let imported = self
            .service
            .import(
                NOTE,
                CollaborationImportRequest {
                    document,
                    schema_version: NOTE.schema_version,
                    operation_id: format!("create-{note_id}"),
                    exchange_mode: CollaborationExchangeMode::Bootstrap,
                    base_frontier_base64: String::new(),
                    update_base64: created,
                    fence: ImportFence::Frontier,
                    actor: principal.clone(),
                    peer_nonces: vec![block.nonce],
                    intent: None,
                },
                validate,
            )
            .map_err(refused)?;
        Ok(NoteMutationResult {
            note_id,
            etag: imported.etag,
        })
    }

    /// Commits `principal`'s operations: a new note, or edits to one.
    fn import(
        &self,
        principal: &Principal,
        params: ReplicaUpdateParams,
    ) -> Result<ReplicaUpdateResult, RpcFailure> {
        let base_frontier_base64 = match params.exchange_mode {
            CollaborationExchangeMode::Bootstrap => String::new(),
            CollaborationExchangeMode::Incremental => {
                params.base_frontier_base64.ok_or_else(|| {
                    RpcFailure::new(
                        ProjectionErrorCode::InvalidParams,
                        "An incremental update names the frontier it extends.",
                        None,
                    )
                })?
            }
        };
        let schema_version = u32::try_from(params.collaboration_schema_version).map_err(|_| {
            RpcFailure::new(
                ProjectionErrorCode::InvalidParams,
                "The collaboration schema version must fit in a u32.",
                None,
            )
        })?;
        let fence = match params.fence {
            CollaborationImportFence::Frontier {} => ImportFence::Frontier,
            CollaborationImportFence::Etag { expected_etag } => ImportFence::Etag(expected_etag),
        };
        let imported = self
            .service
            .import(
                NOTE,
                CollaborationImportRequest {
                    document: note(&params.note_id),
                    schema_version,
                    operation_id: params.operation_id,
                    exchange_mode: params.exchange_mode,
                    base_frontier_base64,
                    update_base64: params.update_base64,
                    fence,
                    actor: principal.clone(),
                    peer_nonces: params.peer_nonces,
                    intent: params.intent,
                },
                validate,
            )
            .map_err(refused)?;
        Ok(ReplicaUpdateResult {
            note_id: params.note_id,
            operation_id: imported.operation_id,
            duplicate: imported.duplicate,
            collaboration_schema_version: imported.schema_version.into(),
            etag: imported.etag,
            accepted_frontier_base64: imported.accepted_frontier_base64,
            missing_update_base64: imported.missing_update_base64,
        })
    }
}

impl ProjectionHost for NotesServer {
    type Snapshot = ProjectionTransportSnapshot;
    type Patch = ProjectionTransportPatch;
    type Delivery = String;
    type MutationResult = ProjectionTransportMutationResult;
    type CommandResult = ProjectionTransportCommandResult;
    type Announcement = ();
    type Failure = RpcFailure;

    fn registry(&self) -> &ProjectionRegistry {
        &REGISTRY
    }

    fn history_store(
        &self,
        _principal: &Principal,
        request: &clerkenwell_session::history::WatchRequest,
    ) -> Option<CollaborationService> {
        (request.entity == NOTE_ENTITY && request.store.is_empty()).then(|| self.service.clone())
    }

    fn proposal_store(
        &self,
        _principal: &Principal,
        target: &clerkenwell_session::proposals::ProposalTarget,
        _access: clerkenwell_session::proposals::ProposalAccess,
    ) -> Option<CollaborationService> {
        (target.entity == NOTE_ENTITY && target.store.is_empty()).then(|| self.service.clone())
    }

    fn validate_proposal(&self, _entity: &str, candidate: &Value) -> Result<(), ProjectionRefusal> {
        validate(candidate).map_err(ProjectionRefusal::from)
    }

    fn authoring_states(&self) -> Option<&AuthoringStates> {
        Some(&self.authoring)
    }

    fn modifications(&self) -> &ModificationCounter {
        &self.modifications
    }

    fn announcements(&self) -> Option<&AnnouncementFeed<()>> {
        Some(&self.announcements)
    }

    async fn snapshot(
        &self,
        projection: &str,
        params: &Value,
        _held: Option<&String>,
    ) -> Result<NumberedSnapshot<ProjectionTransportSnapshot>, RpcFailure> {
        if projection == NOTES_LIST_PROJECTION {
            let _: NotesListParams = decode(params.clone())?;
            // Read the boundary first. A commit during the list read can still refresh the subscription.
            let through = self.modifications.last();
            return Ok(NumberedSnapshot {
                snapshot: ProjectionTransportSnapshot::NotesList(NotesListSnapshot {
                    notes: self.list()?,
                }),
                through,
            });
        }
        Err(RpcFailure::new(
            ProjectionErrorCode::UnsupportedProjection,
            format!("The notes server does not serve \"{projection}\"."),
            None,
        ))
    }

    fn delivered(&self, snapshot: &ProjectionTransportSnapshot) -> Option<String> {
        match snapshot {
            ProjectionTransportSnapshot::NotesList(list) => Some(list_token(&list.notes)),
            ProjectionTransportSnapshot::NotesAuthoringState(_) => None,
        }
    }

    fn delivered_by_patch(&self, patch: &ProjectionTransportPatch) -> Option<String> {
        match patch {
            ProjectionTransportPatch::NotesList(list) => Some(list_token(&list.notes)),
            ProjectionTransportPatch::NotesAuthoringState(_) => None,
        }
    }

    async fn mutate(
        &self,
        principal: &Principal,
        mutation: &str,
        params: Value,
    ) -> Result<Modified<ProjectionTransportMutationResult>, RpcFailure> {
        let result = match mutation {
            NOTE_CREATE_MUTATION => self
                .create(principal, decode(params)?)
                .map(ProjectionTransportMutationResult::NoteCreate),
            NOTE_IMPORT_UPDATE_MUTATION => self
                .import(principal, decode(params)?)
                .map(ProjectionTransportMutationResult::NoteImportUpdate),
            other => Err(RpcFailure::new(
                ProjectionErrorCode::UnsupportedMutation,
                format!("The notes server does not run \"{other}\"."),
                None,
            )),
        }?;
        Ok(Modified {
            result,
            modification: None,
        })
    }

    async fn mutation_patch(
        &self,
        _mutation: &str,
        _result: &ProjectionTransportMutationResult,
        _subscription: &ProjectionSubscription<Held<String>>,
    ) -> Option<ProjectionTransportPatch> {
        None
    }

    async fn command(
        &self,
        principal: &Principal,
        command: &str,
        params: Value,
    ) -> Result<Modified<ProjectionTransportCommandResult>, RpcFailure> {
        if command == NOTE_DELETE_COMMAND {
            let params: NoteDeleteParams = decode(params)?;
            let deleted = self
                .service
                .delete(principal, &note(&params.note_id))
                .map_err(refused)?
                .is_some();
            return Ok(Modified {
                result: ProjectionTransportCommandResult::NoteDelete(NoteDeleteResult { deleted }),
                modification: None,
            });
        }
        Err(RpcFailure::new(
            ProjectionErrorCode::UnsupportedCommand,
            format!("The notes server does not run \"{command}\"."),
            None,
        ))
    }

    async fn command_patch(
        &self,
        _command: &str,
        _result: &ProjectionTransportCommandResult,
        _subscription: &ProjectionSubscription<Held<String>>,
    ) -> Option<ProjectionTransportPatch> {
        None
    }

    async fn announcement_patch(
        &self,
        _announcement: &(),
        subscription: &ProjectionSubscription<Held<String>>,
    ) -> Option<ProjectionTransportPatch> {
        let notes = match self.list() {
            Ok(notes) => notes,
            Err(error) => {
                eprintln!("Cannot refresh notes.list: {}", error.describe().message);
                return None;
            }
        };
        if subscription.delivered == Some(Held::Host(list_token(&notes))) {
            return None;
        }
        Some(ProjectionTransportPatch::NotesList(NotesListPatch {
            kind: NotesListPatchKind::Reset,
            notes,
        }))
    }
}

/// A token for the ordered rows the client materialised, valid across connections.
fn list_token(notes: &[NoteSummary]) -> String {
    let bytes = serde_json::to_vec(notes).expect("note summaries serialise to JSON");
    URL_SAFE_NO_PAD.encode(Sha256::digest(bytes))
}

/// The principal an upgrade request to the example's server names in its
/// `writer` query parameter, as a person. The example trusts the name a
/// client gives; an application authenticates its connections.
pub fn writer_named_in(parts: &Parts) -> Option<Principal> {
    parts
        .uri
        .query()?
        .split('&')
        .find_map(|pair| pair.strip_prefix("writer="))
        .filter(|writer| !writer.is_empty())
        .map(|writer| Principal::new(writer, ActorKind::Human))
}

fn note(note_id: &str) -> CollaborationDocumentId {
    CollaborationDocumentId::new(NOTE.name, note_id)
}

fn decode<T: DeserializeOwned>(params: Value) -> Result<T, RpcFailure> {
    serde_json::from_value(params).map_err(|error| {
        RpcFailure::new(ProjectionErrorCode::InvalidParams, error.to_string(), None)
    })
}

fn refused(error: StoreError) -> RpcFailure {
    RpcFailure::refused(ProjectionRefusal::from(error))
}
