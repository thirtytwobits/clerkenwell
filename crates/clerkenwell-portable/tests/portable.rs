//! A portable workspace keeps a working storage and portable files in agreement:
//! it is created in unused storage under a seal, its files are written from
//! the working storage's change log without skipping a change, and a write
//! stops when another writer has changed the seal or the mark.

mod support;

use std::collections::BTreeMap;
use std::num::NonZeroUsize;
use std::sync::{Arc, Condvar, Mutex};

use clerkenwell_events::{ActorKind, ChangeEvent, Principal};
use clerkenwell_fs_kernel::clock::Moment;
use clerkenwell_fs_kernel::leases::{Lease, LeaseHolder, Leases, MemoryLeases};
use clerkenwell_fs_kernel::{DocumentId, KernelError, KernelResult};
use clerkenwell_fs_logs::{
    BlobKind, BlobKinds, BlobStore, LogStore, MemoryBlobStore, MemoryLogStore, WriteId,
};
use clerkenwell_portable::testing::{memory_files, MemorySeals, MemoryWorking};
use clerkenwell_portable::Working;
use clerkenwell_portable::{
    PortableAgreement, PortableFiles, PortableRefusal, PortableWorkspace, SealStorage,
};
use clerkenwell_store::testing::MemoryStorage;
use clerkenwell_store::{
    CollaborationAuditQuery, CollaborationAuditRecord, CollaborationDocumentId,
    CollaborationService, CollaborationStoragePort, CollaborationStores, EnvelopeWrite,
    LoggedChange, ProposalDraft, ProposalPolicy, StoreError, StoreResult, StoredEnvelope,
    WorkingStorage,
};
use support::{
    accept, append, blob, create, edit, key, note, operator, put, records, session, NOTE_PLAN,
    PLANS, POLICY,
};

fn stores() -> CollaborationStores {
    CollaborationStores::new(
        PLANS,
        POLICY,
        key(),
        clerkenwell_store::WallClock::new(|| std::time::UNIX_EPOCH),
    )
}

/// The kinds of blob the tests keep.
fn kinds() -> BlobKinds {
    BlobKinds::new([BlobKind::new("text", "txt").expect("a kind")]).expect("one kind")
}

/// What a workspace is edited in, over the working storage `local`, with log
/// documents and blobs of its own that hold nothing.
fn working(local: impl WorkingStorage + 'static) -> MemoryWorking {
    MemoryWorking::new(local, kinds())
}

/// Portable files kept in memory: the documents, the seal and the mark
/// beside them, and the log documents and blobs. Clones share all of them.
#[derive(Debug, Clone)]
struct Files {
    documents: MemoryStorage,
    seals: MemorySeals,
    logs: Arc<dyn LogStore>,
    blobs: Arc<dyn BlobStore>,
    leases: Arc<dyn Leases>,
}

impl Default for Files {
    fn default() -> Self {
        let (documents, seals) = (MemoryStorage::default(), MemorySeals::default());
        let files = memory_files(documents.clone(), seals.clone(), kinds());
        Self {
            documents,
            seals,
            logs: files.logs,
            blobs: files.blobs,
            leases: files.leases,
        }
    }
}

impl std::ops::Deref for Files {
    type Target = MemoryStorage;

    fn deref(&self) -> &MemoryStorage {
        &self.documents
    }
}

impl SealStorage for Files {
    fn seal(&self) -> StoreResult<Option<Vec<u8>>> {
        self.seals.seal()
    }

    fn compare_and_seal(&self, expected: Option<&[u8]>, bytes: &[u8]) -> StoreResult<bool> {
        self.seals.compare_and_seal(expected, bytes)
    }

    fn mark(&self) -> StoreResult<Option<Vec<u8>>> {
        self.seals.mark()
    }

    fn compare_and_mark(&self, expected: Option<&[u8]>, bytes: &[u8]) -> StoreResult<bool> {
        self.seals.compare_and_mark(expected, bytes)
    }

    fn clear_mark(&self, expected: &[u8]) -> StoreResult<bool> {
        self.seals.clear_mark(expected)
    }
}

impl From<Files> for PortableFiles {
    fn from(files: Files) -> Self {
        Self::new(
            files.documents,
            files.seals,
            files.logs,
            files.blobs,
            files.leases,
        )
    }
}

impl From<Gated> for PortableFiles {
    fn from(files: Gated) -> Self {
        let kept = files.kept.clone();
        Self::new(files.clone(), files, kept.logs, kept.blobs, kept.leases)
    }
}

fn code(error: &StoreError) -> Option<&str> {
    error.data.as_ref().and_then(|data| data["code"].as_str())
}

/// Every envelope `storage` keeps, by its source.
fn envelopes(storage: &MemoryStorage) -> BTreeMap<String, Vec<u8>> {
    storage
        .envelopes()
        .into_iter()
        .map(|(source, stored)| (source, stored.bytes))
        .collect()
}

/// The body of the note `resource_id` as `service` reads it.
fn body(service: &CollaborationService, resource_id: &str) -> Option<String> {
    let read = service
        .read_document(&NOTE_PLAN, &note(resource_id))
        .expect("read")?;
    Some(read.document["body"].as_str().expect("a body").to_owned())
}

/// A document of an entity the tests' stores have no plan for.
fn task(resource_id: &str) -> CollaborationDocumentId {
    CollaborationDocumentId::new("Task", resource_id)
}

fn agreement(store: &PortableWorkspace) -> PortableAgreement {
    store.status().expect("status").agreement
}

/// A portable store named "notes" over two memory storages, and the
/// storages.
fn notes(stores: &CollaborationStores) -> (PortableWorkspace, MemoryStorage, Files) {
    let (local, files) = (MemoryStorage::default(), Files::default());
    let store = PortableWorkspace::create(stores, "notes", working(local.clone()), files.clone())
        .expect("a store in unused storage");
    (store, local, files)
}

/// What a storage holds that a portable store reads or writes.
#[derive(Debug, PartialEq)]
struct Contents {
    envelopes: BTreeMap<String, Vec<u8>>,
    log: Vec<LoggedChange>,
    record: Option<Vec<u8>>,
    seal: Option<Vec<u8>>,
    mark: Option<Vec<u8>>,
}

/// A storage whose contents a test compares.
trait Held {
    fn held(&self) -> Contents;
}

impl Held for MemoryStorage {
    fn held(&self) -> Contents {
        Contents {
            envelopes: envelopes(self),
            log: self.change_log(0, usize::MAX).unwrap(),
            record: self.record().unwrap(),
            seal: None,
            mark: None,
        }
    }
}

impl Held for Files {
    fn held(&self) -> Contents {
        Contents {
            seal: self.seal().unwrap(),
            mark: self.mark().unwrap(),
            ..self.documents.held()
        }
    }
}

fn contents(storage: &impl Held) -> Contents {
    storage.held()
}

/// A store created in unused storage is registered under its name and
/// sealed: its files hold a seal and no mark, and no document.
#[test]
fn a_store_created_in_unused_storage_is_registered_and_sealed() {
    let stores = stores();
    let (store, _, files) = notes(&stores);

    assert_eq!(agreement(&store), PortableAgreement::Sealed);
    assert!(store.status().unwrap().failure.is_none());
    assert!(files.seal().unwrap().is_some());
    assert_eq!(files.mark().unwrap(), None);
    assert!(envelopes(&files).is_empty());

    create(store.service(), "a");
    let registered = stores.store("notes").expect("the registered store");
    assert_eq!(body(&registered, "a").as_deref(), Some("Seeded."));
}

/// Creation in storage that is in use is refused as
/// `portable_storage_in_use`, registers no store, and leaves both storages
/// holding what they held. Each case puts one thing in one storage.
#[test]
fn creation_in_used_storage_is_refused_and_changes_nothing() {
    type Use = fn(&MemoryStorage, &Files);
    let cases: [(&str, Use); 9] = [
        ("a document in the working storage", |local, _| {
            let document = note("a");
            local
                .compare_and_swap(&document, None, b"kept", &[])
                .unwrap()
                .expect("a swap over no envelope is kept");
        }),
        (
            "a document of another entity in the working storage",
            |local, _| {
                local
                    .compare_and_swap(&task("a"), None, b"kept", &[])
                    .unwrap()
                    .expect("a swap over no envelope is kept");
            },
        ),
        ("a document of another entity in the files", |_, files| {
            files
                .compare_and_swap(&task("a"), None, b"kept", &[])
                .unwrap()
                .expect("a swap over no envelope is kept");
        }),
        ("a change log in the working storage", |local, _| {
            let document = note("a");
            let version = local
                .compare_and_swap(&document, None, b"kept", &[])
                .unwrap()
                .expect("a swap over no envelope is kept");
            assert!(local.compare_and_remove(&document, &version).unwrap());
        }),
        ("a record in the working storage", |local, _| {
            assert!(local.compare_and_record(None, b"record").unwrap());
        }),
        ("a document in the files", |_, files| {
            files
                .compare_and_swap(&note("a"), None, b"kept", &[])
                .unwrap()
                .expect("a swap over no envelope is kept");
        }),
        ("a change log in the files", |_, files| {
            let document = note("a");
            let version = files
                .compare_and_swap(&document, None, b"kept", &[])
                .unwrap()
                .expect("a swap over no envelope is kept");
            assert!(files.compare_and_remove(&document, &version).unwrap());
        }),
        ("a seal in the files", |_, files| {
            assert!(files.compare_and_seal(None, b"seal").unwrap());
        }),
        ("a mark in the files", |_, files| {
            assert!(files.compare_and_mark(None, b"mark").unwrap());
        }),
    ];
    for (what, put) in cases {
        let stores = stores();
        let (local, files) = (MemoryStorage::default(), Files::default());
        put(&local, &files);
        let held = (contents(&local), contents(&files));

        let refused =
            PortableWorkspace::create(&stores, "notes", working(local.clone()), files.clone())
                .expect_err(what);

        assert_eq!(code(&refused), Some("portable_storage_in_use"), "{what}");
        assert_eq!((contents(&local), contents(&files)), held, "{what}");
        assert!(stores.store("notes").is_none(), "{what}");
    }
}

/// Creation under a name the set holds is refused, writes to neither storage
/// and leaves the name with the store that had it.
#[test]
fn creation_under_a_registered_name_is_refused_and_changes_nothing() {
    let stores = stores();
    let first = stores
        .register("notes", MemoryStorage::default())
        .expect("register");
    create(&first, "a");
    let (local, files) = (MemoryStorage::default(), Files::default());
    let held = (contents(&local), contents(&files));

    let refused =
        PortableWorkspace::create(&stores, "notes", working(local.clone()), files.clone())
            .expect_err("a registered name");

    assert_eq!(code(&refused), Some("collaboration_store_registered"));
    assert_eq!((contents(&local), contents(&files)), held);
    let kept = stores.store("notes").expect("the first store");
    assert_eq!(body(&kept, "a").as_deref(), Some("Seeded."));
}

/// Two notes committed as one change reach the files with one write, which
/// leaves the files holding each envelope the working storage holds, under
/// the working storage's mark.
#[test]
fn two_notes_committed_together_reach_the_files() {
    let stores = stores();
    let (store, local, files) = notes(&stores);
    let committed: StoreResult<()> = store.service().together(|within| {
        create(within, "a");
        create(within, "b");
        Ok(())
    });
    committed.expect("the change");
    assert_eq!(agreement(&store), PortableAgreement::Behind);

    store.write_files().expect("a write");

    assert_eq!(envelopes(&files), envelopes(&local));
    assert_eq!(envelopes(&files).len(), 2);
    assert_eq!(agreement(&store), PortableAgreement::Current);
    assert!(files.mark().unwrap().is_some());
}

/// A write of files that agree with the working storage writes nothing: the
/// sealed files stay sealed, without a mark.
#[test]
fn a_write_with_nothing_to_copy_leaves_sealed_files_sealed() {
    let stores = stores();
    let (store, _, files) = notes(&stores);
    let held = contents(&files);

    store.write_files().expect("a write");

    assert_eq!(contents(&files), held);
    assert_eq!(agreement(&store), PortableAgreement::Sealed);
}

/// The files are behind from each commit until the write after it, and
/// current after that write.
#[test]
fn the_files_are_behind_from_a_commit_until_the_next_write() {
    let stores = stores();
    let (store, local, files) = notes(&stores);
    create(store.service(), "a");
    store.write_files().expect("the first write");
    assert_eq!(agreement(&store), PortableAgreement::Current);

    edit(store.service(), "a", "edit", "Edited.");

    assert_eq!(agreement(&store), PortableAgreement::Behind);
    assert_ne!(envelopes(&files), envelopes(&local));
    store.write_files().expect("the second write");
    assert_eq!(agreement(&store), PortableAgreement::Current);
    assert_eq!(envelopes(&files), envelopes(&local));
}

/// What a [`Gated`] port does at its writes of envelopes.
#[derive(Debug, Default)]
struct Gate {
    /// Whether the next write waits to be let through.
    stall: bool,
    /// Whether a write is waiting.
    waiting: bool,
    /// How many more writes are kept before every write fails, when limited.
    allowed: Option<usize>,
    /// How many writes are inside the port, and the most there have been.
    inside: usize,
    most_inside: usize,
    /// Whether every write of the seal fails.
    fail_seals: bool,
    /// Whether the port reports no mark, whatever it keeps.
    lose_mark: bool,
    /// How many marks the port has kept.
    marks_kept: usize,
    /// Whether the next write of the record fails.
    fail_next_record: bool,
    /// How many more writes of the record are kept before every one fails,
    /// when limited.
    records_allowed: Option<usize>,
    /// Whether every removal of the mark fails.
    fail_clear_mark: bool,
    /// The files that take a mark when the port is next asked for a
    /// replacement.
    mark_on_replacement: Option<Files>,
    /// Whether the port reports that it holds no journal block.
    withhold_blocks: bool,
    /// A mark a test set aside to put back.
    mark_kept: Option<Vec<u8>>,
    /// What another writer does, and how many reads through the port's gate
    /// pass before it does it.
    late: Option<(usize, Late)>,
}

/// What another writer does while a port is read.
struct Late(Box<dyn FnOnce() + Send>);

impl std::fmt::Debug for Late {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Late")
    }
}

/// A working storage or portable files over a [`MemoryStorage`], whose writes
/// a test stalls, fails and counts.
#[derive(Debug, Clone, Default)]
struct Gated {
    kept: Files,
    gate: Arc<(Mutex<Gate>, Condvar)>,
}

impl Gated {
    /// Makes the next write of envelopes wait for [`Self::release`].
    fn stall(&self) {
        self.gate.0.lock().unwrap().stall = true;
    }

    /// Returns once a write of envelopes is waiting.
    fn wait_for_a_stalled_write(&self) {
        let (gate, moved) = &*self.gate;
        let _waiting = moved
            .wait_while(gate.lock().unwrap(), |gate| !gate.waiting)
            .unwrap();
    }

    fn release(&self) {
        let (gate, moved) = &*self.gate;
        let mut gate = gate.lock().unwrap();
        gate.stall = false;
        gate.waiting = false;
        moved.notify_all();
    }

    /// Keeps `allowed` more writes of envelopes and fails each write after
    /// them, or keeps every write when `allowed` is `None`.
    fn allow(&self, allowed: Option<usize>) {
        self.gate.0.lock().unwrap().allowed = allowed;
    }

    fn most_inside(&self) -> usize {
        self.gate.0.lock().unwrap().most_inside
    }

    fn gate(&self) -> std::sync::MutexGuard<'_, Gate> {
        self.gate.0.lock().unwrap()
    }

    /// Counts one read through the gate, and lets the other writer act when
    /// its turn has come.
    fn read_through(&self) {
        let mut gate = self.gate();
        let due = match &mut gate.late {
            Some((0, _)) => gate.late.take(),
            Some((reads, _)) => {
                *reads -= 1;
                None
            }
            None => None,
        };
        drop(gate);
        if let Some((_, Late(act))) = due {
            act();
        }
    }
}

impl CollaborationStoragePort for Gated {
    fn source(&self, document: &CollaborationDocumentId) -> String {
        self.kept.source(document)
    }

    fn sources(&self, entity: &str) -> StoreResult<Vec<String>> {
        self.read_through();
        self.kept.sources(entity)
    }

    fn entities(&self) -> StoreResult<Vec<String>> {
        self.read_through();
        self.kept.entities()
    }

    fn read(&self, source: &str) -> StoreResult<Option<StoredEnvelope>> {
        self.read_through();
        self.kept.read(source)
    }

    fn stamp(&self, source: &str) -> StoreResult<Option<String>> {
        self.kept.stamp(source)
    }

    fn compare_and_write(
        &self,
        writes: &[EnvelopeWrite<'_>],
    ) -> StoreResult<Option<Vec<Option<String>>>> {
        let (gate, moved) = &*self.gate;
        let mut held = gate.lock().unwrap();
        held.inside += 1;
        held.most_inside = held.most_inside.max(held.inside);
        if held.stall {
            held.waiting = true;
            moved.notify_all();
            held = moved.wait_while(held, |gate| gate.stall).unwrap();
        }
        let stopped = match &mut held.allowed {
            Some(0) => true,
            Some(allowed) => {
                *allowed -= 1;
                false
            }
            None => false,
        };
        drop(held);
        let written = if stopped {
            Err(StoreError::internal("The files stopped."))
        } else {
            self.kept.compare_and_write(writes)
        };
        gate.lock().unwrap().inside -= 1;
        written
    }

    fn change_log(&self, after: u64, limit: usize) -> StoreResult<Vec<LoggedChange>> {
        self.kept.change_log(after, limit)
    }

    fn stage_history(
        &self,
        document: &CollaborationDocumentId,
        digest: [u8; 32],
        bytes: &[u8],
    ) -> StoreResult<()> {
        self.kept.stage_history(document, digest, bytes)
    }

    fn history_block(
        &self,
        document: &CollaborationDocumentId,
        digest: [u8; 32],
    ) -> StoreResult<Option<Vec<u8>>> {
        if self.gate().withhold_blocks {
            return Ok(None);
        }
        self.kept.history_block(document, digest)
    }

    fn preserve(
        &self,
        document: &CollaborationDocumentId,
        label: &str,
        bytes: &[u8],
    ) -> StoreResult<String> {
        self.kept.preserve(document, label, bytes)
    }

    fn append_audit(&self, record: &CollaborationAuditRecord) -> StoreResult<()> {
        self.kept.append_audit(record)
    }

    fn audit(&self, query: &CollaborationAuditQuery) -> StoreResult<Vec<CollaborationAuditRecord>> {
        self.kept.audit(query)
    }

    fn settle(&self, document: &CollaborationDocumentId) -> StoreResult<()> {
        self.kept.settle(document)
    }

    fn discard_audit_before(&self, unix_ms: u128) -> StoreResult<usize> {
        self.kept.discard_audit_before(unix_ms)
    }
}

impl SealStorage for Gated {
    fn seal(&self) -> StoreResult<Option<Vec<u8>>> {
        self.read_through();
        self.kept.seal()
    }

    fn compare_and_seal(&self, expected: Option<&[u8]>, bytes: &[u8]) -> StoreResult<bool> {
        if self.gate().fail_seals {
            return Err(StoreError::internal("The files kept no seal."));
        }
        self.kept.compare_and_seal(expected, bytes)
    }

    fn mark(&self) -> StoreResult<Option<Vec<u8>>> {
        if self.gate().lose_mark {
            return Ok(None);
        }
        self.kept.mark()
    }

    fn compare_and_mark(&self, expected: Option<&[u8]>, bytes: &[u8]) -> StoreResult<bool> {
        let kept = self.kept.compare_and_mark(expected, bytes)?;
        self.gate().marks_kept += usize::from(kept);
        Ok(kept)
    }

    fn clear_mark(&self, expected: &[u8]) -> StoreResult<bool> {
        if self.gate().fail_clear_mark {
            return Err(StoreError::internal("The files kept their mark."));
        }
        self.kept.clear_mark(expected)
    }
}

impl WorkingStorage for Gated {
    fn identity(&self) -> StoreResult<String> {
        self.kept.identity()
    }

    fn record(&self) -> StoreResult<Option<Vec<u8>>> {
        self.read_through();
        self.kept.record()
    }

    fn compare_and_record(&self, expected: Option<&[u8]>, bytes: &[u8]) -> StoreResult<bool> {
        let mut gate = self.gate();
        let spent = gate.records_allowed == Some(0);
        if let Some(allowed) = &mut gate.records_allowed {
            *allowed = allowed.saturating_sub(1);
        }
        if std::mem::take(&mut gate.fail_next_record) || spent {
            return Err(StoreError::internal("The working storage kept no record."));
        }
        drop(gate);
        self.kept.compare_and_record(expected, bytes)
    }

    fn replacement(&self) -> StoreResult<Box<dyn WorkingStorage>> {
        if let Some(files) = self.gate().mark_on_replacement.take() {
            let held = files.mark()?;
            assert!(files.compare_and_mark(held.as_deref(), b"another writer's mark")?);
        }
        self.kept.replacement()
    }

    fn adopt(&self, expected: Option<&[u8]>, log_end: u64, record: &[u8]) -> StoreResult<bool> {
        self.read_through();
        self.kept.adopt(expected, log_end, record)
    }
}

/// A portable store named `name` over a memory working storage and gated
/// files, with the storages.
fn gated(stores: &CollaborationStores, name: &str) -> (PortableWorkspace, MemoryStorage, Gated) {
    let (local, files) = (MemoryStorage::default(), Gated::default());
    let store = PortableWorkspace::create(stores, name, working(local.clone()), files.clone())
        .expect("a store in unused storage");
    (store, local, files)
}

/// While one store's write of its files is stalled in the files, the store
/// commits an edit, and a second store commits and writes its files. Once
/// the stalled write is let through, it has copied the edit committed while
/// it was stalled.
#[test]
fn a_stalled_write_leaves_its_store_editable_and_other_stores_writing() {
    let stores = stores();
    let (first, first_local, first_files) = gated(&stores, "first");
    let (second, second_local, second_files) = gated(&stores, "second");
    create(first.service(), "a");
    first_files.stall();

    std::thread::scope(|scope| {
        let writing = scope.spawn(|| first.write_files());
        first_files.wait_for_a_stalled_write();

        edit(
            first.service(),
            "a",
            "edit",
            "Edited while the write stalled.",
        );
        create(second.service(), "b");
        second.write_files().expect("the second store's write");
        assert_eq!(envelopes(&second_files.kept), envelopes(&second_local));
        assert_eq!(agreement(&second), PortableAgreement::Current);

        first_files.release();
        writing
            .join()
            .expect("the writing thread")
            .expect("the stalled write");
    });

    assert_eq!(envelopes(&first_files.kept), envelopes(&first_local));
    assert_eq!(agreement(&first), PortableAgreement::Current);
}

/// Two writes of one store's files asked for at once run one at a time: the
/// files never have two writes of envelopes inside them. The first write is
/// stalled in the files while the second is asked for.
#[test]
fn writes_of_one_stores_files_run_one_at_a_time() {
    let stores = stores();
    let (store, local, files) = gated(&stores, "notes");
    for resource_id in ["a", "b", "c"] {
        create(store.service(), resource_id);
    }
    files.stall();

    std::thread::scope(|scope| {
        let first = scope.spawn(|| store.write_files());
        files.wait_for_a_stalled_write();
        let (asked, was_asked) = std::sync::mpsc::channel();
        let store = &store;
        let second = scope.spawn(move || {
            asked.send(()).expect("the test listens");
            store.write_files()
        });
        was_asked.recv().expect("the second write is asked for");
        files.release();
        for write in [first, second] {
            write.join().expect("the writing thread").expect("a write");
        }
    });

    assert_eq!(files.most_inside(), 1);
    assert_eq!(envelopes(&files.kept), envelopes(&local));
}

/// A write that fails part-way reports its failure in the status until a
/// write succeeds, and the write run again copies every change: the files
/// then hold each envelope the working storage holds. The files keep one
/// write of envelopes and fail the rest.
#[test]
fn a_failed_write_is_reported_until_a_write_run_again_copies_every_change() {
    let stores = stores();
    let (store, local, files) = gated(&stores, "notes");
    for resource_id in ["a", "b", "c"] {
        create(store.service(), resource_id);
    }
    files.allow(Some(1));

    let failed = store.write_files().expect_err("the files stop");

    let status = store.status().expect("status");
    assert_eq!(status.agreement, PortableAgreement::Behind);
    assert_eq!(
        status.failure.map(|failure| failure.message),
        Some(failed.message)
    );
    assert_eq!(envelopes(&files.kept).len(), 1);

    files.allow(None);
    store.write_files().expect("the write run again");

    let status = store.status().expect("status");
    assert_eq!(status.agreement, PortableAgreement::Current);
    assert!(status.failure.is_none());
    assert_eq!(envelopes(&files.kept), envelopes(&local));
}

/// A write stops with `portable_files_changed`, and writes no envelope, when
/// another writer has replaced the files' seal or mark, marked files this
/// store holds sealed, or put a document in sealed files. The status reports
/// the files as changed, with the refusal.
#[test]
fn a_write_stops_when_another_writer_changed_the_seal_or_the_mark() {
    type Change = fn(&Files);
    let cases: [(&str, bool, Change); 4] = [
        ("a replaced seal", true, |files| {
            let seal = files.seal().unwrap();
            assert!(files
                .compare_and_seal(seal.as_deref(), b"another seal")
                .unwrap());
        }),
        ("a replaced mark", true, |files| {
            let mark = files.mark().unwrap().expect("this store's mark");
            assert!(files
                .compare_and_mark(Some(&mark), b"another mark")
                .unwrap());
        }),
        ("a mark on sealed files", false, |files| {
            assert!(files.compare_and_mark(None, b"another mark").unwrap());
        }),
        ("a document delivered to sealed files", false, |files| {
            // The envelope of a note another store of the same name holds.
            let elsewhere = MemoryStorage::default();
            create(&support::open(&elsewhere), "delivered");
            let document = note("delivered");
            let delivered = elsewhere
                .read(&elsewhere.source(&document))
                .unwrap()
                .expect("the note's envelope");
            files
                .compare_and_swap(&document, None, &delivered.bytes, &[])
                .unwrap()
                .expect("a swap over no envelope is kept");
        }),
    ];
    for (what, written_before, change) in cases {
        let stores = stores();
        let (store, _, files) = notes(&stores);
        if written_before {
            create(store.service(), "a");
            store.write_files().expect("a write before the change");
        }
        change(&files);
        create(store.service(), "b");
        let held = contents(&files);

        let stopped = store.write_files().expect_err(what);

        assert_eq!(code(&stopped), Some("portable_files_changed"), "{what}");
        assert_eq!(contents(&files), held, "{what}");
        let status = store.status().expect("status");
        assert_eq!(status.agreement, PortableAgreement::Changed, "{what}");
        let failure = status.failure.expect(what);
        assert_eq!(code(&failure), Some("portable_files_changed"), "{what}");
    }
}

/// A creation whose files keep no seal fails, registers no store and leaves
/// the working storage holding what it held.
#[test]
fn a_creation_that_fails_registers_no_store() {
    let stores = stores();
    let (local, files) = (MemoryStorage::default(), Gated::default());
    files.gate().fail_seals = true;
    let held = contents(&local);

    PortableWorkspace::create(&stores, "notes", working(local.clone()), files.clone())
        .expect_err("the files keep no seal");

    assert!(stores.store("notes").is_none());
    assert_eq!(contents(&local), held);
    assert_eq!(files.kept.seal().unwrap(), None);
}

/// Files this store has marked that no longer hold a mark stop the write
/// with `portable_files_changed`, whether or not the working storage holds a
/// change to copy, and no envelope is written.
#[test]
fn a_write_stops_when_marked_files_lost_their_mark() {
    for pending in [false, true] {
        let stores = stores();
        let (store, _, files) = gated(&stores, "notes");
        create(store.service(), "a");
        store.write_files().expect("a write that marks the files");
        files.gate().lose_mark = true;
        if pending {
            create(store.service(), "b");
        }
        let held = envelopes(&files.kept);

        let stopped = store.write_files().expect_err("the files lost their mark");

        assert_eq!(code(&stopped), Some("portable_files_changed"));
        assert_eq!(envelopes(&files.kept), held);
        assert_eq!(agreement(&store), PortableAgreement::Changed);
    }
}

/// Files reported as changed are reported so until a write succeeds, and a
/// failure that is no refusal of changed files leaves the agreement the
/// working storage records. The files lose their mark, hold it again, and
/// then fail a write of envelopes.
#[test]
fn files_are_reported_as_changed_until_a_write_succeeds() {
    let stores = stores();
    let (store, _, files) = gated(&stores, "notes");
    create(store.service(), "a");
    store.write_files().expect("a write that marks the files");

    files.gate().lose_mark = true;
    store.write_files().expect_err("the files lost their mark");
    assert_eq!(agreement(&store), PortableAgreement::Changed);

    files.gate().lose_mark = false;
    store
        .write_files()
        .expect("a write of files that hold the mark");
    assert_eq!(agreement(&store), PortableAgreement::Current);

    create(store.service(), "b");
    files.allow(Some(0));
    store.write_files().expect_err("the files stop");
    let status = store.status().expect("status");
    assert_eq!(status.agreement, PortableAgreement::Behind);
    assert!(status.failure.is_some());
}

/// A write that stops after it marked the files and before the working
/// storage recorded the mark is run again, and writes the mark again before
/// it copies: the files keep the mark twice. The working storage fails one
/// write of its record.
#[test]
fn a_mark_the_record_does_not_hold_is_written_again_before_the_copy() {
    let stores = stores();
    let (local, files) = (Gated::default(), Gated::default());
    let store = PortableWorkspace::create(&stores, "notes", working(local.clone()), files.clone())
        .expect("a store in unused storage");
    create(store.service(), "a");
    local.gate().fail_next_record = true;

    store
        .write_files()
        .expect_err("the working storage keeps no record");
    assert_eq!(files.gate().marks_kept, 1);
    assert!(envelopes(&files.kept).is_empty());

    store.write_files().expect("the write run again");
    assert_eq!(files.gate().marks_kept, 2);
    assert_eq!(envelopes(&files.kept), envelopes(&local.kept));
    assert_eq!(agreement(&store), PortableAgreement::Current);
}

/// Brings `store`'s files to what its working storage holds and seals them.
fn seal(store: PortableWorkspace) -> PortableWorkspace {
    store.prepare_close().expect("sealed files").resume()
}

/// The changes `service` journals of the note `resource_id`, oldest first.
fn history(service: &CollaborationService, resource_id: &str) -> Vec<ChangeEvent> {
    service
        .history(&note(resource_id), None, None, NonZeroUsize::MAX)
        .expect("a history")
        .records
}

/// A store named "notes", made and closed on one machine: its working
/// storage and its files, which hold the note "a" as created and are sealed
/// when `sealed`, and otherwise hold the working storage's mark.
fn closed(sealed: bool) -> (MemoryStorage, Files) {
    let stores = stores();
    let (store, local, files) = notes(&stores);
    create(store.service(), "a");
    store.write_files().expect("a write");
    if sealed {
        seal(store);
    }
    (local, files)
}

/// Opens the store "notes" on a machine of its own.
fn open(
    local: impl WorkingStorage + 'static,
    files: impl Into<PortableFiles>,
) -> Result<(CollaborationStores, PortableWorkspace), PortableRefusal> {
    let stores = stores();
    let store = PortableWorkspace::open(&stores, "notes", working(local), files)?;
    Ok((stores, store))
}

/// Opening `local` on `files` is refused with `expected`, registers no
/// store and leaves both storages holding what they held.
fn refused(what: &str, local: &MemoryStorage, files: &Files, expected: &str) {
    let held = (contents(local), contents(files));
    let stores = stores();
    let refusal = PortableWorkspace::open(&stores, "notes", working(local.clone()), files.clone())
        .expect_err(what);
    assert_eq!(code(&refusal.error), Some(expected), "{what}");
    assert_eq!((contents(local), contents(files)), held, "{what}");
    assert!(stores.store("notes").is_none(), "{what}");
}

/// Sealed files alone rebuild the store in an unused working storage on
/// another machine: the store serves each document, its changes with their
/// principals and its deletions, and the files are left as they were.
#[test]
fn sealed_files_alone_rebuild_the_store_on_another_machine() {
    let first = stores();
    let (store, _, files) = notes(&first);
    for resource_id in ["a", "b"] {
        create(store.service(), resource_id);
    }
    edit(store.service(), "a", "edit", "Edited.");
    store
        .service()
        .delete(&operator(), &note("b"))
        .expect("a deletion");
    let store = seal(store);
    let changes = ["a", "b"].map(|resource_id| history(store.service(), resource_id));
    drop((store, first));
    let held = contents(&files);

    let local = MemoryStorage::default();
    let (second, opened) = open(local.clone(), files.clone()).expect("an opened store");

    assert_eq!(contents(&files), held);
    assert_eq!(agreement(&opened), PortableAgreement::Sealed);
    assert_eq!(body(opened.service(), "a").as_deref(), Some("Edited."));
    assert_eq!(body(opened.service(), "b"), None);
    assert_eq!(
        ["a", "b"].map(|resource_id| history(opened.service(), resource_id)),
        changes
    );
    assert_eq!(envelopes(&local), envelopes(&files));
    assert!(opened.service().verify_storage().unwrap().is_empty());
    let registered = second.store("notes").expect("the registered store");
    assert_eq!(body(&registered, "a").as_deref(), Some("Edited."));
}

/// A working storage that agrees with its sealed files is opened as it is:
/// neither storage changes, and the store then edits and writes its files.
#[test]
fn a_working_storage_that_agrees_with_its_files_is_reused() {
    let (local, files) = closed(true);
    let held = (contents(&local), contents(&files));

    let (_stores, store) = open(local.clone(), files.clone()).expect("an opened store");

    assert_eq!((contents(&local), contents(&files)), held);
    assert_eq!(agreement(&store), PortableAgreement::Sealed);
    edit(store.service(), "a", "edit", "Edited.");
    store.write_files().expect("a write");
    assert_eq!(envelopes(&files), envelopes(&local));
}

/// Files another machine advanced and sealed replace what a working storage
/// holds, when the working storage holds nothing the files lack.
#[test]
fn files_that_advanced_replace_a_working_storage_that_holds_nothing_they_lack() {
    let (local, files) = closed(true);
    let (_elsewhere, other) =
        open(MemoryStorage::default(), files.clone()).expect("the other machine");
    edit(other.service(), "a", "edit", "Edited elsewhere.");
    create(other.service(), "c");
    seal(other);
    let held = contents(&files);

    let (_stores, store) = open(local.clone(), files.clone()).expect("an opened store");

    assert_eq!(contents(&files), held);
    assert_eq!(envelopes(&local), envelopes(&files));
    assert_eq!(
        body(store.service(), "a").as_deref(),
        Some("Edited elsewhere.")
    );
    assert_eq!(body(store.service(), "c").as_deref(), Some("Seeded."));
    assert_eq!(agreement(&store), PortableAgreement::Sealed);
}

/// Files that change while the working storage's replacement is built from
/// them are refused, and the working storage holds what it held.
#[test]
fn files_that_change_during_the_load_leave_the_working_storage_as_it_was() {
    let (local, files) = closed(true);
    let (_elsewhere, other) =
        open(MemoryStorage::default(), files.clone()).expect("the other machine");
    edit(other.service(), "a", "edit", "Edited elsewhere.");
    seal(other);
    let held = contents(&local);
    let gated = Gated {
        kept: Files {
            documents: local.clone(),
            ..Files::default()
        },
        ..Gated::default()
    };
    gated.gate().mark_on_replacement = Some(files.clone());

    let stores = stores();
    let refusal = PortableWorkspace::open(&stores, "notes", working(gated), files.clone())
        .expect_err("files that changed");

    assert_eq!(code(&refusal.error), Some("portable_files_changed"));
    assert_eq!(contents(&local), held);
    assert!(stores.store("notes").is_none());
}

/// A working storage that committed and stopped before it wrote its files,
/// or midway through the write, is opened as it is and then brings the files
/// to what it holds.
#[test]
fn a_working_storage_that_stopped_before_or_during_a_write_resumes() {
    for kept_writes in [0, 1] {
        let first = stores();
        let (local, files) = (MemoryStorage::default(), Gated::default());
        let store =
            PortableWorkspace::create(&first, "notes", working(local.clone()), files.clone())
                .expect("a store in unused storage");
        create(store.service(), "a");
        store.write_files().expect("the first write");
        edit(store.service(), "a", "edit", "Edited.");
        create(store.service(), "b");
        files.allow(Some(kept_writes));
        store.write_files().expect_err("a write that stops");
        drop((store, first));
        files.allow(None);
        let held = contents(&local);

        let (_stores, store) = open(local.clone(), files.clone()).expect("an opened store");

        assert_eq!(contents(&local).envelopes, held.envelopes);
        assert_eq!(agreement(&store), PortableAgreement::Behind);
        store.write_files().expect("a write");
        assert_eq!(envelopes(&files.kept), envelopes(&local));
        assert_eq!(agreement(&store), PortableAgreement::Current);
    }
}

/// The leases of portable files, which stop the writes they fence when the
/// gate of the files' documents stops its writes: a fenced write takes one of
/// the writes the gate allows.
#[derive(Debug)]
struct Stopping {
    kept: MemoryLeases,
    files: Gated,
}

impl Leases for Stopping {
    fn acquire(&self, document: &DocumentId, holder: &LeaseHolder) -> KernelResult<Option<Lease>> {
        self.kept.acquire(document, holder)
    }

    fn renew(&self, lease: &Lease) -> KernelResult<Option<Lease>> {
        self.kept.renew(lease)
    }

    fn release(&self, lease: &Lease) -> KernelResult<()> {
        self.kept.release(lease)
    }

    fn fence(
        &self,
        lease: &Lease,
        write: &mut dyn FnMut() -> KernelResult<()>,
    ) -> KernelResult<()> {
        let stopped = match &mut self.files.gate().allowed {
            Some(0) => true,
            Some(allowed) => {
                *allowed -= 1;
                false
            }
            None => false,
        };
        if stopped {
            return Err(KernelError::internal("The files stopped."));
        }
        self.kept.fence(lease, write)
    }

    fn close_to_writes(&self) {
        self.kept.close_to_writes();
    }

    fn reopen_to_writes(&self) {
        self.kept.reopen_to_writes();
    }
}

/// The payload of each record of the log documents "one", "two" and "three",
/// and the bytes kept for each of `blobs` under the log document "one".
type Carried = (Vec<Option<Vec<serde_json::Value>>>, Vec<Option<Vec<u8>>>);

fn carried(
    logs: &dyn LogStore,
    kept: &dyn BlobStore,
    blobs: &[clerkenwell_fs_logs::BlobRef],
) -> Carried {
    (
        ["one", "two", "three"]
            .into_iter()
            .map(|resource| records(logs, resource))
            .collect(),
        blobs.iter().map(|named| blob(kept, "one", named)).collect(),
    )
}

/// A write of the files that stops at any one of its writes of documents,
/// log documents and blobs leaves a workspace that opens with its working
/// side as it was, and whose next write brings the files to what the working
/// side holds.
///
/// The working side changes, after a first write, in each way a write
/// carries: a note is edited and a note is created; a log document gains a
/// record that names a new blob; a log document is removed and created again
/// with fewer records, which the files replace by a removal and a creation;
/// and a log document is removed with the blob it named. The test then runs
/// the write once for each count of writes the files keep before they stop,
/// from zero upwards, each over storage of its own, until a write completes
/// with every write kept.
#[test]
fn a_write_of_the_files_stopped_at_any_of_its_writes_resumes() {
    let application = LeaseHolder::new("application");
    let mut stops = 0;
    loop {
        let (local, gated) = (MemoryStorage::default(), Gated::default());
        let leases: Arc<dyn Leases> = Arc::new(Stopping {
            kept: MemoryLeases::new(std::time::Duration::from_secs(1), || Moment::ORIGIN),
            files: gated.clone(),
        });
        let clock = clerkenwell_store::WallClock::new(|| std::time::UNIX_EPOCH);
        let file_logs: Arc<dyn LogStore> = Arc::new(MemoryLogStore::new(leases.clone(), clock));
        let file_blobs: Arc<dyn BlobStore> =
            Arc::new(MemoryBlobStore::new(leases.clone(), kinds()));
        let files = PortableFiles::new(
            gated.clone(),
            gated.clone(),
            file_logs.clone(),
            file_blobs.clone(),
            leases,
        );
        let working = working(local.clone());
        let (logs, blobs, fences) = (working.logs(), working.blobs(), working.leases());
        let say = |resource: &str, payload: &str, named: &[clerkenwell_fs_logs::BlobRef]| {
            append(logs.as_ref(), fences.as_ref(), resource, payload, named).expect("an append");
        };
        let attach =
            |bytes: &[u8]| put(blobs.as_ref(), fences.as_ref(), "one", bytes).expect("a blob");
        let first = stores();
        let store = PortableWorkspace::create(&first, "notes", working.clone(), files.clone())
            .expect("a workspace in unused storage");
        create(store.service(), "a");
        let old = attach(b"old");
        say("one", "first", &[]);
        say("two", "first", &[]);
        say("two", "second", &[]);
        say("three", "first", std::slice::from_ref(&old));
        store.write_files().expect("the first write");

        edit(store.service(), "a", "edit", "Edited.");
        create(store.service(), "b");
        let new = attach(b"new");
        say("one", "second", std::slice::from_ref(&new));
        for resource in ["two", "three"] {
            let document = session(resource);
            let lease = fences
                .acquire(&document, &application)
                .unwrap()
                .expect("a document that is not held");
            let head = logs.head(&document).unwrap().expect("the document");
            logs.remove(&lease, &head.revision, &WriteId::new("remove"))
                .unwrap();
            if resource == "three" {
                blobs.remove(&lease, std::slice::from_ref(&old)).unwrap();
            }
            fences.release(&lease).unwrap();
        }
        say("two", "again", &[]);
        let named = [old, new];
        let held = (
            contents(&local).envelopes,
            carried(logs.as_ref(), blobs.as_ref(), &named),
        );

        gated.allow(Some(stops));
        let written = store.write_files();
        gated.allow(None);
        if written.is_err() {
            drop((store, first));
            let second = stores();
            let store = PortableWorkspace::open(&second, "notes", working.clone(), files.clone())
                .unwrap_or_else(|refusal| panic!("after {stops} writes: {refusal}"));
            assert_eq!(contents(&local).envelopes, held.0, "after {stops} writes");
            assert_eq!(
                carried(logs.as_ref(), blobs.as_ref(), &named),
                held.1,
                "after {stops} writes"
            );
            store
                .write_files()
                .unwrap_or_else(|error| panic!("after {stops} writes: {error:?}"));
            assert_eq!(agreement(&store), PortableAgreement::Current);
        }
        assert_eq!(
            envelopes(&gated.kept),
            envelopes(&local),
            "after {stops} writes"
        );
        assert_eq!(
            carried(file_logs.as_ref(), file_blobs.as_ref(), &named),
            held.1,
            "after {stops} writes"
        );
        if written.is_ok() {
            break;
        }
        stops += 1;
    }
    // A write of the notes, the new blob, the removed blob, the record of "one", the removal
    // and the creation of "two", and the removal of "three" are each a write of their own.
    assert!(stops >= 7, "the write completed after {stops} writes");
}

/// A working storage whose files hold their seal and nothing of a write it
/// made is opened as it is: the files returned to the state last agreed.
#[test]
fn a_working_storage_ahead_of_files_at_the_agreed_seal_resumes() {
    let first = stores();
    let (store, local, files) = notes(&first);
    create(store.service(), "a");
    drop((store, first));

    let (_stores, store) = open(local.clone(), files.clone()).expect("an opened store");

    assert_eq!(agreement(&store), PortableAgreement::Behind);
    store.write_files().expect("a write");
    assert_eq!(envelopes(&files), envelopes(&local));
}

/// A working storage that sealed its files and stopped before it recorded
/// the seal, or before it removed its mark, records the seal when it is
/// opened: the files keep the seal and their documents.
#[test]
fn a_seal_the_working_storage_did_not_record_is_recorded_without_another_seal() {
    for stop_at_the_mark in [false, true] {
        let first = stores();
        let (local, files) = (Gated::default(), Gated::default());
        let store =
            PortableWorkspace::create(&first, "notes", working(local.clone()), files.clone())
                .expect("a store in unused storage");
        create(store.service(), "a");
        store.write_files().expect("a write");
        if stop_at_the_mark {
            files.gate().fail_clear_mark = true;
        } else {
            local.gate().records_allowed = Some(1);
        }
        let stopped = store.prepare_close().expect_err("a seal that stops");
        drop((stopped, first));
        files.gate().fail_clear_mark = false;
        local.gate().records_allowed = None;
        let (sealed, kept) = (files.kept.seal().unwrap(), envelopes(&files.kept));
        let recorded = local.kept.record().unwrap();

        let (_stores, store) = open(local.clone(), files.clone()).expect("an opened store");

        assert_eq!(files.kept.seal().unwrap(), sealed);
        assert_eq!(files.kept.mark().unwrap(), None);
        assert_eq!(envelopes(&files.kept), kept);
        assert_ne!(local.kept.record().unwrap(), recorded);
        assert_eq!(agreement(&store), PortableAgreement::Sealed);
    }
}

/// Files that hold no seal are refused, and so is every piece of metadata
/// in another format or that cannot be read.
#[test]
fn files_without_a_seal_or_with_unread_metadata_are_refused() {
    refused(
        "files that hold nothing",
        &MemoryStorage::default(),
        &Files::default(),
        "portable_files_unsealed",
    );

    let reformatted = |bytes: Vec<u8>| {
        let mut metadata: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        let written = metadata["format"].as_u64().expect("a format");
        metadata["format"] = serde_json::json!(written + 1);
        serde_json::to_vec(&metadata).unwrap()
    };
    let (local, files) = closed(true);
    let seal = files.seal().unwrap().unwrap();
    assert!(files
        .compare_and_seal(Some(&seal), &reformatted(seal.clone()))
        .unwrap());
    refused(
        "a seal in another format",
        &local,
        &files,
        "portable_format_unsupported",
    );

    let (local, files) = closed(true);
    let seal = files.seal().unwrap().unwrap();
    assert!(files.compare_and_seal(Some(&seal), b"no seal").unwrap());
    refused(
        "a seal that cannot be read",
        &local,
        &files,
        "portable_metadata_corrupt",
    );

    let (local, files) = closed(true);
    let record = local.record().unwrap().unwrap();
    assert!(local
        .compare_and_record(Some(&record), &reformatted(record.clone()))
        .unwrap());
    refused(
        "a record in another format",
        &local,
        &files,
        "portable_format_unsupported",
    );

    let (local, files) = closed(false);
    let mark = files.mark().unwrap().unwrap();
    assert!(files
        .compare_and_mark(Some(&mark), &reformatted(mark.clone()))
        .unwrap());
    refused(
        "a mark in another format",
        &local,
        &files,
        "portable_format_unsupported",
    );
}

/// Files of a store of another name, and files of another store of the same
/// name, are refused as replaced.
#[test]
fn files_of_another_store_are_refused() {
    let (local, files) = closed(true);
    let held = (contents(&local), contents(&files));
    let stores = stores();
    let refusal = PortableWorkspace::open(&stores, "tasks", working(local.clone()), files.clone())
        .expect_err("another name");
    assert_eq!(code(&refusal.error), Some("portable_files_replaced"));
    assert_eq!((contents(&local), contents(&files)), held);
    assert!(stores.store("tasks").is_none());

    let (_, others) = closed(true);
    refused(
        "another store of the same name",
        &local,
        &others,
        "portable_files_replaced",
    );
}

/// Files that are not whole are refused: sealed files that lack a document
/// their seal covers, and files that hold bytes that are no envelope.
#[test]
fn files_that_are_not_whole_are_refused() {
    let (local, files) = closed(true);
    let source = files.source(&note("a"));
    let version = files.read(&source).unwrap().expect("an envelope").version;
    assert!(files.compare_and_remove(&note("a"), &version).unwrap());
    refused(
        "sealed files that lack a document",
        &local,
        &files,
        "portable_files_incomplete",
    );

    let (local, files) = closed(true);
    files
        .compare_and_swap(&note("x"), None, b"no envelope", &[])
        .unwrap()
        .expect("a swap over no envelope is kept");
    refused(
        "bytes that are no envelope",
        &local,
        &files,
        "portable_files_incomplete",
    );
}

/// A working storage that holds documents and no record is refused as
/// damaged, where one that holds nothing is rebuilt.
#[test]
fn a_working_storage_with_documents_and_no_record_is_refused_as_damaged() {
    let (_, files) = closed(true);
    let local = MemoryStorage::default();
    local
        .compare_and_swap(&note("a"), None, b"kept", &[])
        .unwrap()
        .expect("a swap over no envelope is kept");

    refused(
        "documents and no record",
        &local,
        &files,
        "portable_working_damaged",
    );
}

/// Files under another working storage's mark are refused, for an unused
/// working storage and for one that holds the store. A take-over gives the
/// files this working storage's mark, and the working storage that marked
/// them is then refused with the documents that differ.
#[test]
fn files_another_working_storage_marked_are_refused_until_taken_over() {
    let (first, files) = closed(false);
    let second = MemoryStorage::default();
    refused(
        "an unused working storage",
        &second,
        &files,
        "portable_files_marked",
    );

    let stores = stores();
    let taken =
        PortableWorkspace::take_over(&stores, "notes", working(second.clone()), files.clone())
            .expect("a take-over");
    assert_eq!(envelopes(&second), envelopes(&files));
    assert_eq!(agreement(&taken), PortableAgreement::Current);
    edit(taken.service(), "a", "edit", "Edited elsewhere.");
    taken.write_files().expect("a write under the new mark");

    let held = (contents(&first), contents(&files));
    let returning = self::stores();
    let refusal =
        PortableWorkspace::open(&returning, "notes", working(first.clone()), files.clone())
            .expect_err("files another working storage took");
    assert_eq!(code(&refusal.error), Some("portable_files_marked"));
    let differing: Vec<_> = refusal
        .differences
        .iter()
        .map(|differing| differing.document.clone())
        .collect();
    assert_eq!(differing, [note("a")]);
    assert_eq!((contents(&first), contents(&files)), held);
}

/// A working storage and files that each hold changes the other lacks are
/// refused as diverged, with the documents that differ, and both keep what
/// they hold. A take-over refuses them too.
#[test]
fn changes_on_both_sides_are_refused_with_the_documents_that_differ() {
    let (local, files) = closed(true);
    let (_elsewhere, other) =
        open(MemoryStorage::default(), files.clone()).expect("the other machine");
    edit(other.service(), "a", "elsewhere", "Edited elsewhere.");
    seal(other);
    let (_here, kept) = open_at_the_agreed_seal(&local);
    edit(&kept, "a", "here", "Edited here.");
    drop((kept, _here));

    refused("changes on both sides", &local, &files, "portable_diverged");
    let stores = stores();
    let refusal =
        PortableWorkspace::take_over(&stores, "notes", working(local.clone()), files.clone())
            .expect_err("changes on both sides");
    assert_eq!(code(&refusal.error), Some("portable_diverged"));
    let differing: Vec<_> = refusal
        .differences
        .iter()
        .map(|differing| differing.document.clone())
        .collect();
    assert_eq!(differing, [note("a")]);
}

/// Opens `local` on files of its own that hold what `local` last agreed:
/// the machine edits while its portable files are elsewhere.
fn open_at_the_agreed_seal(local: &MemoryStorage) -> (CollaborationStores, CollaborationService) {
    let stores = stores();
    let service = stores
        .register("notes", local.clone())
        .expect("the working storage alone");
    (stores, service)
}

/// A store is opened under a name its set holds for no other store: a name
/// the set holds is refused, and neither storage changes.
#[test]
fn opening_under_a_registered_name_is_refused_and_changes_nothing() {
    let (local, files) = closed(true);
    let held = (contents(&local), contents(&files));
    let stores = stores();
    stores
        .register("notes", MemoryStorage::default())
        .expect("register");

    let refusal = PortableWorkspace::open(&stores, "notes", working(local.clone()), files.clone())
        .expect_err("a registered name");

    assert_eq!(code(&refusal.error), Some("collaboration_store_registered"));
    assert_eq!((contents(&local), contents(&files)), held);
}

/// A store named "notes" whose note "a" was created and edited, sealed on
/// one machine: its working storage and its files. The note's journal names
/// a block.
fn closed_after_an_edit() -> (MemoryStorage, Files) {
    let stores = stores();
    let (store, local, files) = notes(&stores);
    create(store.service(), "a");
    edit(store.service(), "a", "edit", "Edited.");
    seal(store);
    (local, files)
}

/// A working storage that holds the envelopes and the record of `whole` and
/// none of its journal blocks.
fn without_blocks(whole: &MemoryStorage) -> MemoryStorage {
    let damaged = MemoryStorage::default();
    for change in whole.change_log(0, usize::MAX).unwrap() {
        let source = whole.source(&change.document);
        let (Some(stored), None) = (whole.read(&source).unwrap(), damaged.read(&source).unwrap())
        else {
            continue;
        };
        damaged
            .compare_and_swap(&change.document, None, &stored.bytes, &[])
            .unwrap()
            .expect("a swap over no envelope is kept");
    }
    let record = whole.record().unwrap().expect("a record");
    assert!(damaged.compare_and_record(None, &record).unwrap());
    damaged
}

/// A working storage whose envelopes are the files' and which lacks a
/// journal block they name is replaced from the files: the opened store
/// holds every block.
#[test]
fn a_working_storage_that_lacks_a_journal_block_is_replaced_from_the_files() {
    let (whole, files) = closed_after_an_edit();
    let local = without_blocks(&whole);
    let (alone, lacking) = open_at_the_agreed_seal(&local);
    assert!(!lacking.verify_storage().unwrap().is_empty());
    drop((lacking, alone));

    let (_stores, store) = open(local.clone(), files.clone()).expect("an opened store");

    assert!(store.service().verify_storage().unwrap().is_empty());
    assert_eq!(envelopes(&local), envelopes(&files));
    assert_eq!(history(store.service(), "a").len(), 2);
}

/// A working storage that lacks a journal block and holds a document the
/// files lack is refused as damaged, and both storages keep what they hold.
#[test]
fn a_working_storage_that_lacks_a_journal_block_and_is_ahead_is_refused() {
    let (whole, files) = closed_after_an_edit();
    let local = without_blocks(&whole);
    let (alone, service) = open_at_the_agreed_seal(&local);
    create(&service, "b");
    drop((service, alone));

    refused(
        "a damaged working storage that is ahead",
        &local,
        &files,
        "portable_working_damaged",
    );
}

/// A proposal made in the working storage, of a document another machine
/// edited and sealed, is not replaced with the files' state: the open is
/// refused as diverged with the document, and the proposal is kept.
#[test]
fn a_proposal_the_files_lack_stops_the_working_storage_being_replaced() {
    let (local, files) = closed(true);
    let (_elsewhere, other) =
        open(MemoryStorage::default(), files.clone()).expect("the other machine");
    edit(other.service(), "a", "elsewhere", "Edited elsewhere.");
    seal(other);
    let (here, kept) = open_at_the_agreed_seal(&local);
    let read = kept
        .read_document(&NOTE_PLAN, &note("a"))
        .unwrap()
        .expect("the note");
    let mut proposed = read.document.clone();
    proposed["body"] = serde_json::json!("Proposed here.");
    let draft = ProposalDraft {
        base_frontier_base64: read.accepted_frontier_base64,
        edited: proposed,
        intent: None,
    };
    let agent = Principal::new("assistant", ActorKind::Agent);
    let proposal = kept
        .propose(&note("a"), &agent, draft, accept)
        .expect("a proposal");
    drop((kept, here));
    let held = (contents(&local), contents(&files));

    let stores = stores();
    let refusal = PortableWorkspace::open(&stores, "notes", working(local.clone()), files.clone())
        .expect_err("a proposal the files lack");

    assert_eq!(code(&refusal.error), Some("portable_diverged"));
    let differing: Vec<_> = refusal
        .differences
        .iter()
        .map(|differing| differing.document.clone())
        .collect();
    assert_eq!(differing, [note("a")]);
    assert_eq!((contents(&local), contents(&files)), held);
    let (_here, kept) = open_at_the_agreed_seal(&local);
    assert_eq!(kept.proposals(&note("a")).unwrap(), [proposal]);
}

/// Sets, in the working storage `local` alone, a proposal policy for the note
/// "a" other than the one the store gives a new note.
fn set_a_policy(local: &MemoryStorage) {
    let (_stores, service) = open_at_the_agreed_seal(local);
    assert_ne!(POLICY.proposals, ProposalPolicy::AgentsMustPropose);
    service
        .set_proposal_policy(&note("a"), ProposalPolicy::AgentsMustPropose)
        .expect("a policy");
}

/// A proposal policy set in the working storage is a change of the working
/// storage. Over files at the seal last agreed, the store opens with its
/// files behind, and the next write carries the policy to the files. Over
/// files another machine edited and sealed, the open is refused as diverged
/// with the document, and both storages hold what they held.
#[test]
fn a_proposal_policy_set_in_the_working_storage_is_kept_or_refused() {
    let (local, files) = closed(true);
    set_a_policy(&local);
    let held = contents(&local).envelopes;

    let (_stores, store) = open(local.clone(), files.clone()).expect("an opened store");

    assert_eq!(contents(&local).envelopes, held);
    assert_eq!(agreement(&store), PortableAgreement::Behind);
    store.write_files().expect("a write");
    assert_eq!(envelopes(&files), envelopes(&local));

    let (local, files) = closed(true);
    let (_elsewhere, other) =
        open(MemoryStorage::default(), files.clone()).expect("the other machine");
    edit(other.service(), "a", "elsewhere", "Edited elsewhere.");
    seal(other);
    set_a_policy(&local);
    let held = (contents(&local), contents(&files));

    let stores = stores();
    let refusal = PortableWorkspace::open(&stores, "notes", working(local.clone()), files.clone())
        .expect_err("a policy the files lack");

    assert_eq!(code(&refusal.error), Some("portable_diverged"));
    let differing: Vec<_> = refusal
        .differences
        .iter()
        .map(|differing| differing.document.clone())
        .collect();
    assert_eq!(differing, [note("a")]);
    assert_eq!((contents(&local), contents(&files)), held);
}

/// A proposal policy another machine set, with an edit, and sealed is taken
/// by a working storage that did not change: the open replaces
/// the working storage with the files' state.
#[test]
fn a_proposal_policy_the_files_hold_replaces_an_unchanged_working_storage() {
    let (local, files) = closed(true);
    let elsewhere = MemoryStorage::default();
    let (_stores, other) = open(elsewhere.clone(), files.clone()).expect("the other machine");
    edit(other.service(), "a", "elsewhere", "Edited elsewhere.");
    other
        .service()
        .set_proposal_policy(&note("a"), ProposalPolicy::AgentsMustPropose)
        .expect("a policy");
    seal(other);

    open(local.clone(), files.clone()).expect("an opened store");

    assert_eq!(envelopes(&local), envelopes(&files));
    assert_eq!(envelopes(&local), envelopes(&elsewhere));
}

/// A proposal made in the working storage, of a document another machine
/// deleted and sealed, goes with the document: the open replaces the working
/// storage with the files' state, in which the document is deleted.
#[test]
fn a_proposal_of_a_document_the_files_deleted_goes_with_the_document() {
    let (local, files) = closed(true);
    let (_elsewhere, other) =
        open(MemoryStorage::default(), files.clone()).expect("the other machine");
    other
        .service()
        .delete(&operator(), &note("a"))
        .expect("a deletion");
    seal(other);
    let (here, kept) = open_at_the_agreed_seal(&local);
    let read = kept
        .read_document(&NOTE_PLAN, &note("a"))
        .unwrap()
        .expect("the note");
    let mut proposed = read.document.clone();
    proposed["body"] = serde_json::json!("Proposed here.");
    let draft = ProposalDraft {
        base_frontier_base64: read.accepted_frontier_base64,
        edited: proposed,
        intent: None,
    };
    let agent = Principal::new("assistant", ActorKind::Agent);
    kept.propose(&note("a"), &agent, draft, accept)
        .expect("a proposal");
    drop((kept, here));

    let (_stores, store) = open(local.clone(), files.clone()).expect("an opened store");

    assert_eq!(envelopes(&local), envelopes(&files));
    let read = store.service().read_document(&NOTE_PLAN, &note("a"));
    assert!(read.unwrap().is_none());
}

/// A note another writer creates in the working storage while a store is
/// opened on it is never lost, whenever during the open it is created: the
/// working storage holds the note afterwards, and when the open succeeds
/// the next write of the files copies it. The files either agree with the
/// working storage or hold later changes.
#[test]
fn a_change_kept_during_an_open_is_neither_replaced_nor_skipped() {
    for files_advanced in [false, true] {
        for reads_before in 0.. {
            let (local, files) = closed(true);
            if files_advanced {
                let (_elsewhere, other) =
                    open(MemoryStorage::default(), files.clone()).expect("the other machine");
                edit(other.service(), "a", "elsewhere", "Edited elsewhere.");
                seal(other);
            }
            let gate = Gated {
                kept: Files {
                    documents: local.clone(),
                    ..Files::default()
                },
                ..Gated::default()
            };
            let gated_files = Gated {
                kept: files.clone(),
                gate: gate.gate.clone(),
            };
            let writer = local.clone();
            gate.gate().late = Some((
                reads_before,
                Late(Box::new(move || {
                    let (_alone, service) = open_at_the_agreed_seal(&writer);
                    create(&service, "late");
                })),
            ));

            let opened = open(gate.clone(), gated_files);

            if gate.gate().late.take().is_some() {
                // The open finished before the other writer's turn came.
                assert!(reads_before > 0);
                break;
            }
            let source = local.source(&note("late"));
            assert!(
                envelopes(&local).contains_key(&source),
                "after {reads_before} reads, files advanced: {files_advanced}"
            );
            if let Ok((_stores, store)) = opened {
                store.write_files().expect("a write");
                assert_eq!(
                    envelopes(&files),
                    envelopes(&local),
                    "after {reads_before} reads, files advanced: {files_advanced}"
                );
            }
        }
    }
}

/// Asks `service` to create the note `resource_id`.
fn try_create(service: &CollaborationService, resource_id: &str) -> StoreResult<()> {
    let seed = serde_json::json!({ "note_id": resource_id, "body": "Seeded.", "etag": "" });
    service
        .bootstrap(&NOTE_PLAN, &note(resource_id), &seed, accept)
        .map(|_| ())
}

/// Each note a clone of the service was told is kept while the store was
/// prepared for close is in the sealed files, and each note it was refused
/// is in neither storage. The files hold what the working storage holds.
#[test]
fn each_change_acknowledged_before_a_close_is_sealed_and_each_refused_changes_nothing() {
    let stores = stores();
    let (store, local, files) = notes(&stores);
    let clone = store.service().clone();
    let kept = Arc::new((Mutex::new(0usize), Condvar::new()));
    let counted = kept.clone();
    let writer = std::thread::spawn(move || {
        (0..200)
            .map(|index| {
                let created = try_create(&clone, &format!("n{index}"));
                if created.is_ok() {
                    *counted.0.lock().unwrap() += 1;
                    counted.1.notify_all();
                }
                created
            })
            .collect::<Vec<_>>()
    });
    drop(
        kept.1
            .wait_while(kept.0.lock().unwrap(), |kept| *kept == 0)
            .unwrap(),
    );

    let prepared = store.prepare_close().expect("a prepared store");
    let results = writer.join().unwrap();

    let (in_local, in_files) = (envelopes(&local), envelopes(&files));
    assert_eq!(in_files, in_local);
    assert_eq!(files.mark().unwrap(), None);
    for (index, result) in results.iter().enumerate() {
        let source = local.source(&note(&format!("n{index}")));
        match result {
            Ok(()) => assert!(in_files.contains_key(&source), "n{index} was acknowledged"),
            Err(refused) => {
                assert_eq!(code(refused), Some("collaboration_store_closing"));
                assert!(!in_local.contains_key(&source), "n{index} was refused");
            }
        }
    }
    drop(prepared);
}

/// Each write operation a clone of a prepared store's service is asked for
/// is refused as `collaboration_store_closing` and changes neither storage.
#[test]
fn a_prepared_store_refuses_each_write_operation_and_keeps_what_it_holds() {
    let stores = stores();
    let (store, local, files) = notes(&stores);
    create(store.service(), "a");
    let clone = store.service().clone();
    let read = clone
        .read_document(&NOTE_PLAN, &note("a"))
        .unwrap()
        .expect("the note");
    let draft = ProposalDraft {
        base_frontier_base64: read.accepted_frontier_base64,
        edited: read.document,
        intent: None,
    };
    let other = MemoryStorage::default();
    create(&support::open(&other), "elsewhere");

    let prepared = store.prepare_close().expect("a prepared store");
    let held = (contents(&local), contents(&files));

    let agent = Principal::new("assistant", ActorKind::Agent);
    let refusals: Vec<(&str, StoreError)> = vec![
        ("create", try_create(&clone, "b").unwrap_err()),
        ("delete", clone.delete(&operator(), &note("a")).unwrap_err()),
        (
            "propose",
            clone
                .propose(&note("a"), &agent, draft, accept)
                .unwrap_err(),
        ),
        (
            "set the proposal policy",
            clone
                .set_proposal_policy(&note("a"), POLICY.proposals)
                .unwrap_err(),
        ),
        (
            "write together",
            clone
                .together(|within| try_create(within, "c"))
                .unwrap_err(),
        ),
        (
            "merge",
            clone
                .merge(&other, &operator(), |_, _| Ok::<_, StoreError>(()))
                .map(|_| ())
                .unwrap_err(),
        ),
        (
            "quarantine",
            clone
                .quarantine(&operator(), &note("a"), "a reason")
                .unwrap_err(),
        ),
        ("reset", clone.reset(&operator(), &note("a")).unwrap_err()),
        (
            "discard the audit",
            clone
                .discard_audit_before(std::time::UNIX_EPOCH)
                .unwrap_err(),
        ),
    ];

    for (what, refused) in &refusals {
        assert_eq!(code(refused), Some("collaboration_store_closing"), "{what}");
    }
    assert_eq!((contents(&local), contents(&files)), held);
    assert_eq!(body(&clone, "a").as_deref(), Some("Seeded."));
    drop(prepared);
}

/// With store A prepared and store B's preparation failed, A is resumed:
/// each store accepts an edit without being opened again, B keeps what its
/// working storage holds and reports the failure. Both are then prepared
/// and released, and each is opened again from its sealed files.
#[test]
fn a_store_is_resumed_when_another_fails_to_prepare_and_both_close_on_a_retry() {
    let stores = stores();
    let (a, a_local, a_files) = notes(&stores);
    let (b, b_local, b_files) = gated(&stores, "tasks");
    create(a.service(), "a");
    create(b.service(), "a");
    b_files.allow(Some(0));

    let prepared = a.prepare_close().expect("a prepared store");
    let failed = b.prepare_close().expect_err("files that keep no write");
    let a = prepared.resume();
    let b = failed.store;

    let reported = b.status().unwrap().failure.expect("the failure");
    assert_eq!(reported.to_string(), failed.error.to_string());
    assert!(envelopes(&b_files.kept).is_empty());
    edit(a.service(), "a", "after", "Edited after.");
    edit(b.service(), "a", "after", "Edited after.");
    assert_eq!(agreement(&a), PortableAgreement::Behind);
    assert_eq!(body(b.service(), "a").as_deref(), Some("Edited after."));

    b_files.allow(None);
    let prepared = [
        a.prepare_close().expect("a prepared store"),
        b.prepare_close().expect("a prepared store"),
    ];
    for prepared in prepared {
        prepared.release();
    }

    assert!(stores.store("notes").is_none() && stores.store("tasks").is_none());
    assert_eq!(envelopes(&a_files), envelopes(&a_local));
    assert_eq!(envelopes(&b_files.kept), envelopes(&b_local));
    let a =
        PortableWorkspace::open(&stores, "notes", working(a_local), a_files).expect("opened again");
    let b =
        PortableWorkspace::open(&stores, "tasks", working(b_local), b_files).expect("opened again");
    assert_eq!(agreement(&a), PortableAgreement::Sealed);
    assert_eq!(agreement(&b), PortableAgreement::Sealed);
    assert_eq!(body(b.service(), "a").as_deref(), Some("Edited after."));
}

/// A prepared store that is dropped accepts writes again through a clone of
/// its service.
#[test]
fn dropping_a_prepared_store_resumes_its_writes() {
    let stores = stores();
    let (store, _, _) = notes(&stores);
    let clone = store.service().clone();
    let prepared = store.prepare_close().expect("a prepared store");
    try_create(&clone, "a").expect_err("a prepared store");

    drop(prepared);

    try_create(&clone, "a").expect("a resumed store");
}

/// Files that report no journal block, and files whose mark another writer
/// replaced, are not sealed: the preparation fails, the files keep their
/// seal, and the store accepts an edit. Once the files are whole again the
/// store is prepared.
#[test]
fn files_that_are_not_whole_or_are_marked_by_another_writer_are_not_sealed() {
    type Damage = fn(&Gated);
    let cases: [(&str, Damage, Damage); 2] = [
        (
            "portable_files_incomplete",
            |files| files.gate().withhold_blocks = true,
            |files| files.gate().withhold_blocks = false,
        ),
        (
            "portable_files_changed",
            |files| {
                let mark = files.kept.mark().unwrap().expect("a mark");
                files.gate().mark_kept = Some(mark.clone());
                assert!(files
                    .kept
                    .compare_and_mark(Some(&mark), b"another")
                    .unwrap());
            },
            |files| {
                let mark = files.gate().mark_kept.take().expect("the mark");
                assert!(files
                    .kept
                    .compare_and_mark(Some(b"another"), &mark)
                    .unwrap());
            },
        ),
    ];
    for (expected, damage, mend) in cases {
        let stores = stores();
        let (store, local, files) = gated(&stores, "notes");
        create(store.service(), "a");
        edit(store.service(), "a", "edit", "Edited.");
        store.write_files().expect("a write");
        let sealed = files.kept.seal().unwrap();
        damage(&files);

        let failed = store.prepare_close().expect_err(expected);

        assert_eq!(code(&failed.error), Some(expected));
        assert_eq!(files.kept.seal().unwrap(), sealed, "{expected}");
        let store = failed.store;
        edit(store.service(), "a", "after", "Edited after.");
        mend(&files);
        store.prepare_close().expect("a prepared store").release();
        assert_ne!(files.kept.seal().unwrap(), sealed, "{expected}");
        assert_eq!(files.kept.mark().unwrap(), None, "{expected}");
        assert_eq!(envelopes(&files.kept), envelopes(&local), "{expected}");
    }
}

/// A preparation that stops after it published the seal leaves the store
/// refusing writes. The next preparation records the seal the files hold,
/// without another seal, and the resumed store accepts an edit.
#[test]
fn a_seal_published_and_not_recorded_is_recorded_before_the_store_takes_an_edit() {
    let stores = stores();
    let (store, _, files) = gated(&stores, "notes");
    create(store.service(), "a");
    store.write_files().expect("a write");
    let before = files.kept.seal().unwrap();
    files.gate().fail_clear_mark = true;

    let failed = store
        .prepare_close()
        .expect_err("a mark that is not removed");

    let published = files.kept.seal().unwrap();
    assert_ne!(published, before);
    let store = failed.store;
    let refused = try_create(store.service(), "b").expect_err("a store that is not reconciled");
    assert_eq!(code(&refused), Some("collaboration_store_closing"));
    let reported = store.status().unwrap().failure.expect("the failure");
    assert_eq!(reported.to_string(), failed.error.to_string());

    files.gate().fail_clear_mark = false;
    let store = store.prepare_close().expect("a prepared store").resume();

    assert_eq!(files.kept.seal().unwrap(), published);
    assert_eq!(files.kept.mark().unwrap(), None);
    assert_eq!(agreement(&store), PortableAgreement::Sealed);
    try_create(store.service(), "b").expect("a resumed store");
}

/// A released store's name is free in its set, and a clone of its service
/// accepts no write, including after the name is opened again on the same
/// storages. The store opened again accepts writes.
#[test]
fn a_clone_of_a_released_store_never_writes_again() {
    let stores = stores();
    let (store, local, files) = notes(&stores);
    create(store.service(), "a");
    let clone = store.service().clone();

    store.prepare_close().expect("a prepared store").release();

    assert!(stores.store("notes").is_none());
    let refused = try_create(&clone, "b").expect_err("a released store");
    assert_eq!(code(&refused), Some("collaboration_store_released"));
    let opened = PortableWorkspace::open(&stores, "notes", working(local.clone()), files)
        .expect("opened again");
    let refused = try_create(&clone, "b").expect_err("a released store");
    assert_eq!(code(&refused), Some("collaboration_store_released"));
    assert!(!envelopes(&local).contains_key(&local.source(&note("b"))));
    try_create(opened.service(), "b").expect("the store opened again");
}

/// Preparing a store whose sealed files hold every change leaves the files
/// as they were, and a store dropped while prepared is opened again from
/// its files.
#[test]
fn a_store_with_nothing_to_write_keeps_its_seal_through_a_close() {
    let (local, files) = closed(true);
    let held = contents(&files);
    let (_stores, store) = open(local.clone(), files.clone()).expect("an opened store");

    let prepared = store.prepare_close().expect("a prepared store");

    assert_eq!(contents(&files), held);
    drop(prepared);
    let (_stores, store) = open(local, files.clone()).expect("opened again");
    assert_eq!(agreement(&store), PortableAgreement::Sealed);
    assert_eq!(contents(&files), held);
}
