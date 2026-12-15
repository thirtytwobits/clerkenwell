//! The file adapter publishes the envelope and journal under one document fence.
use clerkenwell_events::{ActorKind, ChangeKind, Principal};
use clerkenwell_example_operations::{
    model::GENERATED_COLLABORATION_SPECS, peer_key, validate, COMMIT_POLICY, TASK, TASKS_STORE,
};
use clerkenwell_fs_kernel::{
    clock::WallClock,
    collaboration_storage::{prepare_cache_root, FileCollaborationStorage},
    durability::WriteDurability,
};
use clerkenwell_store::{CollaborationDocumentId, CollaborationService};
use serde_json::json;
use std::num::NonZeroUsize;

#[test]
fn restarting_after_deletion_preserves_the_terminal_event_and_its_history_blocks() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("documents");
    let open = || {
        prepare_cache_root(&root, WriteDurability::System).unwrap();
        let clock = WallClock::new(|| std::time::UNIX_EPOCH);
        let storage = FileCollaborationStorage::new(&root, WriteDurability::System, clock).unwrap();
        CollaborationService::new(
            storage,
            GENERATED_COLLABORATION_SPECS,
            COMMIT_POLICY,
            peer_key(),
            clerkenwell_store::WallClock::new(|| std::time::UNIX_EPOCH),
            TASKS_STORE,
        )
    };
    let doc = CollaborationDocumentId::new("Task", "one");
    let seed = |store: &CollaborationService| {
        store
            .bootstrap(
                TASK,
                &doc,
                &json!({"task_id":"one","etag":"","title":"One","notes":"","status":"open"}),
                validate,
            )
            .unwrap()
    };
    let store = open();
    seed(&store);
    let start = store.watch(&doc, None).unwrap().cursor().clone();
    store
        .delete(&Principal::new("operator", ActorKind::Human), &doc)
        .unwrap();
    let past = store.history(&doc, None, None, NonZeroUsize::MAX).unwrap();
    assert_eq!(past.records.last().unwrap().kind, ChangeKind::Deleted);
    drop(store);
    let restarted = open();
    assert!(restarted.read_document(TASK, &doc).unwrap().is_none());
    assert_eq!(
        restarted
            .history(&doc, None, None, NonZeroUsize::MAX)
            .unwrap()
            .records,
        past.records
    );
    assert_ne!(seed(&restarted).version.incarnation, start.incarnation);
    let old = restarted
        .history(&doc, Some(&start), None, NonZeroUsize::MAX)
        .unwrap();
    assert_eq!(old.records, past.records[1..]);
    let block = std::fs::read_dir(root.join("task"))
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .find(|p| p.extension().is_some_and(|ext| ext == "change"))
        .unwrap();
    std::fs::write(block, b"incomplete record").unwrap();
    assert!(restarted
        .history(&doc, None, Some(&past.through), NonZeroUsize::MAX)
        .is_err());
}
