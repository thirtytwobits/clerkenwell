//! A change to several documents of one store, committed as one write.
//!
//! [`CollaborationService::together`] runs a closure against a service whose
//! storage port holds what the closure's commits write until the closure
//! returns. The port answers each read with what the closure has written, and
//! the store's storage otherwise. The change is then one
//! [`compare_and_write`](CollaborationStoragePort::compare_and_write) of each
//! document the closure wrote, expecting the version the closure's first
//! commit to the document was made over, and the change feed announces the
//! change's events together.

use super::*;
use std::sync::Mutex;

/// What a change has written of one document.
#[derive(Debug)]
struct Written {
    document: CollaborationDocumentId,
    /// The version of the store's storage the change's first commit to the
    /// document was made over, which its write expects: `None` when the
    /// storage held none.
    base: Option<String>,
    /// The envelope the change leaves, and the version the change's own reads
    /// name it by: `None` when the change removes the envelope.
    kept: Option<StoredEnvelope>,
    /// The position of each change the document's journal took, in order.
    changes: Vec<JournalPosition>,
}

#[derive(Debug, Default)]
struct Writes {
    /// Each document the change wrote, in the order it first wrote them.
    written: Vec<Written>,
    /// The place of each source's document in `written`.
    places: HashMap<String, usize>,
    /// How many versions the change has given.
    given: u64,
}

/// A storage port that holds a change's writes over the store's storage.
#[derive(Debug)]
struct ChangeStorage {
    storage: Arc<dyn CollaborationStoragePort>,
    writes: Mutex<Writes>,
}

impl ChangeStorage {
    fn writes(&self) -> std::sync::MutexGuard<'_, Writes> {
        self.writes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The source of each document the change wrote.
    fn sources(&self) -> Vec<String> {
        self.writes().places.keys().cloned().collect()
    }

    /// Writes what the change wrote to the store's storage, over the version
    /// it first read each document at, and returns whether the storage kept
    /// it. A document the change made and then removed is not written.
    fn commit(&self) -> StoreResult<bool> {
        let writes = self.writes();
        let parts: Vec<EnvelopeWrite<'_>> = writes
            .written
            .iter()
            .filter_map(|written| match (&written.kept, &written.base) {
                (Some(kept), base) => Some(EnvelopeWrite::Keep {
                    document: &written.document,
                    expected: base.as_deref(),
                    bytes: &kept.bytes,
                    changes: &written.changes,
                }),
                (None, Some(base)) => Some(EnvelopeWrite::Remove {
                    document: &written.document,
                    expected: base,
                }),
                (None, None) => None,
            })
            .collect();
        if parts.is_empty() {
            return Ok(true);
        }
        Ok(self.storage.compare_and_write(&parts)?.is_some())
    }
}

impl CollaborationStoragePort for ChangeStorage {
    fn source(&self, document: &CollaborationDocumentId) -> String {
        self.storage.source(document)
    }

    fn sources(&self, entity: &str) -> StoreResult<Vec<String>> {
        let mut sources: BTreeSet<String> = self.storage.sources(entity)?.into_iter().collect();
        for written in &self.writes().written {
            if written.document.entity != entity {
                continue;
            }
            let source = self.storage.source(&written.document);
            match written.kept {
                Some(_) => sources.insert(source),
                None => sources.remove(&source),
            };
        }
        Ok(sources.into_iter().collect())
    }

    fn read(&self, source: &str) -> StoreResult<Option<StoredEnvelope>> {
        let writes = self.writes();
        match writes.places.get(source) {
            Some(place) => Ok(writes.written[*place].kept.clone()),
            None => self.storage.read(source),
        }
    }

    /// The store's stamp of a document the change has not written. A reader
    /// reads the bytes of a document it has.
    fn stamp(&self, source: &str) -> StoreResult<Option<String>> {
        if self.writes().places.contains_key(source) {
            return Ok(None);
        }
        self.storage.stamp(source)
    }

    fn compare_and_write(
        &self,
        writes: &[EnvelopeWrite<'_>],
    ) -> StoreResult<Option<Vec<Option<String>>>> {
        let mut held = self.writes();
        let mut bases = Vec::with_capacity(writes.len());
        for write in writes {
            let source = self.storage.source(write.document());
            let current = match held.places.get(&source) {
                Some(place) => held.written[*place]
                    .kept
                    .as_ref()
                    .map(|kept| kept.version.clone()),
                None => self.storage.read(&source)?.map(|stored| stored.version),
            };
            if current.as_deref() != write.expected() {
                return Ok(None);
            }
            bases.push((source, current));
        }
        let mut versions = Vec::with_capacity(writes.len());
        for (write, (source, base)) in writes.iter().zip(bases) {
            let kept = write.bytes().map(|bytes| {
                held.given += 1;
                StoredEnvelope {
                    version: format!("change-{}", held.given),
                    bytes: bytes.to_vec(),
                }
            });
            versions.push(kept.as_ref().map(|kept| kept.version.clone()));
            let changes = match write {
                EnvelopeWrite::Keep { changes, .. } => changes.to_vec(),
                EnvelopeWrite::Remove { .. } => Vec::new(),
            };
            match held.places.get(&source).copied() {
                Some(place) => {
                    let written = &mut held.written[place];
                    written.kept = kept;
                    written.changes.extend(changes);
                }
                None => {
                    let place = held.written.len();
                    held.written.push(Written {
                        document: write.document().clone(),
                        base,
                        kept,
                        changes,
                    });
                    held.places.insert(source, place);
                }
            }
        }
        Ok(Some(versions))
    }

    fn change_log(&self, after: u64, limit: usize) -> StoreResult<Vec<LoggedChange>> {
        self.storage.change_log(after, limit)
    }

    fn stage_history(
        &self,
        document: &CollaborationDocumentId,
        digest: [u8; 32],
        bytes: &[u8],
    ) -> StoreResult<()> {
        self.storage.stage_history(document, digest, bytes)
    }

    fn history_block(
        &self,
        document: &CollaborationDocumentId,
        digest: [u8; 32],
    ) -> StoreResult<Vec<u8>> {
        self.storage.history_block(document, digest)
    }

    fn preserve(
        &self,
        document: &CollaborationDocumentId,
        label: &str,
        bytes: &[u8],
    ) -> StoreResult<String> {
        self.storage.preserve(document, label, bytes)
    }

    fn append_audit(&self, record: &CollaborationAuditRecord) -> StoreResult<()> {
        self.storage.append_audit(record)
    }

    fn audit(&self, query: &CollaborationAuditQuery) -> StoreResult<Vec<CollaborationAuditRecord>> {
        self.storage.audit(query)
    }

    fn discard_audit_before(&self, unix_ms: u128) -> StoreResult<usize> {
        self.storage.discard_audit_before(unix_ms)
    }
}

impl CollaborationService {
    /// Commits what `work` commits through the service it is given as one
    /// change: one write of every document `work` creates, edits, deletes or
    /// reverses, kept all or none, whose events the change feed announces
    /// together once the store holds them. `work` reads what it has
    /// committed, and otherwise the store as it stands. A change that `work`
    /// refuses writes nothing.
    ///
    /// The write expects each document at the version `work`'s first commit
    /// to it was made over. When another writer has committed to one of them
    /// since, `work` runs again, as a commit is attempted again, within the service's commit
    /// policy; a change outpaced at every attempt is refused as
    /// `collaboration_commit_contended`.
    pub fn together<T, E: From<StoreError>>(
        &self,
        work: impl Fn(&CollaborationService) -> Result<T, E>,
    ) -> Result<T, E> {
        for attempt in 0..self.policy.attempts.get() {
            if attempt > 0 {
                self.pause_before_attempt(attempt);
            }
            let storage = Arc::new(ChangeStorage {
                storage: Arc::clone(&self.storage),
                writes: Mutex::default(),
            });
            let heard: Arc<Mutex<Vec<ChangeEvent>>> = Arc::default();
            let changes = Arc::new(ChangeFeed::default());
            let hearing = Arc::clone(&heard);
            changes.listen(move |change| {
                hearing
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .extend_from_slice(change);
            });
            let within = CollaborationService {
                storage: storage.clone(),
                residency: Arc::new(Residency::new(Arc::default())),
                digests: Arc::default(),
                changes,
                journal_wake: tokio::sync::watch::Sender::new(()),
                ..self.clone()
            };
            let value = work(&within)?;
            if !storage.commit()? {
                continue;
            }
            for source in storage.sources() {
                self.residency.forget(&source);
            }
            let change = std::mem::take(
                &mut *heard
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner),
            );
            if !change.is_empty() {
                self.publish_change(&change);
            }
            return Ok(value);
        }
        self.counters
            .commit_contention
            .fetch_add(1, Ordering::Relaxed);
        Err(StoreError::conflict(
            "The documents of a change changed repeatedly while committing; the drafts were retained.",
        )
        .with_data(serde_json::json!({
            "code": "collaboration_commit_contended",
            "draft_retained": true,
        }))
        .into())
    }
}
