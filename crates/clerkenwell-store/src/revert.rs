//! A principal's reversal of a change the store journalled.
//!
//! The reversal of an edit takes back, in the document as the store holds
//! it, what the edit changed, and is imported as a change by the principal.
//! A member changed since the edit is judged by its conflict policy. The
//! reversal of a creation deletes the document, and the reversal of a
//! deletion restores the document as the deletion removed it.

use super::*;

/// A principal's reversal of a change the store journalled.
#[derive(Debug, Clone)]
pub struct CollaborationRevert {
    /// The change to reverse.
    pub change: ChangeCursor,
    /// Names the reversal: a retry under it is answered with the change the
    /// reversal was journalled as, while the change's document retains the
    /// operation.
    pub operation_id: String,
    pub actor: Principal,
    /// Why the principal reverses the change.
    pub intent: Option<String>,
}

/// The refusal of a reversal of `change`, which `reason` says the store
/// cannot make.
fn irreversible(change: &ChangeCursor, reason: &str) -> StoreError {
    StoreError::conflict(format!(
        "The change to {} \"{}\" cannot be reversed: {reason}.",
        change.entity, change.resource_id
    ))
    .with_data(serde_json::json!({
        "code": "collaboration_change_irreversible",
        "entity": change.entity,
        "resource_id": change.resource_id,
        "incarnation": change.incarnation,
        "generation": change.generation,
    }))
}

impl CollaborationService {
    /// Reverses the change `revert` names, as its actor, and returns the
    /// change the store journalled for the reversal: `None` when the document
    /// already stood as the reversal leaves it. A change is reversed while
    /// its document's history holds it. `validate` judges the document the
    /// reversal would leave, and `validate_deletion` the deletion of the
    /// document the reversal of a creation makes. A refusal is audited.
    ///
    /// Successive changes of one document are reversed newest first: the
    /// reversal of an older change judges a newer change of the same member
    /// as a change made since.
    pub fn revert<E: From<StoreError>>(
        &self,
        revert: CollaborationRevert,
        validate: impl Fn(&CollaborationCandidate<'_>) -> Result<(), E>,
        validate_deletion: impl Fn(&CollaborationDocumentId) -> Result<(), E>,
    ) -> Result<Option<ChangeCursor>, E> {
        let change = &revert.change;
        let document = CollaborationDocumentId::new(&change.entity, &change.resource_id);
        let plan = self
            .plans
            .iter()
            .find(|plan| plan.name == change.entity)
            .ok_or_else(|| not_stored(&document))?;
        let mut request = CollaborationImportRequest {
            document,
            schema_version: plan.schema_version,
            operation_id: revert.operation_id,
            exchange_mode: CollaborationExchangeMode::Incremental,
            base_frontier_base64: String::new(),
            update_base64: String::new(),
            fence: ImportFence::Frontier,
            actor: revert.actor,
            peer_nonces: Vec::new(),
            intent: revert.intent,
        };
        self.reverse_change(plan, &mut request, change, &validate, &validate_deletion)
            .map_err(|failure| self.refuse(&request, failure))
    }

    /// Reverses `change` as the operation `request` names, and fills
    /// `request` with the update of an edit's reversal.
    fn reverse_change<E: From<StoreError>>(
        &self,
        plan: &'static GeneratedCollaborationEntitySpec,
        request: &mut CollaborationImportRequest,
        change: &ChangeCursor,
        validate: &impl Fn(&CollaborationCandidate<'_>) -> Result<(), E>,
        validate_deletion: &impl Fn(&CollaborationDocumentId) -> Result<(), E>,
    ) -> Result<Option<ChangeCursor>, ImportFailure<E>> {
        if request.operation_id.trim().is_empty() {
            return Err(StoreError::invalid_request(
                "A reversal requires a stable non-empty operation_id.",
            )
            .with_data(serde_json::json!({
                "code": "invalid_collaboration_operation_id",
                "entity": change.entity,
                "resource_id": change.resource_id,
            }))
            .into());
        }
        let event = self.change(change)?;
        let frontiers = (
            event.data.frontier_before.as_deref(),
            event.data.frontier_after.as_deref(),
        );
        match (event.kind, frontiers) {
            (ChangeKind::Deleted, (Some(removed), _)) => {
                self.restore(plan, request, change, removed, validate)
            }
            (ChangeKind::Committed, (Some(before), Some(after))) => {
                if self
                    .prepare_reversal(plan, request, change, (before, after))?
                    .is_none()
                {
                    return Ok(None);
                }
                let reversed =
                    self.import_internal(plan, request, Retried::ByPrincipal, None, validate)?;
                Ok(reversed.change)
            }
            // The first commit of a history made its document. A migration
            // opens a history at a later generation.
            (ChangeKind::Committed, (None, Some(made))) if event.generation == Some(1) => {
                self.unmake(plan, request, change, made, validate_deletion)
            }
            _ => Err(irreversible(
                change,
                "the journal does not hold the document before and after the change",
            )
            .into()),
        }
    }

    /// Fills `request` with the reversal of the edit `change` names, which
    /// found the document at `before` and left it at `after`, written at the
    /// frontier the store holds the document at: `None` when the reversal
    /// changes nothing. A reversal the document retains as `request`'s
    /// operation is not prepared again.
    fn prepare_reversal(
        &self,
        plan: &'static GeneratedCollaborationEntitySpec,
        request: &mut CollaborationImportRequest,
        change: &ChangeCursor,
        (before, after): (&str, &str),
    ) -> StoreResult<Option<()>> {
        let resident = self
            .read_envelope(&request.document)?
            .ok_or_else(|| not_stored(&request.document))?;
        let block = self.allocate_peers(&request.actor, &request.document);
        request.peer_nonces = vec![block.nonce];
        let replica = Self::replica(plan, &request.document, &resident)?;
        request.base_frontier_base64 = replica.accepted_frontier_base64();
        if let Some(retained) = retained_update(&resident, &request.operation_id) {
            request.update_base64 = retained;
            return Ok(Some(()));
        }
        let prepared = replica
            .prepare_reversal(before, after, request.actor.kind, block.base)
            .map_err(|error| match error {
                CollaborationReplicaError::UnknownFrontier => {
                    irreversible(change, "the document's history no longer holds the change")
                }
                error => replica_error(&request.document, error),
            })?;
        if !prepared.conflicts.is_empty() {
            return Err(StoreError::conflict(format!(
                "The reversal of the {} edit by {} conflicts with the policy of: {}.",
                request.document.entity,
                request.actor.id,
                prepared.conflicts.join(", ")
            ))
            .with_data(serde_json::json!({
                "code": "conflict",
                "conflict_kind": "collaboration_policy",
                "entity": request.document.entity,
                "resource_id": request.document.resource_id,
                "conflict_paths": prepared.conflicts,
            })));
        }
        Ok(prepared.update_base64.map(|update| {
            request.update_base64 = update;
        }))
    }

    /// Deletes the document the creation `change` names made, which left it
    /// at the frontier `made`, as `request`'s operation, once
    /// `validate_deletion` accepts the deletion.
    fn unmake<E>(
        &self,
        plan: &'static GeneratedCollaborationEntitySpec,
        request: &CollaborationImportRequest,
        change: &ChangeCursor,
        made: &str,
        validate_deletion: &impl Fn(&CollaborationDocumentId) -> Result<(), E>,
    ) -> Result<Option<ChangeCursor>, ImportFailure<E>> {
        let document = &request.document;
        let source = self.storage.source(document);
        while let Some(stored) = self.storage.read(&source)? {
            if let Some(head) = self.deleted_head(&source, &stored.bytes)? {
                // A retry is answered with the deletion the first reversal
                // was journalled as.
                let retried = head.event.data.operation_id.as_ref() == Some(&request.operation_id)
                    && head.event.actorid == request.actor.id;
                return Ok(head.event.cursor().filter(|_| retried));
            }
            let envelope = parse_envelope(Some(document), &source, &stored.bytes)?;
            let held = load_authoring_document(plan, document, &envelope)?
                .require_frontier_base64(made)
                .is_ok();
            if !held {
                return Err(irreversible(
                    change,
                    "the document's history no longer holds the change",
                )
                .into());
            }
            validate_deletion(document).map_err(ImportFailure::Invalid)?;
            let deletion = Deletion {
                actor: &request.actor,
                operation_id: Some(request.operation_id.clone()),
                intent: request.intent.clone(),
            };
            if let Some(deleted) = self.delete_stored(document, &stored, deletion)? {
                return Ok(deleted.change);
            }
        }
        Ok(None)
    }

    /// Restores the document the deletion `change` names removed at the
    /// frontier `removed_at`, as `request`'s operation: a document of a new
    /// incarnation whose history is the one the deletion removed.
    fn restore<E: From<StoreError>>(
        &self,
        plan: &'static GeneratedCollaborationEntitySpec,
        request: &CollaborationImportRequest,
        change: &ChangeCursor,
        removed_at: &str,
        validate: &impl Fn(&CollaborationCandidate<'_>) -> Result<(), E>,
    ) -> Result<Option<ChangeCursor>, ImportFailure<E>> {
        let document = &request.document;
        let source = self.storage.source(document);
        for attempt in 0..self.policy.attempts.get() {
            if attempt > 0 {
                self.pause_before_attempt(attempt);
            }
            let stored = self.storage.read(&source)?;
            let deleted = match &stored {
                Some(stored) => self.deleted(&source, &stored.bytes)?,
                None => None,
            };
            let Some((stored, (head, removed))) = stored.zip(deleted) else {
                return Ok(self.restored(plan, request, change, removed_at)?);
            };
            if head.event.cursor().as_ref() != Some(change) {
                return Err(irreversible(change, "the document was deleted again since").into());
            }
            let Some(removed) = removed else {
                return Err(
                    irreversible(change, "the deletion kept nothing of the document").into(),
                );
            };
            let checkpoint = removed.checkpoint_update(document)?;
            let replica = CollaborationReplica::from_versioned_update_base64(
                plan,
                removed.schema_version,
                &removed.checkpoint_update_base64,
            )
            .map_err(|error| replica_error(document, error))?;
            require_creatable(&replica, request, false)?;
            let materialized = replica
                .materialized_document(&collaboration_etag(&checkpoint))
                .map_err(|error| replica_error(document, error))?;
            validate(&CollaborationCandidate {
                document: &materialized,
                accepted: None,
            })
            .map_err(ImportFailure::Invalid)?;
            let outcome = self.commit(
                None,
                CollaborationCommit {
                    accepter: None,
                    document: document.clone(),
                    incarnation: None,
                    schema_version: removed.schema_version,
                    operation_id: request.operation_id.clone(),
                    actor: request.actor.clone(),
                    intent: request.intent.clone(),
                    peers: Vec::new(),
                    imported_update: checkpoint.clone(),
                    has_new_operations: true,
                    accepted_update: checkpoint,
                    frontier_before: None,
                    frontier_after: Some(replica.accepted_frontier_base64()),
                    restores: Some(Restoration {
                        over: stored.version,
                        peers: removed.peers,
                    }),
                },
                plan,
                &materialized,
            )?;
            if let CollaborationCommitOutcome::Accepted(restored) = outcome {
                let head = restored.envelope.history.as_ref();
                return Ok(head.and_then(|node| node.event.cursor()));
            }
        }
        Err(self.contended(document).into())
    }

    /// What became of a restoration of the document the deletion `change`
    /// names removed at `removed_at`, where the store holds no tombstone of
    /// the document: the change a first restoration under `request`'s
    /// operation was journalled as, or `None` when another restored the
    /// document.
    fn restored(
        &self,
        plan: &'static GeneratedCollaborationEntitySpec,
        request: &CollaborationImportRequest,
        change: &ChangeCursor,
        removed_at: &str,
    ) -> StoreResult<Option<ChangeCursor>> {
        let document = &request.document;
        let another = || irreversible(change, "the store holds another document under its id");
        let resident = self.read_envelope(document)?.ok_or_else(another)?;
        let retried = resident
            .envelope
            .retained_operations
            .iter()
            .any(|retained| {
                made_its_document(retained)
                    && retained.operation_id == request.operation_id
                    && retained.actor == request.actor
            });
        if retried {
            return self.change_of_operation(document, &resident.envelope, &request.operation_id);
        }
        Self::replica(plan, document, &resident)?
            .require_frontier_base64(removed_at)
            .map(|()| None)
            .map_err(|_| another())
    }
}
