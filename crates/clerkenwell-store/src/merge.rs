//! A store compared with a copy of it in another storage, and the changes a
//! copy holds that the store lacks merged into the store.
//!
//! A copy is of the store under the store's own name, as
//! [`CollaborationService::copy_to`] keeps one. Until the two part, each
//! document's journal is one journal; after that each side journals its own
//! changes. Each writer writes under peers of its own, so the operations of
//! changes the two sides made apart merge as concurrent writers' do.
use super::*;
use history::{HistoryNode, Journals, Removed};

/// What a store, or a copy of it, holds of a document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HeldDocument {
    /// Nothing of the document.
    Absent,
    /// The document, in its incarnation `incarnation`.
    Live { incarnation: String },
    /// The deletion of the document's incarnation `incarnation`.
    Deleted { incarnation: String },
}

/// Which of a store and a copy of it holds changes to a document that the
/// other lacks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NewerChanges {
    /// The store holds changes the copy lacks.
    Store,
    /// The copy holds changes the store lacks.
    Copy,
    /// Each holds changes the other lacks.
    Both,
    /// Each holds every change of the other. The two journal the changes
    /// apart, or differ in their proposals or proposal policy.
    Neither,
    /// The two journals share no change: each side made the document apart.
    Unrelated,
}

/// How a document differs between a store and a copy of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DocumentDifference {
    /// The copy cannot give the document's envelope, or a journal block the
    /// envelope names, whole.
    Unreadable,
    /// What each side holds of the document, and which holds changes the
    /// other lacks.
    Held {
        store: HeldDocument,
        copy: HeldDocument,
        newer: NewerChanges,
    },
}

/// A document whose state differs between a store and a copy of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DifferingDocument {
    pub document: CollaborationDocumentId,
    pub difference: DocumentDifference,
}

/// A document a merge changed or added.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MergedDocument {
    pub document: CollaborationDocumentId,
    /// The newest change the store journals of the document after the
    /// merge. `None` when the merge took an envelope that keeps no journal.
    pub change: Option<ChangeCursor>,
}

/// Why a merge took nothing of a document the copy holds changes to.
#[derive(Debug)]
pub enum Unmerged<E> {
    /// The copy cannot give the document's envelope, a journal block the
    /// envelope names, or the operations of a change it journals, whole.
    Unreadable,
    /// The two journals share no change: each side made the document apart.
    Unrelated,
    /// The store and the copy hold the document in different incarnations.
    Incarnation,
    /// Each side deleted the document, or the store deleted it and keeps
    /// nothing of it to restore.
    Deleted,
    /// A change the copy holds conflicts with the policy of `paths`, and so
    /// does its reversal.
    Conflict { paths: Vec<String> },
    /// The application's validator refused the merged document.
    Invalid(E),
}

/// A document the copy holds changes to that a merge took nothing of.
#[derive(Debug)]
pub struct UnmergedDocument<E> {
    pub document: CollaborationDocumentId,
    pub reason: Unmerged<E>,
}

/// What a merge of a copy into a store wrote, and what it left.
#[derive(Debug)]
pub struct MergeReport<E> {
    /// Each document the merge changed or added, in the order it wrote them.
    pub merged: Vec<MergedDocument>,
    /// Each document the copy holds changes to that the merge took nothing
    /// of.
    pub unmerged: Vec<UnmergedDocument<E>>,
}

/// Why a document cannot be compared or merged: the store failed, or the
/// copy cannot give the document whole.
enum Fault {
    Store(StoreError),
    Copy,
}

impl From<StoreError> for Fault {
    fn from(error: StoreError) -> Self {
        Self::Store(error)
    }
}

/// What one side keeps of a document.
pub(super) enum State {
    Absent,
    Live(DurableCollaborationEnvelope),
    Deleted {
        head: HistoryNode,
        removed: Option<Removed>,
    },
}

impl State {
    /// What `journals` keeps of `document`, checked as the store checks what
    /// it reads.
    pub(super) fn read(
        journals: Journals<'_>,
        document: &CollaborationDocumentId,
        stored: Option<&StoredEnvelope>,
    ) -> StoreResult<Self> {
        let Some(stored) = stored else {
            return Ok(Self::Absent);
        };
        let source = journals.storage.source(document);
        if let Some((head, removed)) = journals.deleted(&source, &stored.bytes)? {
            let data = &head.event.data;
            if data.entity != document.entity || data.resource_id != document.resource_id {
                return Err(corrupt_state(
                    document,
                    "the tombstone names another document",
                ));
            }
            return Ok(Self::Deleted { head, removed });
        }
        let envelope = parse_envelope(Some(document), &source, &stored.bytes)?;
        validate_checkpoint(document, &envelope)?;
        if let Some(head) = &envelope.history {
            journals.validate_node(document, head)?;
            if head.event.kind == ChangeKind::Deleted
                || head.event.data.incarnation != envelope.incarnation
                || head.event.generation != Some(envelope.generation)
            {
                return Err(corrupt_state(
                    document,
                    "journal head disagrees with the accepted document",
                ));
            }
        }
        Ok(Self::Live(envelope))
    }

    pub(super) fn head(&self) -> Option<&HistoryNode> {
        match self {
            Self::Absent => None,
            Self::Live(envelope) => envelope.history.as_ref(),
            Self::Deleted { head, .. } => Some(head),
        }
    }

    fn held(&self) -> HeldDocument {
        match self {
            Self::Absent => HeldDocument::Absent,
            Self::Live(envelope) => HeldDocument::Live {
                incarnation: envelope.incarnation.clone(),
            },
            Self::Deleted { head, .. } => HeldDocument::Deleted {
                incarnation: head.event.data.incarnation.clone(),
            },
        }
    }

    /// The replica of the operations this side holds of `document`: the
    /// accepted document's, or the operations its deletion removed. `None`
    /// when the side holds no operations of it.
    pub(super) fn replica(
        &self,
        plan: &'static GeneratedCollaborationEntitySpec,
        document: &CollaborationDocumentId,
    ) -> StoreResult<Option<CollaborationReplica>> {
        match self {
            Self::Absent | Self::Deleted { removed: None, .. } => Ok(None),
            Self::Live(envelope) => load_authoring_document(plan, document, envelope).map(Some),
            Self::Deleted {
                removed: Some(removed),
                ..
            } => {
                removed.checkpoint_update(document)?;
                CollaborationReplica::from_versioned_update_base64(
                    plan,
                    removed.schema_version,
                    &removed.checkpoint_update_base64,
                )
                .map(Some)
                .map_err(|error| replica_error(document, error))
            }
        }
    }
}

/// How the journals of a document a store and a copy hold stand to each
/// other.
enum Relation {
    /// The two journals end at one event.
    Same,
    /// The store's journal holds the copy's, and more.
    StoreAhead,
    /// The copy's journal holds the store's, and more, or the store holds
    /// nothing of the document.
    CopyAhead,
    /// The journals part after the event `fork`.
    Parted { fork: Box<ChangeEvent> },
    /// The journals share no event.
    Unrelated,
}

/// A document as a store and a copy of it keep it, where the two keep
/// different bytes.
struct Pair {
    plan: &'static GeneratedCollaborationEntitySpec,
    document: CollaborationDocumentId,
    /// The store's envelope, as its storage keeps it.
    kept: Option<StoredEnvelope>,
    ours: State,
    /// The copy's envelope, as its storage keeps it.
    copied: Option<StoredEnvelope>,
    theirs: State,
    relation: Relation,
}

/// The nodes of `document`'s journal under `head` that `journals` keeps after
/// the event `fork`, oldest first.
fn after(
    journals: Journals<'_>,
    document: &CollaborationDocumentId,
    head: &HistoryNode,
    fork: &ChangeEvent,
) -> StoreResult<Vec<HistoryNode>> {
    let mut nodes = Vec::new();
    let mut node = head.clone();
    while node.event != *fork {
        let previous = journals
            .previous(document, &node)?
            .ok_or_else(|| corrupt_state(document, "the journal does not hold its fork"))?;
        nodes.push(node);
        node = previous;
    }
    nodes.reverse();
    Ok(nodes)
}

/// Whether `nodes`, changes one side journals after the two parted, hold
/// operations the other side's `replica` lacks.
fn new_operations(nodes: &[HistoryNode], replica: Option<&CollaborationReplica>) -> bool {
    let reached = nodes.iter().rev().find_map(|node| {
        (node.event.kind == ChangeKind::Committed)
            .then_some(node.event.data.frontier_after.as_deref())
            .flatten()
    });
    match (reached, replica) {
        (None, _) => false,
        (Some(_), None) => true,
        (Some(frontier), Some(replica)) => replica.require_frontier_base64(frontier).is_err(),
    }
}

/// The principal a journalled event names as its actor.
fn actor_of(event: &ChangeEvent) -> Principal {
    Principal::new(event.actorid.clone(), event.actorkind)
}

/// What a merge of one document came to.
enum Outcome<E> {
    /// The merge wrote the document; the store's journal of it ends at the
    /// change named.
    Written(Option<ChangeCursor>),
    /// The copy holds nothing of the document that the store lacks.
    Nothing,
    /// Another writer changed the store's document while the merge read it.
    Stale,
    Unmerged(Unmerged<E>),
}

/// The envelope a merge builds over the store's, with the journal events it
/// adds.
struct Chain {
    /// The envelope as the changes chained so far leave it: `None` while the
    /// document is deleted.
    envelope: Option<DurableCollaborationEnvelope>,
    head: HistoryNode,
    journalled: Vec<JournalPosition>,
    blocks: Vec<HistoryBlock>,
    events: Vec<ChangeEvent>,
}

impl CollaborationService {
    /// Each document whose state differs between this store and `copy`, a
    /// copy of it in another storage, in order of entity and resource id.
    /// The comparison reads both sides and writes to neither.
    ///
    /// A side holds changes the other lacks when its journal holds events
    /// after the event the two last share, and those events hold operations
    /// the other side lacks or delete the document. An envelope of this
    /// store that does not name its document is refused, as is an envelope
    /// of the copy that names no document.
    pub fn compare(
        &self,
        copy: &dyn CollaborationStoragePort,
    ) -> StoreResult<Vec<DifferingDocument>> {
        let theirs = Journals {
            pending: &[],
            storage: copy,
            source: &self.source,
        };
        let mut differing = Vec::new();
        for (plan, document) in self.documents(copy)? {
            let difference = match self.pair(theirs, plan, &document) {
                Ok(None) => continue,
                Ok(Some(pair)) => DocumentDifference::Held {
                    newer: match self.newer(theirs, &pair) {
                        Ok(newer) => newer,
                        Err(Fault::Copy) => {
                            differing.push(DifferingDocument {
                                document,
                                difference: DocumentDifference::Unreadable,
                            });
                            continue;
                        }
                        Err(Fault::Store(error)) => return Err(error),
                    },
                    store: pair.ours.held(),
                    copy: pair.theirs.held(),
                },
                Err(Fault::Copy) => DocumentDifference::Unreadable,
                Err(Fault::Store(error)) => return Err(error),
            };
            differing.push(DifferingDocument {
                document,
                difference,
            });
        }
        Ok(differing)
    }

    /// Takes into this store each change that `copy`, a copy of it in
    /// another storage, holds and the store lacks, and reports what it wrote
    /// and what it left.
    ///
    /// A document the copy holds alone, or whose journal in the copy holds
    /// the store's and more, takes the copy's envelope and journal. A
    /// document both sides changed after they parted takes, in the order the
    /// copy journalled them, the copy's changes whose operations it lacks:
    /// each as a change of the store by the principal that made it, with the
    /// change's intent and the time the copy accepted it. Each change is
    /// judged as an import by its principal from the change's base: a change
    /// the store would refuse from a concurrent writer is taken, and then
    /// reversed by `merger`. `validate` judges the document the changes
    /// leave, and the store writes it, with each change, in one write.
    ///
    /// A document the store deleted after the two parted, and the copy
    /// changed, is restored by `merger` from what the deletion removed
    /// before it takes the copy's changes. A deletion the copy made after the
    /// two parted is not taken where the store changed the document.
    ///
    /// The merge takes the documents the copy holds alone, or holds ahead of
    /// the store, before those both sides changed. A merge of a copy that
    /// holds nothing the store lacks writes nothing.
    pub fn merge<E: From<StoreError>>(
        &self,
        copy: &dyn CollaborationStoragePort,
        merger: &Principal,
        validate: impl Fn(&CollaborationDocumentId, &CollaborationCandidate<'_>) -> Result<(), E>,
    ) -> Result<MergeReport<E>, E> {
        let _admitted = self.admission.admit()?;
        let theirs = Journals {
            pending: &[],
            storage: copy,
            source: &self.source,
        };
        let documents = self.documents(copy)?;
        let mut report = MergeReport {
            merged: Vec::new(),
            unmerged: Vec::new(),
        };
        for parted in [false, true] {
            for (plan, document) in &documents {
                match self.merge_document(theirs, plan, document, parted, merger, &validate)? {
                    Outcome::Written(change) => report.merged.push(MergedDocument {
                        document: document.clone(),
                        change,
                    }),
                    Outcome::Unmerged(reason) => report.unmerged.push(UnmergedDocument {
                        document: document.clone(),
                        reason,
                    }),
                    Outcome::Nothing | Outcome::Stale => {}
                }
            }
        }
        Ok(report)
    }

    /// Each document this store or `copy` holds, with its plan, in order of
    /// plan and resource id.
    fn documents(
        &self,
        copy: &dyn CollaborationStoragePort,
    ) -> StoreResult<
        Vec<(
            &'static GeneratedCollaborationEntitySpec,
            CollaborationDocumentId,
        )>,
    > {
        let mut documents = Vec::new();
        for plan in self.plans {
            let mut held = BTreeMap::new();
            for source in self.storage.sources(plan.name)? {
                if let Some(kept) = self.storage.read(&source)? {
                    let document = copy::named(self.storage.as_ref(), &source, &kept.bytes)?;
                    held.insert(copy.source(&document), document);
                }
            }
            for source in copy.sources(plan.name)? {
                if held.contains_key(&source) {
                    continue;
                }
                if let Some(kept) = copy.read(&source)? {
                    let document = copy::named(copy, &source, &kept.bytes)?;
                    held.insert(source, document);
                }
            }
            let mut held: Vec<_> = held.into_values().collect();
            held.sort_by(|a, b| a.resource_id.cmp(&b.resource_id));
            documents.extend(held.into_iter().map(|document| (plan, document)));
        }
        Ok(documents)
    }

    /// `document` as this store and the copy `theirs` reads keep it. `None`
    /// when the two keep the same bytes.
    fn pair(
        &self,
        theirs: Journals<'_>,
        plan: &'static GeneratedCollaborationEntitySpec,
        document: &CollaborationDocumentId,
    ) -> Result<Option<Pair>, Fault> {
        let kept = self.storage.read(&self.storage.source(document))?;
        let copied = copied_read(theirs.storage.read(&theirs.storage.source(document)))?;
        if kept.as_ref().map(|kept| &kept.bytes) == copied.as_ref().map(|copied| &copied.bytes) {
            return Ok(None);
        }
        let ours = State::read(self.journals(), document, kept.as_ref())?;
        let theirs_state = copied_state(theirs, document, copied.as_ref())?;
        let relation = self.relate(theirs, document, &ours, &theirs_state)?;
        Ok(Some(Pair {
            plan,
            document: document.clone(),
            kept,
            ours,
            copied,
            theirs: theirs_state,
            relation,
        }))
    }

    /// How the journals of `document` that this store and the copy `theirs`
    /// reads keep, as `ours` and `copied` hold them, stand to each other.
    fn relate(
        &self,
        theirs: Journals<'_>,
        document: &CollaborationDocumentId,
        ours: &State,
        copied: &State,
    ) -> Result<Relation, Fault> {
        match (ours, copied) {
            (_, State::Absent) => return Ok(Relation::StoreAhead),
            (State::Absent, _) => return Ok(Relation::CopyAhead),
            _ => {}
        }
        let (Some(mine), Some(their)) = (ours.head(), copied.head()) else {
            return Ok(Relation::Unrelated);
        };
        let journals = self.journals();
        let (at_mine, at_theirs) = (mine.event.data.sequence, their.event.data.sequence);
        if at_mine >= at_theirs {
            let at = journals.seek(document, mine.clone(), at_theirs)?;
            if at.event == their.event {
                return Ok(if at_mine == at_theirs {
                    Relation::Same
                } else {
                    Relation::StoreAhead
                });
            }
        } else {
            let at = copied_read(theirs.seek(document, their.clone(), at_mine))?;
            if at.event == mine.event {
                return Ok(Relation::CopyAhead);
            }
        }
        let low = at_mine.min(at_theirs);
        let mut a = journals.seek(document, mine.clone(), low)?;
        let mut b = copied_read(theirs.seek(document, their.clone(), low))?;
        loop {
            if a.event == b.event {
                return Ok(Relation::Parted {
                    fork: Box::new(a.event),
                });
            }
            let previous = journals.previous(document, &a)?;
            match (previous, copied_read(theirs.previous(document, &b))?) {
                (Some(earlier), Some(their_earlier)) => (a, b) = (earlier, their_earlier),
                _ => return Ok(Relation::Unrelated),
            }
        }
    }

    /// Which side of `pair` holds changes the other lacks.
    fn newer(&self, theirs: Journals<'_>, pair: &Pair) -> Result<NewerChanges, Fault> {
        let fork = match &pair.relation {
            Relation::Same => return Ok(NewerChanges::Neither),
            Relation::StoreAhead => return Ok(NewerChanges::Store),
            Relation::CopyAhead => return Ok(NewerChanges::Copy),
            Relation::Unrelated => return Ok(NewerChanges::Unrelated),
            Relation::Parted { fork } => fork,
        };
        let (mine, their) = heads(pair);
        if mine.event.data.incarnation != their.event.data.incarnation {
            return Ok(NewerChanges::Both);
        }
        let document = &pair.document;
        let ours = after(self.journals(), document, mine, fork)?;
        let copied = copied_read(after(theirs, document, their, fork))?;
        let our_replica = pair.ours.replica(pair.plan, document)?;
        let their_replica = copied_read(pair.theirs.replica(pair.plan, document))?;
        let deleted = |state: &State| matches!(state, State::Deleted { .. });
        let store_newer = (deleted(&pair.ours) && !deleted(&pair.theirs))
            || new_operations(&ours, their_replica.as_ref());
        let copy_newer = (deleted(&pair.theirs) && !deleted(&pair.ours))
            || new_operations(&copied, our_replica.as_ref());
        Ok(match (store_newer, copy_newer) {
            (true, true) => NewerChanges::Both,
            (true, false) => NewerChanges::Store,
            (false, true) => NewerChanges::Copy,
            (false, false) => NewerChanges::Neither,
        })
    }

    /// Takes into this store the changes the copy `theirs` reads holds of
    /// `document` and the store lacks. A pass that is not `parted` takes
    /// only a document the copy holds ahead of the store, and reports
    /// nothing it leaves.
    fn merge_document<E: From<StoreError>>(
        &self,
        theirs: Journals<'_>,
        plan: &'static GeneratedCollaborationEntitySpec,
        document: &CollaborationDocumentId,
        parted: bool,
        merger: &Principal,
        validate: &impl Fn(&CollaborationDocumentId, &CollaborationCandidate<'_>) -> Result<(), E>,
    ) -> Result<Outcome<E>, E> {
        let left = |reason| {
            Ok(if parted {
                Outcome::Unmerged(reason)
            } else {
                Outcome::Nothing
            })
        };
        for attempt in 0..self.policy.attempts.get() {
            if attempt > 0 {
                self.pause_before_attempt(attempt);
            }
            let pair = match self.pair(theirs, plan, document) {
                Ok(Some(pair)) => pair,
                Ok(None) => return Ok(Outcome::Nothing),
                Err(Fault::Copy) => return left(Unmerged::Unreadable),
                Err(Fault::Store(error)) => return Err(error.into()),
            };
            let outcome = match &pair.relation {
                Relation::Same | Relation::StoreAhead => Outcome::Nothing,
                Relation::Unrelated => return left(Unmerged::Unrelated),
                Relation::CopyAhead => match self.take(theirs, &pair) {
                    Ok(outcome) => outcome,
                    Err(Fault::Copy) => return left(Unmerged::Unreadable),
                    Err(Fault::Store(error)) => return Err(error.into()),
                },
                Relation::Parted { .. } if !parted => Outcome::Nothing,
                Relation::Parted { fork } => {
                    match self.merge_parted(theirs, &pair, fork, merger, validate) {
                        Ok(outcome) => outcome,
                        Err(Fault::Copy) => Outcome::Unmerged(Unmerged::Unreadable),
                        Err(Fault::Store(error)) => return Err(error.into()),
                    }
                }
            };
            if !matches!(outcome, Outcome::Stale) {
                return Ok(outcome);
            }
        }
        Err(self.contended(document).into())
    }

    /// Brings this store's envelope of the document `pair` holds, which the
    /// copy `theirs` reads holds ahead of the store, to the copy's: stages
    /// the journal blocks the store lacks, oldest first, and then keeps the
    /// envelope.
    fn take<E>(&self, theirs: Journals<'_>, pair: &Pair) -> Result<Outcome<E>, Fault> {
        let document = &pair.document;
        let Some(copied) = &pair.copied else {
            return Ok(Outcome::Nothing);
        };
        let (since, events) = match pair.theirs.head() {
            Some(head) => {
                let known = pair.ours.head().map(|head| &head.event);
                let since = copied_read(theirs.journal_since(document, head, known))?;
                let events = match known {
                    Some(known) => copied_read(after(theirs, document, head, known))?,
                    None => copied_read(whole(theirs, document, head))?,
                };
                (since, events)
            }
            None => (history::JournalSince::default(), Vec::new()),
        };
        let expected = pair.kept.as_ref().map(|kept| kept.version.as_str());
        if write_one(
            self.storage.as_ref(),
            document,
            expected,
            &copied.bytes,
            &since.events,
            &since.blocks,
        )?
        .is_none()
        {
            return Ok(Outcome::Stale);
        }
        self.residency.forget(&self.storage.source(document));
        let events: Vec<ChangeEvent> = events.into_iter().map(|node| node.event).collect();
        self.publish_change(&events);
        Ok(Outcome::Written(
            pair.theirs.head().and_then(|head| head.event.cursor()),
        ))
    }

    /// Takes the changes the copy `theirs` reads journals of the document
    /// `pair` holds after the event `fork`, where the store also changed the
    /// document after `fork`.
    fn merge_parted<E: From<StoreError>>(
        &self,
        theirs: Journals<'_>,
        pair: &Pair,
        fork: &ChangeEvent,
        merger: &Principal,
        validate: &impl Fn(&CollaborationDocumentId, &CollaborationCandidate<'_>) -> Result<(), E>,
    ) -> Result<Outcome<E>, Fault> {
        let (plan, document) = (pair.plan, &pair.document);
        let (mine, their) = heads(pair);
        if mine.event.data.incarnation != their.event.data.incarnation {
            return Ok(Outcome::Unmerged(Unmerged::Incarnation));
        }
        let copied = copied_read(after(theirs, document, their, fork))?;
        let our_replica = pair.ours.replica(plan, document)?;
        if !new_operations(&copied, our_replica.as_ref()) {
            return Ok(Outcome::Nothing);
        }
        if matches!(pair.ours, State::Deleted { .. })
            && matches!(pair.theirs, State::Deleted { .. })
        {
            return Ok(Outcome::Unmerged(Unmerged::Deleted));
        }
        let Some(their_replica) = copied_read(pair.theirs.replica(plan, document))? else {
            return Ok(Outcome::Unmerged(Unmerged::Unreadable));
        };
        let expected = pair
            .kept
            .as_ref()
            .map(|kept| kept.version.clone())
            .ok_or_else(|| corrupt_state(document, "a parted journal names no envelope"))?;
        let (mut chain, accepted) = match &pair.ours {
            State::Absent => return Ok(Outcome::Nothing),
            State::Deleted { removed: None, .. } => {
                return Ok(Outcome::Unmerged(Unmerged::Deleted));
            }
            State::Deleted {
                head,
                removed: Some(removed),
            } => (
                self.restoration(plan, document, (head, &expected), removed, merger)?,
                None,
            ),
            State::Live(envelope) => {
                let replica = load_authoring_document(plan, document, envelope)?;
                let held = replica
                    .materialized_document(&envelope.etag())
                    .map_err(|error| replica_error(document, error))?;
                let chain = Chain {
                    envelope: Some(envelope.clone()),
                    head: mine.clone(),
                    journalled: Vec::new(),
                    blocks: Vec::new(),
                    events: Vec::new(),
                };
                (chain, Some(held))
            }
        };
        let mut authoring = match &chain.envelope {
            Some(envelope) => load_authoring_document(plan, document, envelope)?,
            None => return Err(corrupt_state(document, "a restoration holds no envelope").into()),
        };
        for node in copied
            .iter()
            .filter(|node| node.event.kind == ChangeKind::Committed)
        {
            if let Some(paths) = self.replay(
                &mut chain,
                &mut authoring,
                &their_replica,
                pair,
                node,
                merger,
            )? {
                return Ok(Outcome::Unmerged(Unmerged::Conflict { paths }));
            }
        }
        let Some(envelope) = &chain.envelope else {
            return Err(corrupt_state(document, "a merge left no envelope").into());
        };
        let merged = authoring
            .materialized_document(&envelope.etag())
            .map_err(|error| replica_error(document, error))?;
        if let Err(refusal) = validate(
            document,
            &CollaborationCandidate {
                document: &merged,
                accepted: accepted.as_ref(),
            },
        ) {
            return Ok(Outcome::Unmerged(Unmerged::Invalid(refusal)));
        }
        if self
            .swap(
                document,
                Some(&expected),
                envelope,
                &chain.journalled,
                &chain.blocks,
            )?
            .is_none()
        {
            return Ok(Outcome::Stale);
        }
        self.publish_change(&chain.events);
        Ok(Outcome::Written(chain.head.event.cursor()))
    }

    /// A chain that restores, as `merger`'s change, the document whose
    /// deletion `head` journals, in the tombstone of version `over`, from
    /// what the deletion `removed`.
    fn restoration(
        &self,
        plan: &'static GeneratedCollaborationEntitySpec,
        document: &CollaborationDocumentId,
        (head, over): (&HistoryNode, &str),
        removed: &Removed,
        merger: &Principal,
    ) -> StoreResult<Chain> {
        let checkpoint = removed.checkpoint_update(document)?;
        let replica = CollaborationReplica::from_versioned_update_base64(
            plan,
            removed.schema_version,
            &removed.checkpoint_update_base64,
        )
        .map_err(|error| replica_error(document, error))?;
        let materialized = replica
            .materialized_document(&collaboration_etag(&checkpoint))
            .map_err(|error| replica_error(document, error))?;
        let mut chain = Chain {
            envelope: None,
            head: head.clone(),
            journalled: Vec::new(),
            blocks: Vec::new(),
            events: Vec::new(),
        };
        let commit = CollaborationCommit {
            accepter: None,
            document: document.clone(),
            incarnation: None,
            schema_version: removed.schema_version,
            operation_id: Uuid::new_v4().to_string(),
            actor: merger.clone(),
            intent: None,
            peers: Vec::new(),
            imported_update: checkpoint.clone(),
            has_new_operations: true,
            accepted_update: checkpoint,
            frontier_before: None,
            frontier_after: Some(replica.accepted_frontier_base64()),
            restores: Some(Restoration {
                over: over.to_owned(),
                peers: removed.peers.clone(),
            }),
        };
        self.chain(plan, &mut chain, &commit, None, &materialized, None)?;
        Ok(chain)
    }

    /// Takes into `chain` the change the copy journals as `node`, whose
    /// operations `their_replica` holds, with `authoring` the replica of the
    /// document `chain` leaves. A change the store would refuse from a
    /// concurrent writer is taken and then reversed by `merger`. Returns the
    /// paths of the change's conflicts when the reversal conflicts too.
    fn replay(
        &self,
        chain: &mut Chain,
        authoring: &mut CollaborationReplica,
        their_replica: &CollaborationReplica,
        pair: &Pair,
        node: &HistoryNode,
        merger: &Principal,
    ) -> Result<Option<Vec<String>>, Fault> {
        let (plan, document) = (pair.plan, &pair.document);
        let event = &node.event;
        let (Some(base), Some(reached)) = (
            event.data.frontier_before.as_deref(),
            event.data.frontier_after.as_deref(),
        ) else {
            return Err(Fault::Copy);
        };
        if authoring.require_frontier_base64(reached).is_ok() {
            return Ok(None);
        }
        let update = copied_read(
            their_replica
                .export_update_between_base64(base, reached)
                .map_err(|error| replica_error(document, error)),
        )?;
        let actor = actor_of(event);
        let peers = copied_read(
            authoring
                .peers_with_new_operations(&update)
                .map_err(|error| replica_error(document, error)),
        )?;
        let bound = match &pair.theirs {
            State::Live(envelope) => &envelope.peers,
            State::Deleted {
                removed: Some(removed),
                ..
            } => &removed.peers,
            _ => return Err(Fault::Copy),
        };
        let held = chain.envelope.as_ref().map(|envelope| &envelope.peers);
        for peer in &peers {
            if bound.get(peer) != Some(&actor)
                || held
                    .and_then(|held| held.get(peer))
                    .is_some_and(|other| *other != actor)
            {
                return Err(Fault::Copy);
            }
        }
        let decision = copied_read(
            authoring
                .assess_update(base, plan.schema_version, &update, actor.kind)
                .map_err(|error| replica_error(document, error)),
        )?;
        let mut refused = decision.conflicts.clone();
        if event.data.accepted_by.is_none() {
            refused.extend(decision.requires_proposal.iter().cloned());
        }
        let imported = BASE64
            .decode(update.as_bytes())
            .map_err(|error| StoreError::internal(error.to_string()))?;
        let commit = CollaborationCommit {
            accepter: None,
            document: document.clone(),
            incarnation: None,
            schema_version: plan.schema_version,
            operation_id: event
                .data
                .operation_id
                .clone()
                .unwrap_or_else(|| Uuid::new_v4().to_string()),
            actor,
            intent: event.intent.clone(),
            peers,
            imported_update: imported,
            has_new_operations: true,
            accepted_update: Vec::new(),
            frontier_before: None,
            frontier_after: None,
            restores: None,
        };
        let before = self.adopt(plan, chain, authoring, commit, &update, Some(event))?;
        if refused.is_empty() {
            return Ok(None);
        }
        let block = self.allocate_peers(merger, document);
        let prepared = authoring
            .prepare_reversal(
                &before,
                &authoring.accepted_frontier_base64(),
                merger.kind,
                block.base,
            )
            .map_err(|error| replica_error(document, error))?;
        if !prepared.conflicts.is_empty() {
            refused.sort();
            refused.dedup();
            return Ok(Some(refused));
        }
        let Some(reversal) = prepared.update_base64 else {
            return Ok(None);
        };
        let commit = CollaborationCommit {
            accepter: None,
            document: document.clone(),
            incarnation: None,
            schema_version: plan.schema_version,
            operation_id: Uuid::new_v4().to_string(),
            actor: merger.clone(),
            intent: None,
            peers: authoring
                .peers_with_new_operations(&reversal)
                .map_err(|error| replica_error(document, error))?,
            imported_update: BASE64
                .decode(reversal.as_bytes())
                .map_err(|error| StoreError::internal(error.to_string()))?,
            has_new_operations: true,
            accepted_update: Vec::new(),
            frontier_before: None,
            frontier_after: None,
            restores: None,
        };
        self.adopt(plan, chain, authoring, commit, &reversal, None)?;
        Ok(None)
    }

    /// Adopts `update` into `authoring` and chains the change `commit`
    /// makes of it, as the copy journalled it as `from` when the change is
    /// the copy's. Returns the frontier `authoring` held before.
    fn adopt(
        &self,
        plan: &'static GeneratedCollaborationEntitySpec,
        chain: &mut Chain,
        authoring: &mut CollaborationReplica,
        mut commit: CollaborationCommit,
        update: &str,
        from: Option<&ChangeEvent>,
    ) -> StoreResult<String> {
        let document = commit.document.clone();
        let held = chain
            .envelope
            .as_ref()
            .ok_or_else(|| corrupt_state(&document, "a change follows no envelope"))?;
        let before = authoring
            .materialized_document(&held.etag())
            .map_err(|error| replica_error(&document, error))?;
        let frontier = authoring.accepted_frontier_base64();
        authoring
            .adopt_versioned_update_base64(plan.schema_version, update)
            .map_err(|error| replica_error(&document, error))?;
        commit.accepted_update = BASE64
            .decode(
                authoring
                    .export_update_base64()
                    .map_err(|error| replica_error(&document, error))?,
            )
            .map_err(|error| StoreError::internal(error.to_string()))?;
        commit.frontier_before = Some(frontier.clone());
        commit.frontier_after = Some(authoring.accepted_frontier_base64());
        let after = authoring
            .materialized_document(&collaboration_etag(&commit.accepted_update))
            .map_err(|error| replica_error(&document, error))?;
        self.chain(plan, chain, &commit, Some(&before), &after, from)?;
        Ok(frontier)
    }

    /// Appends to `chain` the change `commit` makes, which takes the
    /// document from `before` to `after`, as the copy journalled it as
    /// `from` when the change is the copy's.
    fn chain(
        &self,
        plan: &'static GeneratedCollaborationEntitySpec,
        chain: &mut Chain,
        commit: &CollaborationCommit,
        before: Option<&Value>,
        after: &Value,
        from: Option<&ChangeEvent>,
    ) -> StoreResult<()> {
        let document = &commit.document;
        let mut envelope = self.next_envelope(chain.envelope.as_ref(), document, commit)?;
        let mut event = self.event(
            ChangeKind::Committed,
            document,
            &envelope.incarnation,
            &commit.actor,
            Some(envelope.generation),
        );
        if let Some(from) = from {
            event.time = from.time.clone();
            event.traceparent = from.traceparent.clone();
            event.proposalstate = from.proposalstate.clone();
            event.data.accepted_by = from.data.accepted_by.clone();
        }
        event.intent = commit.intent.clone();
        event.data.operation_id = Some(commit.operation_id.clone());
        event.data.etag_before = chain
            .envelope
            .as_ref()
            .map(DurableCollaborationEnvelope::etag);
        event.data.etag_after = Some(envelope.etag());
        event.data.frontier_before = commit.frontier_before.clone();
        event.data.frontier_after = commit.frontier_after.clone();
        event.data.diff = clerkenwell_doc::document_changes(plan, before, Some(after))
            .map_err(|error| replica_error(document, error))?;
        let head = self.append_node(document, Some(&chain.head), event, &mut chain.blocks)?;
        chain.journalled.push(JournalPosition::of(&head.event));
        chain.events.push(head.event.clone());
        envelope.history = Some(head.clone());
        chain.head = head;
        chain.envelope = Some(envelope);
        Ok(())
    }
}

/// What the copy `theirs` reads keeps of `document`, as `copied` holds it.
/// A copy that cannot give it whole is the copy's fault.
fn copied_state(
    theirs: Journals<'_>,
    document: &CollaborationDocumentId,
    copied: Option<&StoredEnvelope>,
) -> Result<State, Fault> {
    copied_read(State::read(theirs, document, copied))
}

/// A read of the copy's, whose failure is the copy's.
fn copied_read<T>(read: StoreResult<T>) -> Result<T, Fault> {
    read.map_err(|_| Fault::Copy)
}

/// The heads of the two journals of a parted pair.
fn heads(pair: &Pair) -> (&HistoryNode, &HistoryNode) {
    match (pair.ours.head(), pair.theirs.head()) {
        (Some(mine), Some(their)) => (mine, their),
        _ => unreachable!("parted journals each have a head"),
    }
}

/// Every node of `document`'s journal under `head` that `journals` keeps,
/// oldest first.
fn whole(
    journals: Journals<'_>,
    document: &CollaborationDocumentId,
    head: &HistoryNode,
) -> StoreResult<Vec<HistoryNode>> {
    let mut nodes = vec![head.clone()];
    while let Some(previous) = journals.previous(document, nodes.last().expect("a node"))? {
        nodes.push(previous);
    }
    nodes.reverse();
    Ok(nodes)
}

impl CollaborationService {
    /// Whether the store holds, of `document`, a proposal, the decision of a
    /// proposal or a proposal policy that `copy` lacks. [`Self::compare`]
    /// orders the two sides by their journals, which do not order these.
    ///
    /// Proposals are added and decided and are not removed, so within one
    /// incarnation a side that names a proposal the other does not, or a
    /// decision where the other holds the proposal open or decided
    /// otherwise, holds what the other lacks. A proposal policy that differs
    /// is the store's when the store wrote `document` after `reached`, the
    /// sequence of its change log that `copy` last reached, in a write that
    /// did not journal a change, and also when `reached` is `None`. A document
    /// either side does not hold live, or holds at another incarnation, is
    /// not ahead.
    pub fn unjournalled_ahead_of(
        &self,
        copy: &dyn CollaborationStoragePort,
        document: &CollaborationDocumentId,
        reached: Option<u64>,
    ) -> StoreResult<bool> {
        let held = |storage: &dyn CollaborationStoragePort| {
            let journals = Journals {
                pending: &[],
                storage,
                source: &self.source,
            };
            let stored = storage.read(&storage.source(document))?;
            State::read(journals, document, stored.as_ref())
        };
        let (State::Live(ours), State::Live(theirs)) = (held(self.storage.as_ref())?, held(copy)?)
        else {
            return Ok(false);
        };
        if ours.incarnation != theirs.incarnation {
            return Ok(false);
        }
        let proposals = ours.proposals.iter().any(|(id, proposal)| {
            let status = &proposal.record.status;
            match theirs.proposals.get(id) {
                None => true,
                Some(their) => *status != their.record.status && *status != ProposalStatus::Open,
            }
        });
        if proposals || ours.proposal_policy == theirs.proposal_policy {
            return Ok(proposals);
        }
        let Some(reached) = reached else {
            return Ok(true);
        };
        Ok(self
            .storage
            .change_log(reached, usize::MAX)?
            .iter()
            .any(|entry| entry.document == *document && entry.position.is_none()))
    }
}
