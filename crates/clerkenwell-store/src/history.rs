//! The accepted document and its newest event share one conditional write.
//! Earlier events are immutable, checksummed blocks reachable from that head.
use super::*;
use clerkenwell_events::{ChangeCursor, ChangeDelta, ChangeOperation, ChangeSegment};
use schemars::JsonSchema;
use std::collections::VecDeque;
use std::num::NonZeroUsize;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct HistoryNode {
    pub event: ChangeEvent,
    previous: Option<[u8; 32]>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Tombstone {
    deleted_history: HistoryNode,
    envelope_version: u32,
}

pub(crate) fn deleted_head(bytes: &[u8]) -> StoreResult<Option<HistoryNode>> {
    let Ok(tombstone) = serde_json::from_slice::<Tombstone>(bytes) else {
        return Ok(None);
    };
    if tombstone.envelope_version != ENVELOPE_VERSION
        || tombstone.deleted_history.event.kind != ChangeKind::Deleted
    {
        return Err(StoreError::internal("Invalid collaboration tombstone."));
    }
    Ok(Some(tombstone.deleted_history))
}

fn encoding(error: serde_json::Error) -> StoreError {
    StoreError::internal(error.to_string())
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
            let page = self.service.history(
                &self.document,
                Some(&self.after),
                None,
                NonZeroUsize::new(64).unwrap(),
            )?;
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

impl CollaborationService {
    fn journal_head(&self, doc: &CollaborationDocumentId) -> StoreResult<HistoryNode> {
        let source = self.storage.source(doc);
        let stored = self
            .storage
            .read(&source)?
            .ok_or_else(|| missing_state(doc))?;
        let node = if let Some(head) = deleted_head(&stored.bytes)? {
            head
        } else {
            let envelope = parse_envelope(Some(doc), &source, &stored.bytes)?;
            let node = envelope.history.ok_or_else(|| unavailable(None))?;
            if node.event.generation != Some(envelope.generation)
                || node.event.data.incarnation != envelope.incarnation
                || node.event.kind == ChangeKind::Deleted
            {
                return Err(corrupt_state(
                    doc,
                    "journal head disagrees with the accepted document",
                ));
            }
            node
        };
        self.validate_node(doc, &node)?;
        Ok(node)
    }

    fn validate_node(&self, doc: &CollaborationDocumentId, node: &HistoryNode) -> StoreResult<()> {
        let event = &node.event;
        if event.source != self.source.as_ref()
            || event.data.entity != doc.entity
            || event.data.resource_id != doc.resource_id
            || event.data.incarnation.is_empty()
            || event.generation.is_none()
            || event.data.sequence == 0
        {
            return Err(corrupt_state(
                doc,
                "journal record has an invalid document cursor",
            ));
        }
        Ok(())
    }

    fn previous(
        &self,
        doc: &CollaborationDocumentId,
        node: &HistoryNode,
    ) -> StoreResult<Option<HistoryNode>> {
        let Some(digest) = node.previous else {
            return Ok(None);
        };
        let bytes = self.storage.history_block(doc, digest)?;
        if Sha256::digest(&bytes)[..] != digest {
            return Err(corrupt_state(doc, "history checksum mismatch"));
        }
        let previous: HistoryNode =
            serde_json::from_slice(&bytes).map_err(|e| corrupt_state(doc, e.to_string()))?;
        self.validate_node(doc, &previous)?;
        if previous.event.data.sequence.checked_add(1) != Some(node.event.data.sequence) {
            return Err(corrupt_state(doc, "discontinuous history sequence"));
        }
        Ok(Some(previous))
    }

    pub(crate) fn append_node(
        &self,
        doc: &CollaborationDocumentId,
        previous: Option<&HistoryNode>,
        mut event: ChangeEvent,
    ) -> StoreResult<HistoryNode> {
        let mut link = None;
        if let Some(node) = previous {
            self.validate_node(doc, node)?;
            event.data.sequence = node
                .event
                .data
                .sequence
                .checked_add(1)
                .ok_or_else(|| corrupt_state(doc, "history sequence exhausted"))?;
            let bytes = serde_json::to_vec(node).map_err(encoding)?;
            let digest = Sha256::digest(&bytes).into();
            self.storage.stage_history(doc, digest, &bytes)?;
            link = Some(digest);
        } else {
            event.data.sequence = 1;
        }
        Ok(HistoryNode {
            event,
            previous: link,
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
        let incarnation = through.or(after).map_or_else(
            || node.event.data.incarnation.clone(),
            |c| c.incarnation.clone(),
        );
        let mut upper = None;
        let mut earliest = None;
        let mut records = VecDeque::new();
        let mut more = false;
        let mut found = after.is_none();
        loop {
            let event = &node.event;
            let cursor = event
                .cursor()
                .ok_or_else(|| corrupt_state(doc, "journal event lacks a generation"))?;
            if cursor.incarnation == incarnation {
                earliest = Some(cursor.clone());
                if upper.is_none() && through.is_none_or(|bound| bound == &cursor) {
                    upper = Some(cursor.clone())
                }
                if upper.is_some() {
                    if after == Some(&cursor) {
                        found = true;
                        break;
                    }
                    if after.is_some_and(|c| cursor.generation < c.generation) {
                        break;
                    }
                    if records.len() == limit.get() {
                        records.pop_back();
                        more = true;
                    }
                    records.push_front(event.clone());
                }
            } else if upper.is_some() {
                break;
            }
            let Some(previous) = self.previous(doc, &node)? else {
                break;
            };
            node = previous;
        }
        let upper = upper.ok_or_else(|| unavailable(earliest.as_ref()))?;
        if !found {
            return Err(unavailable(earliest.as_ref()));
        }
        Ok(ChangePage {
            records: records.into(),
            through: upper,
            more,
        })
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

    pub(crate) fn write_tombstone(
        &self,
        doc: &CollaborationDocumentId,
        version: &str,
        node: HistoryNode,
    ) -> StoreResult<bool> {
        let bytes = serde_json::to_vec(&Tombstone {
            deleted_history: node.clone(),
            envelope_version: ENVELOPE_VERSION,
        })
        .map_err(encoding)?;
        if self
            .storage
            .compare_and_swap(doc, Some(version), &bytes)?
            .is_none()
        {
            return Ok(false);
        }
        self.residency.forget(&self.storage.source(doc));
        self.publish_change(&node.event);
        Ok(true)
    }

    pub(crate) fn publish_change(&self, event: &ChangeEvent) {
        self.journal_wake.send_replace(());
        self.changes.announce(event);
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
            Some(path_exists(plan, value, path, delta.path.len()))
        }
        ChangeOperation::Splice {
            start,
            delete,
            insert,
            length,
        } => {
            let Some((first, _)) = suffix.split_first() else {
                return Some(true);
            };
            let ChangeSegment::Index(index) = first else {
                return None;
            };
            let offset = index.checked_sub(*start)?;
            if let Some(value) = insert.get(offset) {
                return Some(path_exists(plan, value, path, delta.path.len() + 1));
            }
            if *delete == insert.len() {
                return None;
            }
            if *index < *length {
                return Some(true);
            }
            (*index < length - insert.len() + delete).then_some(false)
        }
    }
}

fn path_exists(
    plan: Option<&GeneratedCollaborationEntitySpec>,
    mut value: &Value,
    path: &[ChangeSegment],
    from: usize,
) -> bool {
    for (offset, segment) in path[from..].iter().enumerate() {
        let next = match segment {
            ChangeSegment::Field(key) => value.get(key),
            ChangeSegment::Index(index) => value.get(*index),
            ChangeSegment::Item(id) => {
                let key = plan
                    .and_then(|plan| {
                        plan.fields.iter().find(|field| {
                            field.path.split('.').eq(path[..from + offset].iter().map(
                                |s| match s {
                                    ChangeSegment::Field(name) => name.as_str(),
                                    _ => "*",
                                },
                            ))
                        })
                    })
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
        let Some(next) = next else { return false };
        value = next;
    }
    true
}

fn unavailable(earliest: Option<&ChangeCursor>) -> StoreError {
    StoreError::not_found("Document history is unavailable at this cursor.")
        .with_data(serde_json::json!({"code":"history_unavailable","earliest":earliest}))
}
