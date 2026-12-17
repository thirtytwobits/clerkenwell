//! A consumer that opens the same files in separate processes across a release.
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use clerkenwell_example_notes::{human, model, seed, COMMIT_POLICY, NOTE, NOTE_ID};
use clerkenwell_store::{
    CollaborationDocumentEdit, CollaborationDocumentId, CollaborationStores, StoreError,
};
use serde_json::json;
use clerkenwell_fs_kernel::{
    collaboration_storage::{peer_key, FileCollaborationStorage},
    durability::WriteDurability,
    files::open_dir,
    leases::{FileLeases, LeaseHolder, Leases},
    local_store::FileLocalStore,
    DocumentId, WallClock,
};
use clerkenwell_fs_logs::{
    DocumentLayout, FileLogConfig, FileLogStore, LogFiles, LogImage, LogStore, Position,
    StoredRecord, WriteId,
};
use clerkenwell_fs_upgrades::workspace::{authorise, recover};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args_os().skip(1);
    let stage = args.next().expect("seed, recover, or verify");
    let root = PathBuf::from(args.next().expect("workspace path"));
    let data = root.join("data");
    std::fs::create_dir_all(&data)?;
    let durability = WriteDurability::System;
    let clock = WallClock::default();
    let leases = Arc::new(FileLeases::open(&root)?);
    let stores = CollaborationStores::new(
        model::GENERATED_COLLABORATION_SPECS,
        COMMIT_POLICY,
        peer_key(&data, durability)?,
        clock.clone(),
    );
    let storage = FileCollaborationStorage::new(&root.join("notes"), durability, clock.clone())?;
    let notes = stores.register("notes", storage)?;
    let note = CollaborationDocumentId::new(NOTE.name, NOTE_ID);
    let log_id = DocumentId::new("Journal", "work");
    let files = ["head.json", "log.ndjson"];
    let layout = DocumentLayout::open(&root)?.with_entity(log_id.entity(), files)?;
    let (log, _) = FileLogStore::open(FileLogConfig {
        layout: Arc::new(layout),
        files: BTreeMap::from([(
            log_id.entity().to_owned(),
            LogFiles::new(files[0], files[1])?,
        )]),
        durability,
        leases: leases.clone(),
        clock: clock.clone(),
        local: FileLocalStore::open(&data, durability)?,
        data_dir: data.clone(),
        settled: Duration::from_secs(2),
    })?;
    let output = Path::new("upgrade.txt");
    if stage == "seed" {
        notes.bootstrap(NOTE, &note, &seed(), |_| Ok::<_, StoreError>(()))?;
        let lease = leases
            .acquire(&log_id, &LeaseHolder::new("writer"))?
            .expect("document lease");
        log.create(
            &lease,
            &LogImage {
                id: WriteId::new("create"),
                format: 1,
                head: json!("work"),
                records: vec![StoredRecord {
                    position: Position::FIRST,
                    author: human("writer"),
                    recorded: clock.utc(),
                    blobs: vec![],
                    payload: json!("created"),
                }],
                next: Position::new(1),
            },
        )?;
        let changes = BTreeMap::from([(output.to_owned(), b"published".to_vec())]);
        clerkenwell_fs_upgrades::workspace::stage(durability, &open_dir(&data)?, "upgrade", &changes)?;
        authorise(
            durability,
            &open_dir(&data)?,
            "upgrade",
            &BTreeMap::new(),
            &changes,
        )?;
        return Ok(());
    }
    let recovery = recover(&open_dir(&root)?, &open_dir(&data)?, durability)?;
    assert_eq!(std::fs::read(root.join(output))?, b"published");
    let read = notes.read_document(NOTE, &note)?.expect("accepted note");
    let head = log.head(&log_id)?.expect("stored log");
    assert_eq!(head.head, json!("work"));
    let records = log.records(&log_id, &head.revision, Position::FIRST, 2)?;
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].payload, json!("created"));
    if stage == "recover" {
        assert_eq!(recovery.finished, ["upgrade"]);
        assert_eq!(read.document["title"], seed()["title"]);
        let mut edited = read.document;
        edited["title"] = json!("Reopened");
        notes.edit(
            NOTE,
            CollaborationDocumentEdit {
                document: note,
                edited,
                etag: read.summary.etag,
                operation_id: "retitle".into(),
                actor: human("editor"),
                intent: None,
            },
            |_| Ok::<_, StoreError>(()),
        )?;
    } else {
        assert_eq!(stage, "verify");
        assert!(recovery.finished.is_empty());
        assert_eq!(read.document["title"], json!("Reopened"));
    }
    Ok(())
}
