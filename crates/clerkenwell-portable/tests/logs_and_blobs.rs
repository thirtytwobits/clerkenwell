//! Copyright (c) Scott A Dixon
//!
//! A portable workspace carries its log documents and blobs with its store:
//! a write copies them into the files, the seal covers them, opening compares
//! and rebuilds them, and a prepared workspace refuses their writes.

mod support;

use clerkenwell_fs_kernel::leases::{LeaseHolder, Leases};
use clerkenwell_fs_kernel::{DocumentId, KernelResult};
use clerkenwell_fs_logs::{
    BlobKind, BlobKinds, BlobRef, BlobStore, LogChanged, LogCommit, LogImage, LogStore, NewRecord,
    Position, WriteId,
};
use clerkenwell_portable::testing::{memory_files, MemorySeals, MemoryWorking};
use clerkenwell_portable::{PortableAgreement, PortableFiles, PortableWorkspace, Working};
use clerkenwell_store::testing::MemoryStorage;
use clerkenwell_store::{CollaborationStores, StoreError};
use serde_json::{json, Value};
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
