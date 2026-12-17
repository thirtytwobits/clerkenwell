//! Copyright (c) Scott A Dixon
//!
//! A portable workspace carries its log documents and blobs with its store:
//! a write copies them into the files, the seal covers them, opening compares
//! and rebuilds them, and a prepared workspace refuses their writes.

mod support;

use clerkenwell_fs_kernel::leases::{Lease, LeaseHolder, Leases};
use clerkenwell_fs_kernel::{DocumentId, KernelResult};
use clerkenwell_fs_logs::{
    BlobKind, BlobKinds, BlobRef, BlobStore, Listed, LogChanged, LogCommit, LogFault, LogImage,
    LogStore, NewRecord, Position, Revision, StoredHead, StoredRecord, WriteId,
};
use clerkenwell_portable::testing::{memory_files, MemorySeals, MemoryWorking};
use clerkenwell_portable::{
    PortableAgreement, PortableFiles, PortableWorkspace, Replacement, Working,
};
use clerkenwell_store::testing::MemoryStorage;
use clerkenwell_store::{CollaborationStores, StoreError, StoreResult, WorkingStorage};
use serde_json::{json, Value};
use std::sync::Arc;
use support::{create, key, writer, PLANS, POLICY};

fn stores() -> CollaborationStores {
    CollaborationStores::new(
        PLANS,
        POLICY,
        key(),
        clerkenwell_store::WallClock::new(|| std::time::UNIX_EPOCH),
    )
}

fn kinds() -> BlobKinds {
    BlobKinds::new([BlobKind::new("text", "txt").expect("a kind")]).expect("one kind")
}

/// A working side that holds nothing, as a machine that never opened the
/// workspace has.
fn machine() -> MemoryWorking {
    MemoryWorking::new(MemoryStorage::default(), kinds())
}

/// Portable files that hold nothing.
fn files() -> PortableFiles {
    memory_files(MemoryStorage::default(), MemorySeals::default(), kinds())
}

fn session(resource: &str) -> DocumentId {
    DocumentId::new("Session", resource)
}

/// Appends a record that holds `payload` and names `blobs` to the log
/// document `resource`, which is created when the store holds none.
fn append(
    logs: &dyn LogStore,
    leases: &dyn Leases,
    resource: &str,
    payload: &str,
    blobs: &[BlobRef],
) -> KernelResult<()> {
    let document = session(resource);
    let lease = leases
        .acquire(&document, &LeaseHolder::new("application"))?
        .expect("a document no other holder holds");
    let base = match logs.head(&document)? {
        Some(head) => head.revision,
        None => logs.create(
            &lease,
            &LogImage {
                id: WriteId::new(format!("create {resource}")),
                format: 1,
                head: json!({ "title": resource }),
                records: Vec::new(),
                next: Position::FIRST,
            },
        )?,
    };
    logs.commit(
        &lease,
        &base,
        &LogCommit {
            id: WriteId::new(format!("append {payload}")),
            head: None,
            records: vec![NewRecord {
                author: writer(),
                blobs: blobs.to_vec(),
                payload: Value::from(payload),
            }],
        },
    )?;
    leases.release(&lease)
}

/// Keeps `bytes` as a blob of the log document `resource`.
fn put(
    blobs: &dyn BlobStore,
    leases: &dyn Leases,
    resource: &str,
    bytes: &[u8],
) -> KernelResult<BlobRef> {
    let document = session(resource);
    let lease = leases
        .acquire(&document, &LeaseHolder::new("application"))?
        .expect("a document no other holder holds");
    let blob = blobs.put(&lease, "text", bytes)?;
    leases.release(&lease)?;
    Ok(blob)
}

/// Removes the log document `resource` and `blob`, which it named.
fn remove(working: &MemoryWorking, resource: &str, blob: &BlobRef) {
    let document = session(resource);
    let (logs, blobs, leases) = (working.logs(), working.blobs(), working.leases());
    let lease = leases
        .acquire(&document, &LeaseHolder::new("application"))
        .unwrap()
        .expect("a document no other holder holds");
    let head = logs.head(&document).unwrap().expect("the document");
    logs.remove(&lease, &head.revision, &WriteId::new("remove"))
        .unwrap();
    blobs.remove(&lease, std::slice::from_ref(blob)).unwrap();
    leases.release(&lease).unwrap();
}

/// The payload of each record of the log document `resource`, or `None`
/// when `logs` hold no such document.
fn records(logs: &dyn LogStore, resource: &str) -> Option<Vec<Value>> {
    let document = session(resource);
    let head = logs.head(&document).unwrap()?;
    Some(
        logs.records(&document, &head.revision, Position::FIRST, usize::MAX)
            .unwrap()
            .into_iter()
            .map(|record| record.payload)
            .collect(),
    )
}

fn blob(blobs: &dyn BlobStore, resource: &str, blob: &BlobRef) -> Option<Vec<u8>> {
    blobs.get(&session(resource), blob).unwrap()
}

/// Appends to the working side's log document `resource` while no workspace
/// is open over the working side, as a process that opens the working side
/// alone does.
fn say_while_closed(working: &MemoryWorking, resource: &str, payload: &str) {
    working.leases().reopen_to_writes();
    say(working, resource, payload);
}

/// Appends to the working side's log document `resource`.
fn say(working: &MemoryWorking, resource: &str, payload: &str) {
    append(
        working.logs().as_ref(),
        working.leases().as_ref(),
        resource,
        payload,
        &[],
    )
    .expect("an append");
}

fn agreement(workspace: &PortableWorkspace) -> PortableAgreement {
    workspace.status().expect("a status").agreement
}

fn code(error: &StoreError) -> Option<&str> {
    error.data.as_ref()?.get("code")?.as_str()
}

/// A workspace made on one machine, which holds the note "a", the log
/// document "one" with a record that names a blob, and is sealed and
/// released: the machine's working side, the files and the blob.
fn closed() -> (MemoryWorking, PortableFiles, BlobRef) {
    let (working, files) = (machine(), files());
    let workspace = PortableWorkspace::create(&stores(), "notes", working.clone(), files.clone())
        .expect("a workspace in unused storage");
    create(workspace.service(), "a");
    let attached = put(
        working.blobs().as_ref(),
        working.leases().as_ref(),
        "one",
        b"attached",
    )
    .unwrap();
    append(
        working.logs().as_ref(),
        working.leases().as_ref(),
        "one",
        "first",
        std::slice::from_ref(&attached),
    )
    .unwrap();
    workspace.prepare_close().expect("sealed files").release();
    (working, files, attached)
}

/// A write of the files carries each log document and blob the working side
/// holds, and removes from the files each one the working side no longer
/// holds. Until it does, the workspace reports its files as behind.
#[test]
fn a_write_carries_log_documents_and_blobs_to_the_files() {
    let (working, files) = (machine(), files());
    let workspace = PortableWorkspace::create(&stores(), "notes", working.clone(), files.clone())
        .expect("a workspace in unused storage");
    assert_eq!(agreement(&workspace), PortableAgreement::Sealed);

    let attached = put(
        working.blobs().as_ref(),
        working.leases().as_ref(),
        "one",
        b"attached",
    )
    .unwrap();
    assert_eq!(agreement(&workspace), PortableAgreement::Behind);
    workspace.write_files().expect("a write");
    assert_eq!(agreement(&workspace), PortableAgreement::Current);
    assert_eq!(
        blob(files.blobs.as_ref(), "one", &attached).as_deref(),
        Some(&b"attached"[..])
    );

    append(
        working.logs().as_ref(),
        working.leases().as_ref(),
        "one",
        "first",
        std::slice::from_ref(&attached),
    )
    .unwrap();
    say(&working, "two", "other");
    assert_eq!(agreement(&workspace), PortableAgreement::Behind);
    workspace.write_files().expect("a write");
    assert_eq!(agreement(&workspace), PortableAgreement::Current);
    assert_eq!(
        records(files.logs.as_ref(), "one"),
        Some(vec![Value::from("first")])
    );
    assert_eq!(
        records(files.logs.as_ref(), "two"),
        Some(vec![Value::from("other")])
    );

    say(&working, "two", "more");
    remove(&working, "one", &attached);
    assert_eq!(agreement(&workspace), PortableAgreement::Behind);
    workspace.write_files().expect("a write");
    assert_eq!(agreement(&workspace), PortableAgreement::Current);
    assert_eq!(records(files.logs.as_ref(), "one"), None);
    assert_eq!(blob(files.blobs.as_ref(), "one", &attached), None);
    assert_eq!(
        records(files.logs.as_ref(), "two"),
        Some(vec![Value::from("other"), Value::from("more")])
    );
}

/// Sealed files alone give another machine the workspace's log documents and
/// blobs with its store, and that machine's working side then agrees with
/// the seal.
#[test]
fn sealed_files_alone_rebuild_log_documents_and_blobs_on_another_machine() {
    let (_, files, attached) = closed();
    let other = machine();

    let opened = PortableWorkspace::open(&stores(), "notes", other.clone(), files.clone())
        .expect("sealed files");

    assert_eq!(agreement(&opened), PortableAgreement::Sealed);
    assert_eq!(
        records(other.logs().as_ref(), "one"),
        Some(vec![Value::from("first")])
    );
    assert_eq!(
        blob(other.blobs().as_ref(), "one", &attached).as_deref(),
        Some(&b"attached"[..])
    );
    say(&other, "one", "second");
    assert_eq!(agreement(&opened), PortableAgreement::Behind);
    opened.prepare_close().expect("sealed files").release();
    assert_eq!(
        records(files.logs.as_ref(), "one"),
        Some(vec![Value::from("first"), Value::from("second")])
    );
}

/// The seal covers log documents and blobs: sealed files whose log document
/// or blob was changed after the seal are refused as incomplete, and the
/// machine that opens them is left holding nothing.
#[test]
fn sealed_files_whose_log_documents_or_blobs_changed_are_refused() {
    type Change = fn(&PortableFiles, &BlobRef);
    let cases: [(&str, Change); 3] = [
        ("a record appended to a log document", |files, _| {
            append(
                files.logs.as_ref(),
                files.leases.as_ref(),
                "one",
                "later",
                &[],
            )
            .unwrap();
        }),
        ("a log document created", |files, _| {
            append(
                files.logs.as_ref(),
                files.leases.as_ref(),
                "new",
                "later",
                &[],
            )
            .unwrap();
        }),
        ("a blob added", |files, _| {
            put(files.blobs.as_ref(), files.leases.as_ref(), "one", b"added").unwrap();
        }),
    ];
    for (what, change) in cases {
        let (_, files, attached) = closed();
        change(&files, &attached);
        let other = machine();

        let refusal =
            PortableWorkspace::open(&stores(), "notes", other.clone(), files).expect_err(what);

        assert_eq!(
            code(&refusal.error),
            Some("portable_files_incomplete"),
            "{what}"
        );
        assert_eq!(
            other.logs().entities().unwrap(),
            Vec::<String>::new(),
            "{what}"
        );
        assert!(
            other.blobs().documents(None, 1).unwrap().is_empty(),
            "{what}"
        );
    }
}

/// A machine whose working side holds nothing the files lack takes the log
/// documents another machine sealed since. A machine that appended to a log
/// document the other machine also appended to is refused as diverged, with
/// the document named, and keeps what it held.
#[test]
fn log_documents_changed_elsewhere_are_taken_and_changed_on_both_sides_are_refused() {
    let (first, files, _) = closed();
    let second = machine();
    let elsewhere = PortableWorkspace::open(&stores(), "notes", second.clone(), files.clone())
        .expect("sealed files");
    say(&second, "one", "from the second");
    elsewhere.prepare_close().expect("sealed files").release();

    let returning = PortableWorkspace::open(&stores(), "notes", first.clone(), files.clone())
        .expect("files another machine sealed");
    assert_eq!(agreement(&returning), PortableAgreement::Sealed);
    assert_eq!(
        records(first.logs().as_ref(), "one"),
        Some(vec![Value::from("first"), Value::from("from the second")])
    );
    say(&first, "one", "from the first");
    returning.prepare_close().expect("sealed files").release();

    say_while_closed(&second, "one", "again from the second");
    let held = records(second.logs().as_ref(), "one");
    let refusal = PortableWorkspace::open(&stores(), "notes", second.clone(), files.clone())
        .expect_err("a log document changed on both sides");
    assert_eq!(code(&refusal.error), Some("portable_diverged"));
    let differing: Vec<_> = refusal
        .logs
        .iter()
        .map(|differing| (differing.document.clone(), differing.changed))
        .collect();
    assert_eq!(differing, [(session("one"), LogChanged::Both)]);
    assert_eq!(records(second.logs().as_ref(), "one"), held);
    assert_eq!(
        records(files.logs.as_ref(), "one"),
        Some(vec![
            Value::from("first"),
            Value::from("from the second"),
            Value::from("from the first")
        ])
    );
}

/// A working side that appended to a log document while its workspace was
/// closed is kept when the files hold the seal it last agreed, and the next
/// write carries the record.
#[test]
fn a_working_side_with_later_log_records_is_kept() {
    let (working, files, _) = closed();
    say_while_closed(&working, "one", "while closed");

    let opened = PortableWorkspace::open(&stores(), "notes", working.clone(), files.clone())
        .expect("files at the agreed seal");

    assert_eq!(agreement(&opened), PortableAgreement::Behind);
    assert_eq!(
        records(working.logs().as_ref(), "one"),
        Some(vec![Value::from("first"), Value::from("while closed")])
    );
    opened.write_files().expect("a write");
    assert_eq!(
        records(files.logs.as_ref(), "one"),
        Some(vec![Value::from("first"), Value::from("while closed")])
    );
}

/// A prepared workspace refuses each write of a log document and of a blob
/// as `leases_closed`, and keeps what it held. A resumed workspace accepts
/// them again, and a released workspace never does.
#[test]
fn a_prepared_workspace_refuses_writes_of_log_documents_and_blobs() {
    let (working, files) = (machine(), files());
    let workspace = PortableWorkspace::create(&stores(), "notes", working.clone(), files.clone())
        .expect("a workspace in unused storage");
    say(&working, "one", "before");
    let (logs, blobs, leases) = (working.logs(), working.blobs(), working.leases());
    let reason = |error: clerkenwell_fs_kernel::KernelError| error.reason_code().map(String::from);

    let prepared = workspace.prepare_close().expect("sealed files");
    let refused = append(logs.as_ref(), leases.as_ref(), "one", "during", &[]).unwrap_err();
    assert_eq!(reason(refused).as_deref(), Some("leases_closed"));
    let refused = put(blobs.as_ref(), leases.as_ref(), "one", b"during").unwrap_err();
    assert_eq!(reason(refused).as_deref(), Some("leases_closed"));
    assert_eq!(
        records(logs.as_ref(), "one"),
        Some(vec![Value::from("before")])
    );
    assert!(blobs.documents(None, 1).unwrap().is_empty());

    let resumed = prepared.resume();
    say(&working, "one", "after");
    assert_eq!(agreement(&resumed), PortableAgreement::Behind);

    resumed.prepare_close().expect("sealed files").release();
    assert_eq!(
        records(files.logs.as_ref(), "one"),
        Some(vec![Value::from("before"), Value::from("after")])
    );
    let refused = append(logs.as_ref(), leases.as_ref(), "one", "released", &[]).unwrap_err();
    assert_eq!(reason(refused).as_deref(), Some("leases_closed"));
}

/// A workspace is created in storage that holds no log document and no
/// blob: a working side or files that hold one are refused as in use.
#[test]
fn creation_is_refused_in_storage_that_holds_log_documents_or_blobs() {
    type Use = fn(&MemoryWorking, &PortableFiles);
    let cases: [(&str, Use); 4] = [
        ("a log document in the working side", |working, _| {
            say(working, "one", "kept");
        }),
        ("a blob in the working side", |working, _| {
            put(
                working.blobs().as_ref(),
                working.leases().as_ref(),
                "one",
                b"kept",
            )
            .unwrap();
        }),
        ("a log document in the files", |_, files| {
            append(
                files.logs.as_ref(),
                files.leases.as_ref(),
                "one",
                "kept",
                &[],
            )
            .unwrap();
        }),
        ("a blob in the files", |_, files| {
            put(files.blobs.as_ref(), files.leases.as_ref(), "one", b"kept").unwrap();
        }),
    ];
    for (what, put) in cases {
        let (working, files) = (machine(), files());
        put(&working, &files);
        let stores = stores();

        let refused =
            PortableWorkspace::create(&stores, "notes", working, files.clone()).expect_err(what);

        assert_eq!(code(&refused), Some("portable_storage_in_use"), "{what}");
        assert!(stores.store("notes").is_none(), "{what}");
        assert_eq!(files.seals.seal().unwrap(), None, "{what}");
    }
}

/// A log store that cannot read one of the documents it holds: a read of
/// the document's records is refused with a fault.
#[derive(Debug)]
struct Unreadable {
    inner: Arc<dyn LogStore>,
    document: DocumentId,
}

impl LogStore for Unreadable {
    fn create(&self, lease: &Lease, image: &LogImage) -> KernelResult<Revision> {
        self.inner.create(lease, image)
    }

    fn commit(&self, lease: &Lease, base: &Revision, commit: &LogCommit) -> KernelResult<Revision> {
        self.inner.commit(lease, base, commit)
    }

    fn rewind(
        &self,
        lease: &Lease,
        base: &Revision,
        from: Position,
        commit: &LogCommit,
    ) -> KernelResult<Revision> {
        self.inner.rewind(lease, base, from, commit)
    }

    fn replace(&self, lease: &Lease, base: &Revision, image: &LogImage) -> KernelResult<Revision> {
        self.inner.replace(lease, base, image)
    }

    fn remove(&self, lease: &Lease, base: &Revision, id: &WriteId) -> KernelResult<()> {
        self.inner.remove(lease, base, id)
    }

    fn head(&self, document: &DocumentId) -> KernelResult<Option<StoredHead>> {
        self.inner.head(document)
    }

    fn records(
        &self,
        document: &DocumentId,
        revision: &Revision,
        from: Position,
        limit: usize,
    ) -> KernelResult<Vec<StoredRecord>> {
        if *document == self.document {
            let fault = LogFault::Invalid {
                detail: "a line that is not a record".into(),
            };
            return Err(fault.error(document));
        }
        self.inner.records(document, revision, from, limit)
    }

    fn list(&self, entity: &str, after: Option<&str>, limit: usize) -> KernelResult<Vec<Listed>> {
        self.inner.list(entity, after, limit)
    }

    fn entities(&self) -> KernelResult<Vec<String>> {
        self.inner.entities()
    }

    fn settle(&self, document: &DocumentId) -> KernelResult<()> {
        self.inner.settle(document)
    }
}

/// A working side that cannot read one of its log documents.
#[derive(Debug)]
struct Damaged {
    inner: MemoryWorking,
    document: DocumentId,
}

impl Working for Damaged {
    fn documents(&self) -> Arc<dyn WorkingStorage> {
        self.inner.documents()
    }

    fn logs(&self) -> Arc<dyn LogStore> {
        Arc::new(Unreadable {
            inner: self.inner.logs(),
            document: self.document.clone(),
        })
    }

    fn blobs(&self) -> Arc<dyn BlobStore> {
        self.inner.blobs()
    }

    fn leases(&self) -> Arc<dyn Leases> {
        self.inner.leases()
    }

    fn replacement(&self) -> StoreResult<Replacement> {
        self.inner.replacement()
    }

    fn adopt(&self, expected: Option<&[u8]>, log_end: u64, record: &[u8]) -> StoreResult<bool> {
        self.inner.adopt(expected, log_end, record)
    }
}

/// A working side that cannot read one of its log documents is refused as
/// damaged, and neither side is written: the working side may hold records
/// the files lack, which a copy of the files would discard.
#[test]
fn a_working_side_with_an_unreadable_log_document_is_refused() {
    let (working, files, _) = closed();
    let seal = files.seals.seal().unwrap();
    let damaged = Damaged {
        inner: working.clone(),
        document: session("one"),
    };

    let refusal = PortableWorkspace::open(&stores(), "notes", damaged, files.clone())
        .expect_err("a log document the working side cannot read");

    assert_eq!(code(&refusal.error), Some("portable_working_damaged"));
    assert_eq!(files.seals.seal().unwrap(), seal);
    assert_eq!(files.seals.mark().unwrap(), None);
    assert_eq!(
        records(working.logs().as_ref(), "one"),
        Some(vec![Value::from("first")])
    );
    assert_eq!(
        records(files.logs.as_ref(), "one"),
        Some(vec![Value::from("first")])
    );
}

/// A write of the files that stopped after it copied a log document and
/// before it recorded the copy leaves the files holding the document at a
/// revision the working side's record does not name. The working side then
/// appends to the document and stops. Both sides hold the document at
/// another revision than the record names, the files hold the seal last
/// agreed and this working side's mark, and so the document's changes are
/// the working side's: an open keeps the working side, and the next write
/// carries its records.
///
/// The stopped write is the copy of the log documents alone, made through
/// the log store as a write of the files makes it.
#[test]
fn a_log_document_a_stopped_write_copied_is_the_working_sides() {
    let (working, files) = (machine(), files());
    let workspace = PortableWorkspace::create(&stores(), "notes", working.clone(), files.clone())
        .expect("a workspace in unused storage");
    say(&working, "one", "first");
    workspace.write_files().expect("a write");
    say(&working, "one", "second");
    working
        .logs()
        .copy_to(
            files.logs.as_ref(),
            files.leases.as_ref(),
            &LeaseHolder::new("a stopped write"),
            None,
        )
        .expect("a copy of the log documents");
    say(&working, "one", "third");
    drop(workspace);
    let held = Some(vec![
        Value::from("first"),
        Value::from("second"),
        Value::from("third"),
    ]);

    let opened = PortableWorkspace::open(&stores(), "notes", working.clone(), files.clone())
        .expect("files that hold the agreed seal and this working side's mark");

    assert_eq!(agreement(&opened), PortableAgreement::Behind);
    assert_eq!(records(working.logs().as_ref(), "one"), held);
    assert_eq!(
        records(files.logs.as_ref(), "one"),
        Some(vec![Value::from("first"), Value::from("second")])
    );
    opened.write_files().expect("a write");
    assert_eq!(agreement(&opened), PortableAgreement::Current);
    assert_eq!(records(files.logs.as_ref(), "one"), held);
}
