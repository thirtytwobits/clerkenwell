//! The accepted document and its newest event share one conditional write.
//! Earlier events are immutable, checksummed blocks reachable from that head.
use super::*;
use clerkenwell_events::{ChangeCursor, ChangeDelta, ChangeOperation, ChangeSegment};
use clerkenwell_schema::GeneratedCollaborationFieldSpec;
use schemars::JsonSchema;
use std::collections::VecDeque;
use std::num::NonZeroUsize;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct HistoryNode {
    pub event: ChangeEvent,
    previous: Option<[u8; 32]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    first_generation: Option<u64>,
    /// Digest at the sequence obtained by clearing this sequence's lowest set bit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    skip: Option<[u8; 32]>,
}

impl HistoryNode {
    // The first block needed to build the next skip link, if any. A new
    // link spanning two events can use the head's previous digest directly.
    pub(super) fn append_read(&self) -> Option<[u8; 32]> {
        let current = self.event.data.sequence;
        let next = current.checked_add(1)?;
        let target = next & current;
        if target > 0 && next - target > 2 {
            self.previous
        } else {
            None
        }
    }

    pub(super) fn first(mut event: ChangeEvent) -> Self {
        event.data.sequence = 1;
        Self {
            first_generation: event.generation,
            event,
            previous: None,
            skip: None,
        }
    }

    /// This node as a store named `source` journals it: its event names
    /// `source`, and each link it holds names the node at the link's
    /// sequence by that node's digest in `digests`, which holds the digest of
    /// each earlier node of the journal, oldest first. `None` when a link
    /// is to no earlier node.
    fn journalled_by(&self, source: &str, digests: &[[u8; 32]]) -> Option<Self> {
        let sequence = self.event.data.sequence;
        let before = sequence.checked_sub(1)?;
        let at = |sequence: u64| {
            let index = usize::try_from(sequence.checked_sub(1)?).ok()?;
            digests.get(index).copied()
        };
        let mut node = self.clone();
        node.event.source = source.to_owned();
        if self.previous.is_some() {
            node.previous = Some(at(before)?);
        }
        if self.skip.is_some() {
            node.skip = Some(at(sequence & before)?);
        }
        Some(node)
    }
}

/// The checkpoint a deletion removed, with the principal each of its peers
/// is bound to. A reversal of the deletion restores the document from it.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Removed {
    pub schema_version: u32,
    pub checkpoint_update_base64: String,
    pub checkpoint_sha256: String,
    pub checkpoint_bytes: usize,
    pub peers: BTreeMap<u64, Principal>,
}

impl Removed {
    /// The checkpoint, checked against the checksum kept with it.
    pub(crate) fn checkpoint_update(
        &self,
        document: &CollaborationDocumentId,
    ) -> StoreResult<Vec<u8>> {
        envelope::checked_checkpoint(
            document,
            &self.checkpoint_update_base64,
            &self.checkpoint_sha256,
            self.checkpoint_bytes,
        )
    }

    /// What a deletion of the document `envelope` holds removes.
    pub(crate) fn of(envelope: &DurableCollaborationEnvelope) -> Self {
        Self {
            schema_version: envelope.schema_version,
            checkpoint_update_base64: envelope.checkpoint_update_base64.clone(),
            checkpoint_sha256: envelope.checkpoint_sha256.clone(),
            checkpoint_bytes: envelope.checkpoint_bytes,
            peers: envelope.peers.clone(),
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Tombstone {
    deleted_history: HistoryNode,
    envelope_version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    removed: Option<Removed>,
}

fn encoding(error: serde_json::Error) -> StoreError {
    StoreError::internal(error.to_string())
}

/// `bytes`, the envelope or the tombstone of `doc` kept at `source`, with
/// `head` as the head of the journal they hold.
pub(super) fn with_head(
    doc: &CollaborationDocumentId,
    source: &str,
    bytes: &[u8],
    head: HistoryNode,
) -> StoreResult<Vec<u8>> {
    if let Ok(tombstone) = serde_json::from_slice::<Tombstone>(bytes) {
        return serde_json::to_vec(&Tombstone {
            deleted_history: head,
            ..tombstone
        })
        .map_err(encoding);
    }
    let mut envelope = parse_envelope(Some(doc), source, bytes)?;
    envelope.history = Some(head);
    encode_envelope(&envelope)
}

/// What stored bytes say of themselves, as an envelope or as a tombstone: the
/// document they are of, and the head of its journal when they hold one.
/// `None` when the bytes are neither.
pub(super) fn identify(bytes: &[u8]) -> Option<(CollaborationDocumentId, Option<HistoryNode>)> {
    if let Ok(tombstone) = serde_json::from_slice::<Tombstone>(bytes) {
        let data = &tombstone.deleted_history.event.data;
        let document = CollaborationDocumentId::new(&data.entity, &data.resource_id);
        return Some((document, Some(tombstone.deleted_history)));
    }
    let envelope = decode_envelope(bytes).ok()?;
    let document = CollaborationDocumentId::new(&envelope.entity, &envelope.resource_id);
    Some((document, envelope.history))
}

/// Why a journal lacks a block one of its links names.
pub(super) enum BlockFault {
    /// The storage does not hold the block.
    Missing,
    /// The storage failed to read the block.
    Unreadable(StoreError),
    /// The storage holds other bytes than the block the link names.
    Corrupt(StoreError),
}

impl BlockFault {
    fn corrupt(doc: &CollaborationDocumentId, message: impl Into<String>) -> Self {
        Self::Corrupt(corrupt_state(doc, message))
    }

    /// The failure of a read of `doc` that needs the block.
    fn into_error(self, doc: &CollaborationDocumentId) -> StoreError {
        match self {
            Self::Missing => missing_block(doc),
            Self::Unreadable(error) | Self::Corrupt(error) => error,
        }
    }
}

/// The part of a journal one store holds and another lacks.
#[derive(Default)]
pub(super) struct JournalSince {
    /// Each block the other store lacks, under its digest, oldest first.
    pub blocks: Vec<HistoryBlock>,
    /// The position of each event the other store's journal lacks, oldest
    /// first.
    pub events: Vec<JournalPosition>,
}

/// One bounded page through a fixed upper cursor.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct ChangePage {
    pub records: Vec<ChangeEvent>,
    pub through: ChangeCursor,
    pub more: bool,
}

/// An ordered reader bound to one incarnation. Dropping it releases its subscription.
pub struct DocumentWatch {
    service: CollaborationService,
    document: CollaborationDocumentId,
    after: ChangeCursor,
    pending: VecDeque<ChangeEvent>,
    ended: bool,
    wake: tokio::sync::watch::Receiver<()>,
}

impl DocumentWatch {
    /// The position delivered through, or the starting position before the first delivery.
    pub fn cursor(&self) -> &ChangeCursor {
        &self.after
    }
    /// The next record, or the end of the selected incarnation.
    pub async fn next(&mut self) -> StoreResult<Option<ChangeEvent>> {
        loop {
            if let Some(event) = self.pending.pop_front() {
                self.after = event.cursor().expect("journal events have a cursor");
                self.ended = event.kind == ChangeKind::Deleted;
                return Ok(Some(event));
            }
            if self.ended {
                return Ok(None);
            }
            self.wake.borrow_and_update();
            let service = self.service.clone();
            let document = self.document.clone();
            let after = self.after.clone();
            let page = tokio::task::spawn_blocking(move || {
                service.history(
                    &document,
                    Some(&after),
                    None,
                    NonZeroUsize::new(64).unwrap(),
                )
            })
            .await
            .map_err(|e| StoreError::internal(e.to_string()))??;
            self.pending = page.records.into();
            if !self.pending.is_empty() {
                continue;
            }
            tokio::select! {
                _ = self.wake.changed() => {},
                _ = tokio::time::sleep(Duration::from_secs(1)) => {},
            }
        }
    }
}

/// The journals a storage keeps for the store named `source`: each block
/// read from the storage and checked against its digest and its place.
#[derive(Clone, Copy)]
pub(super) struct Journals<'a> {
    pub pending: &'a [HistoryBlock],
    pub storage: &'a dyn CollaborationStoragePort,
    pub source: &'a str,
}

impl Journals<'_> {
    /// The head of the journal the tombstone `bytes` holds, with what its
    /// deletion removed when the tombstone keeps it. `None` when `bytes` is
    /// no tombstone.
    pub(super) fn deleted(
        self,
        source: &str,
        bytes: &[u8],
    ) -> StoreResult<Option<(HistoryNode, Option<Removed>)>> {
        let Ok(tombstone) = serde_json::from_slice::<Tombstone>(bytes) else {
            return Ok(None);
        };
        let removed = tombstone.removed;
        let node = tombstone.deleted_history;
        let doc =
            CollaborationDocumentId::new(&node.event.data.entity, &node.event.data.resource_id);
        if tombstone.envelope_version != ENVELOPE_VERSION
            || node.event.kind != ChangeKind::Deleted
            || self.storage.source(&doc) != source
        {
            return Err(corrupt_state(&doc, "invalid collaboration tombstone"));
        }
        self.validate_node(&doc, &node)?;
        Ok(Some((node, removed)))
    }

    pub(super) fn validate_node(
        self,
        doc: &CollaborationDocumentId,
        node: &HistoryNode,
    ) -> StoreResult<()> {
        let event = &node.event;
        if event.source != self.source
            || event.data.entity != doc.entity
            || event.data.resource_id != doc.resource_id
            || event.data.incarnation.trim().is_empty()
            || event.generation.is_none()
            || event.data.sequence == 0
            || (event.data.sequence > 1) != node.previous.is_some()
            || node.first_generation.is_some_and(|first| {
                event
                    .generation
                    .and_then(|g| g.checked_sub(first))
                    .is_none_or(|offset| offset >= event.data.sequence)
            })
        {
            return Err(corrupt_state(
                doc,
                "journal record has an invalid document cursor",
            ));
        }
        Ok(())
    }

    pub(super) fn previous(
        self,
        doc: &CollaborationDocumentId,
        node: &HistoryNode,
    ) -> StoreResult<Option<HistoryNode>> {
        let Some(digest) = node.previous else {
            return Ok(None);
        };
        self.read_link(
            doc,
            digest,
            node.event
                .data
                .sequence
                .checked_sub(1)
                .ok_or_else(|| corrupt_state(doc, "invalid history sequence"))?,
        )
        .map(Some)
    }

    pub(super) fn read_link(
        self,
        doc: &CollaborationDocumentId,
        digest: [u8; 32],
        sequence: u64,
    ) -> StoreResult<HistoryNode> {
        Ok(self.read_block(doc, digest, sequence)?.1)
    }

    /// The block `digest` names, checked against that name, and the node it
    /// holds, which is at `sequence` of `doc`'s journal.
    pub(super) fn read_block(
        self,
        doc: &CollaborationDocumentId,
        digest: [u8; 32],
        sequence: u64,
    ) -> StoreResult<(Vec<u8>, HistoryNode)> {
        self.block(doc, digest, sequence)
            .map_err(|fault| fault.into_error(doc))
    }

    /// The block `digest` names and the node it holds, as
    /// [`Self::read_block`] gives them, or why the journal lacks the block.
    fn block(
        self,
        doc: &CollaborationDocumentId,
        digest: [u8; 32],
        sequence: u64,
    ) -> Result<(Vec<u8>, HistoryNode), BlockFault> {
        let bytes = match self.pending.iter().rev().find(|(key, _)| *key == digest) {
            Some((_, bytes)) => bytes.clone(),
            None => self
                .storage
                .history_block(doc, digest)
                .map_err(BlockFault::Unreadable)?
                .ok_or(BlockFault::Missing)?,
        };
        if Sha256::digest(&bytes)[..] != digest {
            return Err(BlockFault::corrupt(doc, "history checksum mismatch"));
        }
        let linked: HistoryNode = serde_json::from_slice(&bytes)
            .map_err(|error| BlockFault::corrupt(doc, error.to_string()))?;
        self.validate_node(doc, &linked)
            .map_err(BlockFault::Corrupt)?;
        if linked.event.data.sequence != sequence {
            return Err(BlockFault::corrupt(doc, "discontinuous history sequence"));
        }
        Ok((bytes, linked))
    }

    /// Reads every block of `doc`'s journal under `head`, which
    /// [`Self::validate_node`] accepts, and checks each against its digest,
    /// its document and its sequence, and each skip link against the block
    /// at the link's sequence. Returns the digest and the sequence of the
    /// first block at fault, newest first, with the fault. For a skip link
    /// that names another block than the one at its sequence, that is the
    /// digest the link names.
    pub(super) fn whole(
        self,
        doc: &CollaborationDocumentId,
        head: &HistoryNode,
    ) -> Result<(), ([u8; 32], u64, BlockFault)> {
        let misplaced = || BlockFault::corrupt(doc, "skip link names another block");
        // Each digest the skip links read so far give to an earlier sequence.
        // Several nodes link to one sequence, and a link that names another
        // block than the rest is known only at that sequence.
        let mut skips = BTreeMap::<u64, BTreeSet<[u8; 32]>>::new();
        let mut loaded;
        let mut node = head;
        loop {
            let sequence = node.event.data.sequence;
            if let Some(skip) = node.skip {
                let target = sequence & (sequence - 1);
                if target == 0 {
                    return Err((skip, target, misplaced()));
                }
                skips.entry(target).or_default().insert(skip);
            }
            let Some(digest) = node.previous else {
                return Ok(());
            };
            let before = sequence - 1;
            let linked = skips.remove(&before).unwrap_or_default();
            if let Some(skip) = linked.into_iter().find(|skip| *skip != digest) {
                return Err((skip, before, misplaced()));
            }
            loaded = self
                .block(doc, digest, before)
                .map_err(|fault| (digest, before, fault))?
                .1;
            node = &loaded;
        }
    }

    /// Checks the event recovered from a live document, including its agreement
    /// with the enclosing state when the envelope can be decoded.
    pub(super) fn validate_live_head(
        self,
        doc: &CollaborationDocumentId,
        node: &HistoryNode,
        accepted: Option<(&str, u64)>,
    ) -> StoreResult<()> {
        self.validate_node(doc, node)?;
        let event = &node.event;
        if event.kind == ChangeKind::Deleted
            || accepted.is_some_and(|(incarnation, generation)| {
                event.data.incarnation != incarnation || event.generation != Some(generation)
            })
        {
            return Err(corrupt_state(
                doc,
                "journal head disagrees with the accepted document",
            ));
        }
        Ok(())
    }

    /// What `doc`'s journal under `head` holds that a store whose journal of
    /// `doc` ends at the event `known` lacks: every event after `known`, and
    /// the block of `known` and of each event after it but the head's, which
    /// an envelope holds. With no `known`, or one this journal does not
    /// hold, that is the whole journal.
    pub(super) fn journal_since(
        self,
        doc: &CollaborationDocumentId,
        head: &HistoryNode,
        known: Option<&ChangeEvent>,
    ) -> StoreResult<JournalSince> {
        let mut since = JournalSince::default();
        if known == Some(&head.event) {
            return Ok(since);
        }
        self.validate_node(doc, head)?;
        since.events.push(JournalPosition::of(&head.event));
        let (mut link, mut sequence) = (head.previous, head.event.data.sequence);
        while let Some(digest) = link {
            sequence -= 1;
            let (bytes, node) = self.read_block(doc, digest, sequence)?;
            since.blocks.push((digest, bytes));
            if known == Some(&node.event) {
                break;
            }
            since.events.push(JournalPosition::of(&node.event));
            link = node.previous;
        }
        since.blocks.reverse();
        since.events.reverse();
        Ok(since)
    }

    /// The content address at an earlier sequence of this fixed head.
    pub(super) fn ancestor_link(
        self,
        doc: &CollaborationDocumentId,
        head: &HistoryNode,
        target: u64,
    ) -> StoreResult<[u8; 32]> {
        let mut loaded;
        let mut node = head;
        loop {
            let sequence = node.event.data.sequence;
            if target == 0 || target >= sequence {
                return Err(corrupt_state(doc, "invalid journal index"));
            }
            let skip_to = sequence & (sequence - 1);
            let (next, digest) = match node.skip {
                Some(digest) if skip_to >= target => (skip_to, digest),
                _ => (
                    sequence - 1,
                    node.previous
                        .ok_or_else(|| corrupt_state(doc, "missing journal predecessor"))?,
                ),
            };
            if next == target {
                return Ok(digest);
            }
            loaded = self.read_link(doc, digest, next)?;
            node = &loaded;
        }
    }

    pub(super) fn seek(
        self,
        doc: &CollaborationDocumentId,
        node: HistoryNode,
        target: u64,
    ) -> StoreResult<HistoryNode> {
        if node.event.data.sequence == target {
            return Ok(node);
        }
        let digest = self.ancestor_link(doc, &node, target)?;
        self.read_link(doc, digest, target)
    }
}

impl CollaborationService {
    /// The journals this store's storage keeps.
    pub(super) fn journals(&self) -> Journals<'_> {
        Journals {
            pending: &[],
            storage: self.storage.as_ref(),
            source: &self.source,
        }
    }

    /// The head of the journal the tombstone `bytes` holds, with what its
    /// deletion removed when the tombstone keeps it. `None` when `bytes` is
    /// no tombstone.
    pub(super) fn deleted(
        &self,
        source: &str,
        bytes: &[u8],
    ) -> StoreResult<Option<(HistoryNode, Option<Removed>)>> {
        self.journals().deleted(source, bytes)
    }

    fn validate_node(&self, doc: &CollaborationDocumentId, node: &HistoryNode) -> StoreResult<()> {
        self.journals().validate_node(doc, node)
    }

    fn previous(
        &self,
        doc: &CollaborationDocumentId,
        node: &HistoryNode,
    ) -> StoreResult<Option<HistoryNode>> {
        self.journals().previous(doc, node)
    }

    pub(super) fn journal_since(
        &self,
        doc: &CollaborationDocumentId,
        head: &HistoryNode,
        known: Option<&ChangeEvent>,
    ) -> StoreResult<JournalSince> {
        self.journals().journal_since(doc, head, known)
    }

    fn seek(
        &self,
        doc: &CollaborationDocumentId,
        node: HistoryNode,
        target: u64,
    ) -> StoreResult<HistoryNode> {
        self.journals().seek(doc, node, target)
    }

    pub(super) fn deleted_head(
        &self,
        source: &str,
        bytes: &[u8],
    ) -> StoreResult<Option<HistoryNode>> {
        Ok(self.deleted(source, bytes)?.map(|(head, _)| head))
    }

    /// Inspection and recovery keep damaged tombstones available as stored evidence.
    pub(super) fn has_valid_tombstone(&self, source: &str, bytes: &[u8]) -> bool {
        matches!(self.deleted_head(source, bytes), Ok(Some(_)))
    }

    fn journal_head(&self, doc: &CollaborationDocumentId) -> StoreResult<HistoryNode> {
        let source = self.storage.source(doc);
        let stored = self
            .storage
            .read(&source)?
            .ok_or_else(|| missing_state(doc))?;
        if let Some(head) = self.deleted_head(&source, &stored.bytes)? {
            self.validate_node(doc, &head)?;
            return Ok(head);
        }
        let envelope = parse_envelope(Some(doc), &source, &stored.bytes)?;
        let node = envelope.history.ok_or_else(|| unavailable(None))?;
        self.validate_live_head(
            doc,
            &node,
            Some((&envelope.incarnation, envelope.generation)),
        )?;
        Ok(node)
    }

    /// Checks the event recovered from a live document, including its agreement
    /// with the enclosing state when the envelope can be decoded.
    pub(super) fn validate_live_head(
        &self,
        doc: &CollaborationDocumentId,
        node: &HistoryNode,
        accepted: Option<(&str, u64)>,
    ) -> StoreResult<()> {
        self.journals().validate_live_head(doc, node, accepted)
    }

    /// `doc`'s journal under `head` as a store named `source` journals it:
    /// each event names `source` as its source, and is otherwise the event
    /// this store holds. Returns the head of that journal, with each of its
    /// other blocks and the position of each of its events, oldest first.
    pub(super) fn journal_as(
        &self,
        doc: &CollaborationDocumentId,
        head: &HistoryNode,
        source: &str,
    ) -> StoreResult<(HistoryNode, JournalSince)> {
        let mut journal = self.journal_since(doc, head, None)?;
        let mut digests = Vec::with_capacity(journal.blocks.len());
        let journalled = |node: &HistoryNode, digests: &[[u8; 32]]| {
            node.journalled_by(source, digests)
                .ok_or_else(|| corrupt_state(doc, "invalid journal index"))
        };
        for (digest, bytes) in &mut journal.blocks {
            let node: HistoryNode =
                serde_json::from_slice(bytes).map_err(|e| corrupt_state(doc, e.to_string()))?;
            *bytes = serde_json::to_vec(&journalled(&node, &digests)?).map_err(encoding)?;
            *digest = Sha256::digest(&*bytes).into();
            digests.push(*digest);
        }
        Ok((journalled(head, &digests)?, journal))
    }

    fn first_generation(
        &self,
        doc: &CollaborationDocumentId,
        node: &HistoryNode,
    ) -> StoreResult<u64> {
        if let Some(first) = node.first_generation {
            return Ok(first);
        }
        let mut earliest = node.event.generation.expect("validated journal head");
        let mut previous = self.previous(doc, node)?;
        while let Some(prior) = previous {
            if prior.event.data.incarnation != node.event.data.incarnation {
                break;
            }
            if let Some(first) = prior.first_generation {
                return Ok(first);
            }
            earliest = prior.event.generation.expect("validated journal node");
            previous = self.previous(doc, &prior)?;
        }
        Ok(earliest)
    }

    pub(crate) fn append_node(
        &self,
        doc: &CollaborationDocumentId,
        previous: Option<&HistoryNode>,
        mut event: ChangeEvent,
        blocks: &mut Vec<HistoryBlock>,
    ) -> StoreResult<HistoryNode> {
        let Some(node) = previous else {
            return Ok(HistoryNode::first(event));
        };
        let mut skip = None;
        let mut first = event.generation;
        self.validate_node(doc, node)?;
        event.data.sequence = node
            .event
            .data
            .sequence
            .checked_add(1)
            .ok_or_else(|| corrupt_state(doc, "history sequence exhausted"))?;
        if event.data.incarnation == node.event.data.incarnation {
            if node.event.generation.and_then(|g| g.checked_add(1)) != event.generation {
                return Err(corrupt_state(doc, "discontinuous journal generation"));
            }
            first = Some(self.first_generation(doc, node)?);
        }
        let sequence = event.data.sequence;
        let skip_to = sequence & (sequence - 1);
        if skip_to > 0 && skip_to < sequence - 1 {
            skip = Some(
                Journals {
                    pending: blocks,
                    ..self.journals()
                }
                .ancestor_link(doc, node, skip_to)?,
            );
        }
        let bytes = serde_json::to_vec(node).map_err(encoding)?;
        let digest = Sha256::digest(&bytes).into();
        blocks.push((digest, bytes));
        Ok(HistoryNode {
            event,
            previous: Some(digest),
            first_generation: first,
            skip,
        })
    }

    pub(crate) fn check_new_incarnation(
        &self,
        doc: &CollaborationDocumentId,
        mut node: HistoryNode,
        incarnation: &str,
    ) -> StoreResult<()> {
        loop {
            if node.event.data.incarnation == incarnation {
                return Err(StoreError::conflict(
                    "This document incarnation has already closed.",
                ));
            }
            let Some(previous) = self.previous(doc, &node)? else {
                return Ok(());
            };
            node = previous;
        }
    }

    /// Reads a page after an exclusive cursor. Pass the first page's upper
    /// cursor on subsequent reads to finish at the same generation.
    pub fn history(
        &self,
        doc: &CollaborationDocumentId,
        after: Option<&ChangeCursor>,
        through: Option<&ChangeCursor>,
        limit: NonZeroUsize,
    ) -> StoreResult<ChangePage> {
        self.page_from(doc, self.journal_head(doc)?, after, through, limit)
    }

    fn page_from(
        &self,
        doc: &CollaborationDocumentId,
        mut node: HistoryNode,
        after: Option<&ChangeCursor>,
        through: Option<&ChangeCursor>,
        limit: NonZeroUsize,
    ) -> StoreResult<ChangePage> {
        for c in after.into_iter().chain(through) {
            if c.store != self.source.as_ref()
                || c.entity != doc.entity
                || c.resource_id != doc.resource_id
            {
                return Err(StoreError::invalid_request(
                    "History cursor names another document.",
                ));
            }
        }
        if let (Some(a), Some(b)) = (after, through) {
            if a.incarnation != b.incarnation || a.generation > b.generation {
                return Err(StoreError::invalid_request("Incompatible history bounds."));
            }
        }
        let selected = through.or(after);
        let first;
        (node, first) =
            self.incarnation_head(doc, node, selected.map(|c| c.incarnation.as_str()))?;
        let head = node.event.cursor().expect("validated journal head");
        let earliest = ChangeCursor {
            generation: first,
            ..head.clone()
        };
        let upper = through.cloned().unwrap_or_else(|| head.clone());
        if selected.is_some_and(|c| c.generation > head.generation)
            || upper.generation < first
            || after.is_some_and(|c| c.generation < first)
        {
            return Err(unavailable(Some(&earliest)));
        }
        let mut records = VecDeque::new();
        if after.is_some_and(|c| c.generation == upper.generation) {
            return Ok(ChangePage {
                records: Vec::new(),
                through: upper,
                more: false,
            });
        }
        let start = after.map_or(first, |c| c.generation + 1);
        let end = upper
            .generation
            .min(start.saturating_add((limit.get() - 1) as u64));
        let end_sequence = node.event.data.sequence - (head.generation - end);
        node = self.seek(doc, node, end_sequence)?;
        for generation in (start..=end).rev() {
            if node.event.generation != Some(generation)
                || node.event.data.incarnation != head.incarnation
            {
                return Err(corrupt_state(doc, "invalid indexed journal cursor"));
            }
            if generation == start {
                records.push_front(node.event);
                break;
            }
            let previous = self
                .previous(doc, &node)?
                .ok_or_else(|| corrupt_state(doc, "missing journal predecessor"))?;
            records.push_front(node.event);
            node = previous;
        }
        Ok(ChangePage {
            more: end < upper.generation,
            records: records.into(),
            through: upper,
        })
    }

    /// The newest node of `incarnation` that `node` reaches, or `node` when
    /// none is named, with the first generation the journal holds of that
    /// node's incarnation.
    fn incarnation_head(
        &self,
        doc: &CollaborationDocumentId,
        mut node: HistoryNode,
        incarnation: Option<&str>,
    ) -> StoreResult<(HistoryNode, u64)> {
        // Jump across closed incarnations until the requested incarnation is found.
        loop {
            let first = self.first_generation(doc, &node)?;
            let count = node
                .event
                .generation
                .expect("validated journal head")
                .checked_sub(first)
                .ok_or_else(|| corrupt_state(doc, "invalid first generation"))?;
            if count >= node.event.data.sequence {
                return Err(corrupt_state(doc, "invalid incarnation length"));
            }
            if incarnation.is_none_or(|named| named == node.event.data.incarnation) {
                return Ok((node, first));
            }
            let previous = node.event.data.sequence - count - 1;
            if previous == 0 {
                return Err(unavailable(None));
            }
            node = self.seek(doc, node, previous)?;
        }
    }

    /// The change `envelope`'s journal holds for the operation
    /// `operation_id`, while the envelope retains the operation.
    pub(crate) fn change_of_operation(
        &self,
        doc: &CollaborationDocumentId,
        envelope: &DurableCollaborationEnvelope,
        operation_id: &str,
    ) -> StoreResult<Option<ChangeCursor>> {
        let retained = envelope
            .retained_operations
            .iter()
            .any(|operation| operation.operation_id == operation_id);
        let mut node = envelope.history.clone().filter(|_| retained);
        while let Some(held) = node.filter(|n| n.event.data.incarnation == envelope.incarnation) {
            if held.event.data.operation_id.as_deref() == Some(operation_id) {
                return Ok(held.event.cursor());
            }
            node = self.previous(doc, &held)?;
        }
        Ok(None)
    }

    /// The journalled change `at` is the cursor of.
    pub fn change(&self, at: &ChangeCursor) -> StoreResult<ChangeEvent> {
        if at.store != self.source.as_ref() {
            return Err(StoreError::invalid_request(
                "History cursor names another store.",
            ));
        }
        let doc = CollaborationDocumentId::new(at.entity.clone(), at.resource_id.clone());
        let (node, first) =
            self.incarnation_head(&doc, self.journal_head(&doc)?, Some(&at.incarnation))?;
        let newest = node.event.generation.expect("validated journal head");
        if at.generation < first || at.generation > newest {
            return Err(unavailable(Some(&ChangeCursor {
                generation: first,
                ..at.clone()
            })));
        }
        let sequence = node.event.data.sequence - (newest - at.generation);
        let node = self.seek(&doc, node, sequence)?;
        if node.event.cursor().as_ref() != Some(at) {
            return Err(corrupt_state(&doc, "invalid indexed journal cursor"));
        }
        Ok(node.event)
    }

    /// Replays after the cursor and follows the same incarnation. Without a
    /// cursor, follows changes accepted after the observed head.
    pub fn watch(
        &self,
        doc: &CollaborationDocumentId,
        after: Option<&ChangeCursor>,
    ) -> StoreResult<DocumentWatch> {
        let wake = self.journal_wake.subscribe();
        let head = self.journal_head(doc)?;
        let after = after
            .cloned()
            .unwrap_or_else(|| head.event.cursor().expect("validated journal head"));
        let closed = head.event.kind == ChangeKind::Deleted
            || after.incarnation != head.event.data.incarnation;
        let page = self.page_from(
            doc,
            head,
            Some(&after),
            None,
            NonZeroUsize::new(64).unwrap(),
        )?;
        let ended = closed && page.records.is_empty();
        Ok(DocumentWatch {
            service: self.clone(),
            document: doc.clone(),
            after,
            pending: page.records.into(),
            ended,
            wake,
        })
    }

    /// The last known change affecting a path at the selected generation.
    /// Address keyed sequences by item identity and positional lists by index.
    pub fn blame(
        &self,
        doc: &CollaborationDocumentId,
        path: &[ChangeSegment],
        at: Option<&ChangeCursor>,
    ) -> StoreResult<Option<ChangeEvent>> {
        let mut node = self.journal_head(doc)?;
        let bound = at
            .cloned()
            .or_else(|| node.event.cursor())
            .ok_or_else(|| corrupt_state(doc, "journal event lacks a generation"))?;
        if let Some(index) = path
            .iter()
            .position(|s| matches!(s, ChangeSegment::Index(_)))
        {
            return self.positional_blame(doc, node, &bound, path, index);
        }
        let mut reached = false;
        let mut removal = None;
        let plan = self.plans.iter().find(|p| p.name == doc.entity);
        loop {
            let event = &node.event;
            reached |= event.cursor().as_ref() == Some(&bound);
            if reached {
                if event.data.incarnation != bound.incarnation {
                    return Ok(None);
                }
                for delta in event.data.diff.iter().rev() {
                    match path_effect(plan, delta, path) {
                        Some(true) => {
                            return Ok(removal.or_else(|| {
                                (event.kind != ChangeKind::Baseline).then(|| event.clone())
                            }))
                        }
                        Some(false) => removal = Some(event.clone()),
                        None => {}
                    }
                }
                if event.kind == ChangeKind::Baseline {
                    return Ok(None);
                }
            }
            let Some(previous) = self.previous(doc, &node)? else {
                return if reached {
                    Ok(None)
                } else {
                    Err(unavailable(None))
                };
            };
            node = previous;
        }
    }

    /// Positional paths can change when an earlier element is removed. Replay the
    /// containing list to compare the requested descendant across each commit.
    fn positional_blame(
        &self,
        doc: &CollaborationDocumentId,
        head: HistoryNode,
        through: &ChangeCursor,
        path: &[ChangeSegment],
        index: usize,
    ) -> StoreResult<Option<ChangeEvent>> {
        let plan = self.plans.iter().find(|p| p.name == doc.entity);
        for (offset, segment) in path.iter().enumerate().skip(index) {
            if matches!(segment, ChangeSegment::Index(_))
                && keyed_sequence(plan, &path[..offset]).is_some()
            {
                return Err(keyed_index(offset));
            }
        }
        let list_path = &path[..index];
        let mut list = Value::Null;
        let mut last = None;
        let mut after = None;
        loop {
            let page = self.page_from(
                doc,
                head.clone(),
                after.as_ref(),
                Some(through),
                NonZeroUsize::new(64).unwrap(),
            )?;
            for event in page.records {
                let before = path_value(plan, &list, path, index).cloned();
                for delta in &event.data.diff {
                    // Retained history can outlive the plan that produced these item edits.
                    if matches!(
                        delta.path.strip_prefix(list_path),
                        Some([ChangeSegment::Item(_), ..])
                    ) {
                        return Err(keyed_index(index));
                    }
                    if !list_path.starts_with(&delta.path) {
                        continue;
                    }
                    match &delta.operation {
                        ChangeOperation::Set { value }
                        | ChangeOperation::InsertItem { value, .. } => {
                            list = path_value(plan, value, list_path, delta.path.len())
                                .cloned()
                                .unwrap_or(Value::Null);
                        }
                        ChangeOperation::Remove => list = Value::Null,
                        ChangeOperation::Splice {
                            start,
                            delete,
                            insert,
                            length,
                        } if delta.path == list_path => {
                            let items = list
                                .as_array_mut()
                                .ok_or_else(|| corrupt_state(doc, "splice requires an array"))?;
                            let end = start
                                .checked_add(*delete)
                                .filter(|end| *end <= items.len())
                                .ok_or_else(|| corrupt_state(doc, "splice exceeds array bounds"))?;
                            items.splice(*start..end, insert.iter().cloned());
                            if items.len() != *length {
                                return Err(corrupt_state(doc, "invalid splice length"));
                            }
                        }
                        _ => {}
                    }
                }
                after = event.cursor();
                if event.kind != ChangeKind::Baseline
                    && before.as_ref() != path_value(plan, &list, path, index)
                {
                    last = Some(event);
                }
            }
            if !page.more {
                return Ok(last);
            }
        }
    }

    /// Replaces `doc`'s envelope with a tombstone that holds `node`, its
    /// terminal event, if the stored version is still `version`.
    /// `journalled` names each event the tombstone adds to the journal.
    pub(crate) fn write_tombstone(
        &self,
        doc: &CollaborationDocumentId,
        version: &str,
        node: HistoryNode,
        removed: Option<Removed>,
        journalled: &[JournalPosition],
        blocks: &[HistoryBlock],
    ) -> StoreResult<bool> {
        let _admitted = self.admission.admit()?;
        let bytes = serde_json::to_vec(&Tombstone {
            deleted_history: node.clone(),
            envelope_version: ENVELOPE_VERSION,
            removed,
        })
        .map_err(encoding)?;
        if write_one(
            self.storage.as_ref(),
            doc,
            Some(version),
            &bytes,
            journalled,
            blocks,
        )?
        .is_none()
        {
            return Ok(false);
        }
        self.residency.forget(&self.storage.source(doc));
        self.publish_change(std::slice::from_ref(&node.event));
        Ok(true)
    }

    /// Announces `change`, the events of one change, once the store holds
    /// it.
    pub(crate) fn publish_change(&self, change: &[ChangeEvent]) {
        self.journal_wake.send_replace(());
        self.changes.announce(change);
    }
}

/// Whether the edit establishes presence or absence at the requested path.
/// An ancestor removal is attributed when an earlier event establishes that the path existed.
fn path_effect(
    plan: Option<&GeneratedCollaborationEntitySpec>,
    delta: &ChangeDelta,
    path: &[ChangeSegment],
) -> Option<bool> {
    if delta.path.len() > path.len() && delta.path.starts_with(path) {
        return Some(true);
    }
    let suffix = path.strip_prefix(delta.path.as_slice())?;
    match &delta.operation {
        ChangeOperation::MoveItem { .. } => suffix.is_empty().then_some(true),
        ChangeOperation::Remove => Some(false),
        ChangeOperation::Text { .. } => suffix.is_empty().then_some(true),
        ChangeOperation::Set { value } | ChangeOperation::InsertItem { value, .. } => {
            Some(path_value(plan, value, path, delta.path.len()).is_some())
        }
        ChangeOperation::Splice { .. } => suffix.is_empty().then_some(true),
    }
}

fn keyed_sequence(
    plan: Option<&GeneratedCollaborationEntitySpec>,
    path: &[ChangeSegment],
) -> Option<&'static GeneratedCollaborationFieldSpec> {
    plan?.fields.iter().find(|field| {
        field.storage_kind.holds_keyed_items()
            && field
                .path
                .split('.')
                .eq(path.iter().map(|segment| match segment {
                    ChangeSegment::Field(name) => name.as_str(),
                    ChangeSegment::Item(_) | ChangeSegment::Index(_) => "*",
                }))
    })
}

fn keyed_index(offset: usize) -> StoreError {
    StoreError::invalid_request(format!(
        "Blame path segment {offset} must name a keyed sequence item by identity."
    ))
}

fn path_value<'a>(
    plan: Option<&GeneratedCollaborationEntitySpec>,
    mut value: &'a Value,
    path: &[ChangeSegment],
    from: usize,
) -> Option<&'a Value> {
    for (offset, segment) in path[from..].iter().enumerate() {
        let next = match segment {
            ChangeSegment::Field(key) => value.get(key),
            ChangeSegment::Index(index) => value.get(*index),
            ChangeSegment::Item(id) => {
                let key = keyed_sequence(plan, &path[..from + offset])
                    .and_then(|field| field.identity_path);
                key.and_then(|key| {
                    value.as_array()?.iter().find(|v| {
                        key.split('.')
                            .try_fold(*v, |item, part| item.get(part))
                            .and_then(Value::as_str)
                            == Some(id.as_str())
                    })
                })
            }
        };
        value = next?;
    }
    Some(value)
}

fn unavailable(earliest: Option<&ChangeCursor>) -> StoreError {
    StoreError::not_found("Document history is unavailable at this cursor.")
        .with_data(serde_json::json!({"code":"history_unavailable","earliest":earliest}))
}
