//! Document branches and the decisions committed with them.
use super::*;
use schemars::JsonSchema;
use std::sync::PoisonError;

#[derive(Debug, Clone, Copy, Default, Eq, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ProposalPolicy {
    Direct,
    #[default]
    WhenHumanPresent,
    AgentsMustPropose,
}

impl ProposalPolicy {
    pub(crate) fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

#[derive(Debug, Default)]
pub(super) struct Presence {
    humans: HashMap<CollaborationDocumentId, usize>,
}

impl Presence {
    pub(super) fn check_direct(
        &self,
        doc: &CollaborationDocumentId,
        actor: &Principal,
        policy: ProposalPolicy,
    ) -> StoreResult<()> {
        if actor.kind == ActorKind::Agent {
            let required = match policy {
                ProposalPolicy::Direct => false,
                ProposalPolicy::AgentsMustPropose => true,
                ProposalPolicy::WhenHumanPresent => self.humans.contains_key(doc),
            };
            if required {
                return Err(conflict(
                    "proposal_required",
                    "This document requires the agent to propose its edit.",
                ));
            }
        }
        Ok(())
    }
}

/// Keeps a human present on a document until its subscription ends.
#[derive(Debug)]
pub struct DocumentPresence {
    registry: Arc<RwLock<Presence>>,
    document: CollaborationDocumentId,
}

impl Drop for DocumentPresence {
    fn drop(&mut self) {
        let mut registry = self
            .registry
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(count) = registry.humans.get_mut(&self.document) {
            *count -= 1;
            if *count == 0 {
                registry.humans.remove(&self.document);
            }
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ProposalDraft {
    pub base_frontier_base64: String,
    /// The edited document as the proposer saw it at the base frontier.
    pub edited: Value,
    pub intent: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum ProposalStatus {
    Open,
    Accepted { by: Principal, generation: u64 },
    Rejected { by: Principal, reason: String },
    Withdrawn { by: Principal },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Proposal {
    pub id: String,
    pub document: CollaborationDocumentId,
    pub proposer: Principal,
    pub base_frontier_base64: String,
    pub update_base64: String,
    pub intent: Option<String>,
    pub status: ProposalStatus,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct StoredProposal {
    pub(super) record: Proposal,
    pub(super) peer: u64,
    digest: String,
}

impl StoredProposal {
    fn checksum(record: &Proposal, peer: u64) -> StoreResult<String> {
        let bytes =
            serde_json::to_vec(&(record, peer)).map_err(|e| StoreError::internal(e.to_string()))?;
        Ok(sha256_hex(&bytes))
    }

    fn new(record: Proposal, peer: u64) -> StoreResult<Self> {
        Ok(Self {
            digest: Self::checksum(&record, peer)?,
            record,
            peer,
        })
    }

    pub(super) fn decide(&mut self, status: ProposalStatus) -> StoreResult<Proposal> {
        self.record.status = status;
        self.digest = Self::checksum(&self.record, self.peer)?;
        Ok(self.record.clone())
    }

    pub(super) fn verify(&self, id: &str, document: &CollaborationDocumentId) -> StoreResult<()> {
        if self.record.id != id
            || &self.record.document != document
            || self.digest != Self::checksum(&self.record, self.peer)?
        {
            return Err(corrupt_state(
                document,
                format!("proposal {id} failed integrity validation"),
            ));
        }
        Ok(())
    }
}

pub(super) fn fields_require_review(paths: Vec<String>) -> StoreError {
    StoreError::conflict("The changed fields require a proposal.").with_data(serde_json::json!({
        "code": "proposal_required", "conflict_paths": paths, "draft_retained": true
    }))
}

fn conflict(code: &str, message: &str) -> StoreError {
    StoreError::conflict(message).with_data(serde_json::json!({ "code": code }))
}

pub(super) fn missing(id: &str) -> StoreError {
    StoreError::not_found(format!("Proposal {id} does not exist."))
        .with_data(serde_json::json!({ "code": "proposal_not_found", "proposal_id": id }))
}

fn open<'a>(
    envelope: &'a DurableCollaborationEnvelope,
    id: &str,
) -> StoreResult<&'a StoredProposal> {
    let proposal = envelope.proposals.get(id).ok_or_else(|| missing(id))?;
    if proposal.record.status != ProposalStatus::Open {
        return Err(conflict(
            "proposal_closed",
            "The proposal has already been decided.",
        ));
    }
    Ok(proposal)
}

pub(super) fn require_acceptance(
    envelope: &DurableCollaborationEnvelope,
    id: &str,
    actor: &Principal,
) -> StoreResult<()> {
    if open(envelope, id)?.record.proposer == *actor {
        return Err(conflict(
            "proposal_self_acceptance",
            "Another principal must accept the proposal.",
        ));
    }
    Ok(())
}

impl CollaborationService {
    /// Set the durable policy for direct agent writes to this document.
    pub fn set_proposal_policy(
        &self,
        document: &CollaborationDocumentId,
        policy: ProposalPolicy,
    ) -> StoreResult<()> {
        let _admitted = self.admission.admit()?;
        self.update_proposals(document, |envelope| {
            envelope.proposal_policy = policy;
            Ok(())
        })
    }

    /// Count this principal's subscription for the lifetime of the returned guard.
    pub fn enter_document(
        &self,
        document: &CollaborationDocumentId,
        principal: &Principal,
    ) -> Option<DocumentPresence> {
        if principal.kind != ActorKind::Human {
            return None;
        }
        *self
            .presence
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .humans
            .entry(document.clone())
            .or_default() += 1;
        Some(DocumentPresence {
            registry: self.presence.clone(),
            document: document.clone(),
        })
    }

    fn proposal_resident(&self, doc: &CollaborationDocumentId) -> StoreResult<Arc<Resident>> {
        self.read_envelope(doc)?.ok_or_else(|| not_stored(doc))
    }

    pub fn proposal(&self, doc: &CollaborationDocumentId, id: &str) -> StoreResult<Proposal> {
        self.proposal_resident(doc)?
            .envelope
            .proposals
            .get(id)
            .map(|p| p.record.clone())
            .ok_or_else(|| missing(id))
    }

    pub fn proposals(&self, doc: &CollaborationDocumentId) -> StoreResult<Vec<Proposal>> {
        Ok(records(&self.proposal_resident(doc)?.envelope))
    }

    fn proposal_plan(
        &self,
        doc: &CollaborationDocumentId,
    ) -> StoreResult<&'static GeneratedCollaborationEntitySpec> {
        self.plans
            .iter()
            .find(|plan| plan.name == doc.entity)
            .ok_or_else(|| not_stored(doc))
    }

    /// Store the incremental operations prepared on the proposer's branch.
    /// The validator judges the document that accepting the proposal now
    /// would leave: the draft merged with every change accepted since the
    /// frontier it was written from.
    pub fn propose<E: From<StoreError>>(
        &self,
        doc: &CollaborationDocumentId,
        proposer: &Principal,
        draft: ProposalDraft,
        validate: impl Fn(&CollaborationCandidate<'_>) -> Result<(), E>,
    ) -> Result<Proposal, E> {
        let _admitted = self.admission.admit()?;
        let plan = self.proposal_plan(doc)?;
        let resident = self.proposal_resident(doc)?;
        let base = Self::replica(plan, doc, &resident)?;
        let block = self.allocate_peers(proposer, doc);
        let (update_base64, changed) = (|| {
            let mut branch = base.branch(&draft.base_frontier_base64, block.base)?;
            let before = branch.accepted_frontier_base64();
            branch.replace_document(&draft.edited)?;
            Ok((
                branch.export_incremental_update_base64(&draft.base_frontier_base64)?,
                branch.accepted_frontier_base64() != before,
            ))
        })()
        .map_err(|e| replica_error(doc, e))?;
        let mut merged = load_authoring_document(plan, doc, &resident.envelope)?;
        merged
            .adopt_versioned_update_base64(resident.envelope.schema_version, &update_base64)
            .map_err(|e| replica_error(doc, e))?;
        let candidate = merged
            .materialized_document(&resident.envelope.etag())
            .map_err(|e| replica_error(doc, e))?;
        let held = Self::materialized(plan, doc, &resident)?;
        validate(&CollaborationCandidate {
            document: &candidate,
            accepted: Some(&held),
        })?;
        if !changed {
            return Err(StoreError::invalid_request("The proposal contains no edit.").into());
        }
        let record = Proposal {
            id: Uuid::new_v4().to_string(),
            document: doc.clone(),
            proposer: proposer.clone(),
            base_frontier_base64: draft.base_frontier_base64,
            update_base64,
            intent: draft.intent,
            status: ProposalStatus::Open,
        };
        self.update_proposals(doc, |envelope| {
            if envelope.incarnation != resident.envelope.incarnation {
                return Err(conflict(
                    "proposal_base_changed",
                    "The document incarnation changed.",
                ));
            }
            envelope.proposals.insert(
                record.id.clone(),
                StoredProposal::new(record.clone(), block.base)?,
            );
            Ok(record.clone())
        })
        .map_err(E::from)
    }

    pub fn accept_proposal<E: From<StoreError>>(
        &self,
        doc: &CollaborationDocumentId,
        id: &str,
        accepter: &Principal,
        validate: impl Fn(&CollaborationCandidate<'_>) -> Result<(), E>,
    ) -> Result<Proposal, E> {
        let _admitted = self.admission.admit()?;
        let plan = self.proposal_plan(doc)?;
        let resident = self.proposal_resident(doc)?;
        require_acceptance(&resident.envelope, id, accepter)?;
        let stored = &resident.envelope.proposals[id];
        let mut record = stored.record.clone();
        let request = CollaborationImportRequest {
            document: doc.clone(),
            schema_version: resident.envelope.schema_version,
            operation_id: id.into(),
            exchange_mode: CollaborationExchangeMode::Incremental,
            base_frontier_base64: record.base_frontier_base64.clone(),
            update_base64: record.update_base64.clone(),
            fence: ImportFence::Frontier,
            actor: record.proposer.clone(),
            peer_nonces: Vec::new(),
            intent: record.intent.clone(),
        };
        let accepted = self
            .import_internal(plan, &request, Retried::ByUpdate, Some(accepter), validate)
            .map_err(|e| self.refuse(&request, e))?;
        record.status = ProposalStatus::Accepted {
            by: accepter.clone(),
            generation: accepted.generation,
        };
        Ok(record)
    }

    pub fn reject_proposal(
        &self,
        doc: &CollaborationDocumentId,
        id: &str,
        actor: &Principal,
        reason: String,
    ) -> StoreResult<Proposal> {
        let _admitted = self.admission.admit()?;
        if reason.trim().is_empty() {
            return Err(StoreError::invalid_request("Rejection requires a reason."));
        }
        self.update_proposals(doc, |envelope| {
            open(envelope, id)?;
            envelope
                .proposals
                .get_mut(id)
                .unwrap()
                .decide(ProposalStatus::Rejected {
                    by: actor.clone(),
                    reason: reason.clone(),
                })
        })
    }

    pub fn withdraw_proposal(
        &self,
        doc: &CollaborationDocumentId,
        id: &str,
        actor: &Principal,
    ) -> StoreResult<Proposal> {
        let _admitted = self.admission.admit()?;
        self.update_proposals(doc, |envelope| {
            if open(envelope, id)?.record.proposer != *actor {
                return Err(conflict(
                    "proposal_not_proposer",
                    "Only the proposer may withdraw a proposal.",
                ));
            }
            envelope
                .proposals
                .get_mut(id)
                .unwrap()
                .decide(ProposalStatus::Withdrawn { by: actor.clone() })
        })
    }

    fn update_proposals<T>(
        &self,
        doc: &CollaborationDocumentId,
        update: impl Fn(&mut DurableCollaborationEnvelope) -> StoreResult<T>,
    ) -> StoreResult<T> {
        for attempt in 0..self.policy.attempts.get() {
            if attempt > 0 {
                self.pause_before_attempt(attempt);
            }
            let resident = self.proposal_resident(doc)?;
            let mut envelope = resident.envelope.clone();
            let result = update(&mut envelope)?;
            if self
                .swap(doc, Some(&resident.version), &envelope, &[], &[])?
                .is_some()
            {
                self.journal_wake.send_replace(());
                return Ok(result);
            }
        }
        Err(conflict(
            "collaboration_commit_contended",
            "The document changed repeatedly while saving the proposal.",
        ))
    }

    pub fn watch_proposals(&self, doc: &CollaborationDocumentId) -> StoreResult<ProposalWatch> {
        let wake = self.journal_wake.subscribe();
        let resident = self.proposal_resident(doc)?;
        Ok(ProposalWatch {
            service: self.clone(),
            document: doc.clone(),
            incarnation: resident.envelope.incarnation.clone(),
            version: resident.version.clone(),
            wake,
            snapshot: records(&resident.envelope),
        })
    }
}

fn records(envelope: &DurableCollaborationEnvelope) -> Vec<Proposal> {
    envelope
        .proposals
        .values()
        .map(|p| p.record.clone())
        .collect()
}

/// The proposals projection of one document incarnation.
pub struct ProposalWatch {
    service: CollaborationService,
    document: CollaborationDocumentId,
    incarnation: String,
    version: String,
    wake: tokio::sync::watch::Receiver<()>,
    snapshot: Vec<Proposal>,
}

impl ProposalWatch {
    pub fn snapshot(&self) -> &[Proposal] {
        &self.snapshot
    }

    pub async fn next(&mut self) -> StoreResult<Option<&[Proposal]>> {
        loop {
            tokio::select! {
                _ = self.wake.changed() => {},
                _ = tokio::time::sleep(Duration::from_secs(1)) => {},
            }
            let service = self.service.clone();
            let doc = self.document.clone();
            let read = tokio::task::spawn_blocking(move || service.read_envelope(&doc))
                .await
                .map_err(|e| StoreError::internal(e.to_string()))??;
            let Some(read) = read.filter(|r| r.envelope.incarnation == self.incarnation) else {
                return Ok(None);
            };
            if self.version == read.version {
                continue;
            }
            self.version.clone_from(&read.version);
            if self
                .snapshot
                .iter()
                .ne(read.envelope.proposals.values().map(|p| &p.record))
            {
                self.snapshot = records(&read.envelope);
                return Ok(Some(&self.snapshot));
            }
        }
    }
}
