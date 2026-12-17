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
    history: Vec<HistoryBlock>,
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
    // A declared write set is read once per attempt. Its versions are
    // checked together by the underlying adapter at publication.
    bases: HashMap<String, Option<StoredEnvelope>>,
    // Independent first hops in the journals of the declared documents.
    history: HashMap<(CollaborationDocumentId, [u8; 32]), Vec<u8>>,
}

impl ChangeStorage {
    fn writes(&self) -> std::sync::MutexGuard<'_, Writes> {
        self.writes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn base(&self, source: &str) -> StoreResult<Option<StoredEnvelope>> {
        match self.bases.get(source) {
            Some(base) => Ok(base.clone()),
            None => self.storage.read(source),
        }
    }

    /// Writes what the change wrote to the store's storage, over the version
    /// it first read each document at, and returns whether the storage kept
    /// it. A document the change made and then removed is not written.
    fn commit(
        &self,
        service: &CollaborationService,
        within: &CollaborationService,
    ) -> StoreResult<bool> {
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
                    history: &written.history,
                }),
                (None, Some(base)) => Some(EnvelopeWrite::Remove {
                    document: &written.document,
                    expected: base,
                }),
                (None, None) => None,
            })
            .collect();
        // Cached inputs are safe only when every one is fenced by the CAS.
        if !self.bases.is_empty()
            && parts
                .iter()
                .filter(|write| {
                    self.bases
                        .contains_key(&self.storage.source(write.document()))
                })
                .count()
                != self.bases.len()
        {
            return Err(StoreError::invalid_request(
                "The change did not write every declared document.",
            ));
        }
        if parts.is_empty() {
            return Ok(true);
        }
        let Some(versions) = self.storage.compare_and_write(&parts)? else {
            return Ok(false);
        };
        if versions.len() != parts.len() {
            return Err(StoreError::internal("Incomplete write receipt."));
        }
        for (write, version) in parts.iter().zip(versions) {
            let source = self.storage.source(write.document());
            if let (Some(version), Some(resident)) = (version, within.residency.get(&source)) {
                if self.bases.contains_key(&source)
                    && writes.written[writes.places[&source]]
                        .kept
                        .as_ref()
                        .is_some_and(|row| row.version == resident.version)
                {
                    let published = Resident::new(
                        version,
                        None,
                        resident.envelope.clone(),
                        resident.accepted.peers.clone(),
                    );
                    service.residency.hold(&source, Arc::new(published));
                    continue;
                }
            }
            service.residency.forget(&source);
        }
        Ok(true)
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

    fn entities(&self) -> StoreResult<Vec<String>> {
        let mut entities: BTreeSet<String> = self.storage.entities()?.into_iter().collect();
        entities.extend(
            self.writes()
                .written
                .iter()
                .map(|written| written.document.entity.clone()),
        );
        let mut held = Vec::new();
        for entity in entities {
            if !self.sources(&entity)?.is_empty() {
                held.push(entity);
            }
        }
        Ok(held)
    }

    fn read(&self, source: &str) -> StoreResult<Option<StoredEnvelope>> {
        let writes = self.writes();
        match writes.places.get(source) {
            Some(place) => Ok(writes.written[*place].kept.clone()),
            None => self.base(source),
        }
    }

    /// The store's stamp of a document the change has not written. A reader
    /// reads the bytes of a document it has.
    fn stamp(&self, source: &str) -> StoreResult<Option<String>> {
        if self.writes().places.contains_key(source) {
            return Ok(None);
        }
        if self.bases.contains_key(source) {
            return Ok(Some("base".into()));
        }
        self.storage.stamp(source)
    }

    fn compare_and_write(
        &self,
        writes: &[EnvelopeWrite<'_>],
    ) -> StoreResult<Option<Vec<Option<String>>>> {
        EnvelopeWrite::validate_history(writes)?;
        let mut held = self.writes();
        let mut bases = Vec::with_capacity(writes.len());
        for write in writes {
            let source = self.storage.source(write.document());
            let current = match held.places.get(&source) {
                Some(place) => held.written[*place]
                    .kept
                    .as_ref()
                    .map(|kept| kept.version.clone()),
                None => self.base(&source)?.map(|stored| stored.version),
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
                    written.history.extend_from_slice(write.history());
                }
                None => {
                    let place = held.written.len();
                    held.written.push(Written {
                        document: write.document().clone(),
                        base,
                        kept,
                        changes,
                        history: write.history().to_vec(),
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
    ) -> StoreResult<Option<Vec<u8>>> {
        let writes = self.writes();
        if let Some(place) = writes.places.get(&self.storage.source(document)) {
            if let Some((_, bytes)) = writes.written[*place]
                .history
                .iter()
                .find(|(key, _)| *key == digest)
            {
                return Ok(Some(bytes.clone()));
            }
        }
        drop(writes);
        if let Some(bytes) = self.history.get(&(document.clone(), digest)) {
            return Ok(Some(bytes.clone()));
        }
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

    fn settle(&self, document: &CollaborationDocumentId) -> StoreResult<()> {
        self.storage.settle(document)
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
        self.write_together(&[], work)
    }

    /// Like [Self::together], with a declared set of documents that every
    /// successful attempt must write. The first attempt may work from held
    /// versions. Storage compares each version before publishing anything.
    /// Retries read fresh bases in one request. Work must tolerate a stale
    /// input, may be repeated and must have no external side effects.
    pub fn write_together<T, E: From<StoreError>>(
        &self,
        documents: &[CollaborationDocumentId],
        work: impl Fn(&CollaborationService) -> Result<T, E>,
    ) -> Result<T, E> {
        let _admitted = self.admission.admit()?;
        let sources: Vec<_> = documents
            .iter()
            .map(|doc| self.storage.source(doc))
            .collect();
        for attempt in 0..self.policy.attempts.get() {
            if attempt > 0 {
                self.pause_before_attempt(attempt);
            }
            let mut bases = HashMap::new();
            let mut missing = Vec::new();
            let mut links = Vec::new();
            for (source, document) in sources.iter().zip(documents) {
                if let Some(held) = self.residency.get(source).filter(|_| attempt == 0) {
                    if let Some(digest) = held
                        .envelope
                        .history
                        .as_ref()
                        .and_then(history::HistoryNode::append_read)
                    {
                        links.push((document, digest));
                    }
                    bases.insert(
                        source.clone(),
                        Some(StoredEnvelope {
                            version: held.version.clone(),
                            bytes: encode_envelope(&held.envelope)?,
                        }),
                    );
                } else {
                    missing.push(source.clone());
                }
            }
            if !missing.is_empty() {
                let rows = self.storage.read_many(&missing)?;
                if rows.len() != missing.len() {
                    return Err(StoreError::internal("Incomplete envelope batch.").into());
                }
                bases.extend(missing.into_iter().zip(rows));
            }
            let mut history = HashMap::new();
            if links.len() > 1 {
                let blocks = self.storage.history_blocks(&links)?;
                if blocks.len() != links.len() {
                    return Err(StoreError::internal("Incomplete history batch.").into());
                }
                for ((doc, digest), bytes) in links.into_iter().zip(blocks) {
                    history.insert((doc.clone(), digest), bytes);
                }
            }
            let storage = Arc::new(ChangeStorage {
                history,
                bases,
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
            if !storage.commit(self, &within)? {
                for source in &sources {
                    self.residency.forget(source);
                }
                continue;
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
