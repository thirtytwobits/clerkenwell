//! A copy of a store kept in another storage: every envelope the store holds,
//! with the journal blocks each envelope's journal continues in. A copy is
//! of the store under its own name or under another.
use super::*;
use clerkenwell_events::StoreCursor;
use std::collections::HashSet;
use std::num::NonZeroUsize;

/// How many entries of the change log a copy reads at once.
const PAGE: NonZeroUsize = NonZeroUsize::new(256).unwrap();

fn moved(document: &CollaborationDocumentId) -> StoreError {
    StoreError::conflict(format!(
        "Another writer changed {}/{} in the target while the copy wrote it.",
        document.entity, document.resource_id
    ))
}

fn held(document: &CollaborationDocumentId) -> StoreError {
    StoreError::conflict(format!(
        "The target already holds {}/{}.",
        document.entity, document.resource_id
    ))
}

/// What the envelope `storage` keeps at `source` says of itself: the document
/// it is of, which `storage` keeps at `source`, and the head of the
/// document's journal when the envelope holds one. Bytes that name no
/// document, or a document `storage` keeps elsewhere, are refused.
fn identified(
    storage: &dyn CollaborationStoragePort,
    source: &str,
    bytes: &[u8],
) -> StoreResult<(CollaborationDocumentId, Option<history::HistoryNode>)> {
    history::identify(bytes)
        .filter(|(document, _)| storage.source(document) == source)
        .ok_or_else(|| {
            StoreError::internal(format!(
                "Collaboration state at {source} does not name the document it is kept as."
            ))
            .with_data(serde_json::json!({"code": "collaboration_state_corrupt"}))
        })
}

/// The document the envelope `storage` keeps at `source` is of: the document
/// the envelope names, which `storage` keeps at `source`.
pub(super) fn named(
    storage: &dyn CollaborationStoragePort,
    source: &str,
    bytes: &[u8],
) -> StoreResult<CollaborationDocumentId> {
    identified(storage, source, bytes).map(|(document, _)| document)
}

impl CollaborationService {
    /// Brings `target` to what this store holds, and returns the position in
    /// this store's change log the copy has reached: `target` then holds
    /// each envelope as this store held it at that position.
    ///
    /// With a cursor, which an earlier copy to `target` returned, copies
    /// each document the change log names after it. Without one, copies
    /// every document this store holds and removes from `target` each
    /// document this store does not hold.
    ///
    /// For each document, the copy supplies the missing journal blocks
    /// with the envelope, so `target` at no point
    /// holds an envelope whose journal it lacks. An envelope of this store
    /// that does not name its document is refused, and `target` keeps what it
    /// held for that document. A copy that fails is run
    /// again from the cursor it was given, and settles each document
    /// `target` already holds as this store does. Each envelope the copy keeps logs,
    /// in `target`'s change log, the journal events the envelope adds to
    /// `target`. A service opened on `target` under this store's name serves
    /// what this store serves. `target` has no other writer while the copy
    /// runs.
    pub fn copy_to(
        &self,
        target: &dyn CollaborationStoragePort,
        after: Option<&StoreCursor>,
    ) -> StoreResult<StoreCursor> {
        let mut reached = match after {
            Some(after) => after.clone(),
            None => {
                // Read before the documents are, so the copy then follows
                // every change made while it read them.
                let end = self.log_cursor(self.log_end()?);
                self.copy_every_document(target)?;
                end
            }
        };
        // An envelope is read after the entry that names it, so once a read
        // of the log finds no later entry, `target` holds each envelope as
        // this store held it at the last entry read.
        loop {
            let page = self.change_log(Some(&reached), PAGE)?;
            let Some(last) = page.last() else {
                return Ok(reached);
            };
            let mut copied = HashSet::new();
            for entry in &page {
                if copied.insert(&entry.document) {
                    self.copy_document(target, &entry.document)?;
                }
            }
            reached = last.cursor.clone();
        }
    }

    /// Copies every document this store holds into `target` as a store named
    /// `name` holds it: each event of the document's journal names `name`
    /// as its source, and is otherwise the event this store holds. A service
    /// opened on `target` under `name` serves the accepted state, the
    /// journal, the attribution and the proposals of each document this
    /// store holds, and journals its own changes after them.
    ///
    /// For each document, the copy supplies the journal's blocks
    /// with the envelope, so `target` at no point holds an envelope
    /// whose journal it lacks. Each envelope the copy keeps logs, in
    /// `target`'s change log, every event of its journal. A document `target`
    /// already holds is refused, and `target` keeps what it held for that
    /// document. An envelope of this store that does not name its document
    /// is refused.
    pub fn copy_as(&self, target: &dyn CollaborationStoragePort, name: &str) -> StoreResult<()> {
        for plan in self.plans {
            for source in self.storage.sources(plan.name)? {
                let Some(kept) = self.storage.read(&source)? else {
                    continue;
                };
                let (document, head) = identified(self.storage.as_ref(), &source, &kept.bytes)?;
                let (bytes, journal) = match head {
                    Some(head) => {
                        let (head, journal) = self.journal_as(&document, &head, name)?;
                        let bytes = history::with_head(&document, &source, &kept.bytes, head)?;
                        (bytes, journal)
                    }
                    None => (kept.bytes, history::JournalSince::default()),
                };
                write_one(
                    target,
                    &document,
                    None,
                    &bytes,
                    &journal.events,
                    &journal.blocks,
                )?
                .ok_or_else(|| held(&document))?;
            }
        }
        Ok(())
    }

    /// Copies every document this store holds, and removes from `target`
    /// each document this store does not hold.
    fn copy_every_document(&self, target: &dyn CollaborationStoragePort) -> StoreResult<()> {
        for plan in self.plans {
            for source in self.storage.sources(plan.name)? {
                if let Some(kept) = self.storage.read(&source)? {
                    let document = named(self.storage.as_ref(), &source, &kept.bytes)?;
                    self.copy_document(target, &document)?;
                }
            }
            for source in target.sources(plan.name)? {
                if let Some(copied) = target.read(&source)? {
                    self.copy_document(target, &named(target, &source, &copied.bytes)?)?;
                }
            }
        }
        Ok(())
    }

    /// Brings `target`'s envelope of `document` to this store's.
    fn copy_document(
        &self,
        target: &dyn CollaborationStoragePort,
        document: &CollaborationDocumentId,
    ) -> StoreResult<()> {
        let source = self.storage.source(document);
        let kept = self.storage.read(&source)?;
        let copied = target.read(&target.source(document))?;
        let version = copied.as_ref().map(|copied| copied.version.as_str());
        // A target that already holds what the copy would write may hold it
        // from a write that failed before it was durable, so the copy
        // settles the document in place of the write.
        let Some(kept) = kept else {
            return match version {
                Some(version) if !target.compare_and_remove(document, version)? => {
                    Err(moved(document))
                }
                Some(_) => Ok(()),
                None => target.settle(document),
            };
        };
        let (_, head) = identified(self.storage.as_ref(), &source, &kept.bytes)?;
        if copied.as_ref().map(|copied| &copied.bytes) == Some(&kept.bytes) {
            return target.settle(document);
        }
        let known = copied
            .as_ref()
            .and_then(|copied| history::identify(&copied.bytes))
            .and_then(|(_, head)| head);
        let since = match head {
            Some(head) => {
                self.journal_since(document, &head, known.as_ref().map(|known| &known.event))?
            }
            None => history::JournalSince::default(),
        };
        write_one(
            target,
            document,
            version,
            &kept.bytes,
            &since.events,
            &since.blocks,
        )?
        .map(|_| ())
        .ok_or_else(|| moved(document))
    }
}
