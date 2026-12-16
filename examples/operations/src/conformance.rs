//! The tasks as a fixture of Clapham's conformance harness.
//!
//! Every probe starts from the same stored tasks: a [`Seed`], minted once and
//! handed to each process through the file [`SEED_VARIABLE`] names. A read
//! of them gives the same result through every front end. An edit or a
//! creation is written under peers the store allocates afresh, so its case
//! compares what it wrote and leaves out the etag, version and frontier it
//! mints.

use std::collections::BTreeMap;
use std::path::Path;

use base64::{engine::general_purpose::STANDARD as BASE64, Engine as _};
use clapham::OAuthContext;
use clapham_conformance::{Case, Fixture};
use clerkenwell_axum::ProjectionServer;
use clerkenwell_events::{ActorKind, ChangeCursor, Principal};
use clerkenwell_session::MonotonicClock;
use clerkenwell_store::{testing::MemoryStorage, CollaborationStoragePort, WallClock};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::operations::{configured, ACTOR_KIND, AUDIENCE, ISSUER, PRIVATE_TASK, SEEDED};
use crate::{task, Tasks, COMMAND_LIMIT, PUBLICATION_WINDOW, TASK};

/// The environment variable naming the file a fixture's seed is kept in.
pub const SEED_VARIABLE: &str = "TASKS_SEED";

/// Every scope the fixture's operations require.
pub const EVERY_SCOPE: &[&str] = &[
    clerkenwell_operations::DOCUMENTS_READ,
    clerkenwell_operations::DOCUMENTS_WRITE,
    clerkenwell_operations::RECOVERY_READ,
    clerkenwell_operations::RECOVERY_ADMIN,
    clerkenwell_operations::RECOVERY_RESET,
    "tasks:read",
    "tasks:write",
];

const CLOSED_TASK: &str = "task-closed";

/// The reproducible live tasks and a closed incarnation with history to replay.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Seed {
    pub envelopes: BTreeMap<String, String>,
    blocks: Vec<([u8; 32], String)>,
    before_deletion: ChangeCursor,
    proposal_ids: [String; 3],
}

impl Seed {
    /// The envelopes of freshly seeded tasks, minted by a store that reads the
    /// time from `clock` and serves no session.
    pub fn mint(clock: WallClock) -> Self {
        let unserved = || MonotonicClock::new(|| std::time::Duration::ZERO);
        let tasks = Tasks::seeded(SEEDED, clock.clone(), unserved());
        let seeder = Principal::new("seeder", ActorKind::System);
        let document = task("task-2");
        let service = tasks.service();
        let base = service.read_document(TASK, &document).unwrap().unwrap();
        let proposal_ids = ["accept", "reject", "withdraw"].map(|decision| {
            let proposer = if decision == "withdraw" {
                "person"
            } else {
                "author"
            };
            let mut edited = base.document.clone();
            edited["notes"] = json!(decision);
            service
                .propose(
                    &document,
                    &Principal::new(proposer, ActorKind::Human),
                    clerkenwell_store::ProposalDraft {
                        base_frontier_base64: base.accepted_frontier_base64.clone(),
                        edited,
                        intent: None,
                    },
                    crate::validate,
                )
                .unwrap()
                .id
        });
        let mut envelopes: BTreeMap<String, String> = SEEDED
            .iter()
            .map(|(id, _)| {
                let envelope = tasks
                    .service()
                    .export_for_recovery(&seeder, &task(id))
                    .expect("a seeded task is stored");
                ((*id).to_owned(), BASE64.encode(envelope))
            })
            .collect();
        let storage = MemoryStorage::default();
        let closed = Tasks::kept_in(storage.clone(), clock, unserved());
        let doc = task(CLOSED_TASK);
        closed.service().bootstrap(TASK,&doc,&json!({"task_id":CLOSED_TASK,"etag":"","title":"Archived","notes":"","status":"open"}),crate::validate).unwrap();
        let before_deletion = closed.service().watch(&doc, None).unwrap().cursor().clone();
        closed.service().delete(&seeder, &doc).unwrap();
        let tombstone = storage.read(&storage.source(&doc)).unwrap().unwrap();
        envelopes.insert(CLOSED_TASK.to_string(), BASE64.encode(tombstone.bytes));
        let blocks = storage
            .history_blocks()
            .into_iter()
            .map(|(key, bytes)| (key, BASE64.encode(bytes)))
            .collect();
        Self {
            envelopes,
            blocks,
            before_deletion,
            proposal_ids,
        }
    }

    /// The seed kept in the file [`SEED_VARIABLE`] names, or one freshly minted
    /// on `clock` where it names none.
    pub fn from_environment(
        clock: WallClock,
    ) -> Result<Self, Box<dyn std::error::Error + Send + Sync>> {
        match std::env::var_os(SEED_VARIABLE) {
            Some(path) => Ok(serde_json::from_slice(&std::fs::read(path)?)?),
            None => Ok(Self::mint(clock)),
        }
    }

    /// Keeps the seed in the file `path`.
    pub fn write(&self, path: &Path) -> std::io::Result<()> {
        std::fs::write(path, serde_json::to_vec(self).expect("a seed serialises"))
    }

    /// Tasks holding the seeded envelopes, in a store that reads the time from
    /// `clock`. A session measures how long each mutation takes by `monotonic`.
    pub fn tasks(&self, clock: WallClock, monotonic: MonotonicClock) -> Tasks {
        let envelopes: Vec<(&str, Vec<u8>)> = self
            .envelopes
            .iter()
            .map(|(id, envelope)| {
                let bytes = BASE64
                    .decode(envelope)
                    .expect("a seeded envelope is base64");
                (id.as_str(), bytes)
            })
            .collect();
        let tasks = Tasks::stored(
            envelopes.iter().map(|(id, bytes)| (*id, bytes.as_slice())),
            clock,
            monotonic,
        );
        for (digest, block) in &self.blocks {
            tasks
                .service()
                .storage()
                .stage_history(
                    &task(CLOSED_TASK),
                    *digest,
                    &BASE64.decode(block).expect("encoded history block"),
                )
                .unwrap();
        }
        tasks
    }
}

/// A grant to `subject`, acting as a person, with `scopes`.
pub fn grant(subject: &str, scopes: &[&str]) -> OAuthContext {
    OAuthContext::from_verified(ISSUER, AUDIENCE, subject, scopes.iter().copied())
        .with_claim(ACTOR_KIND, json!("human"))
}

fn case(operation: &str, input: Value) -> Case {
    let mut case = Case::new(operation, input);
    case.auth = grant("person", EVERY_SCOPE);
    case
}

/// What a creation or an edit wrote: the document without the etag its
/// derived member mints, its generation, and whether it was a retry.
fn written(result: &Value) -> Value {
    let mut document = result["document"].clone();
    if let Some(document) = document.as_object_mut() {
        document.remove("etag");
    }
    json!({
        "document": document,
        "generation": result["generation"],
        "duplicate": result["duplicate"],
    })
}

/// The tasks' fixture over `seed`: its cases, and a grant without a scope,
/// which the scope gate refuses every operation but describe.
pub fn fixture(seed: Seed, clock: WallClock, monotonic: MonotonicClock) -> Fixture {
    let tasks = seed.tasks(clock.clone(), monotonic.clone());
    let read = |id: &str| {
        tasks
            .service()
            .read_document(TASK, &task(id))
            .expect("a seeded task reads")
            .expect("a seeded task is stored")
    };
    let first = read("task-1");
    let second = read("task-2");
    let mut renamed = first.document.clone();
    renamed["title"] = json!("Write the summary");
    let document = |id: &str| json!({ "entity": "Task", "id": id });
    let stored = |id: &str| json!({ "store": "tasks", "entity": "Task", "id": id });
    // The change that made the first task, and a change its journal does
    // not hold.
    let made = tasks
        .service()
        .watch(&task("task-1"), None)
        .expect("a seeded task's journal reads")
        .cursor()
        .clone();
    let unheld = ChangeCursor {
        generation: made.generation + 98,
        ..made.clone()
    };
    let revert = |change: &ChangeCursor| json!({ "operation_id": "undo", "changes": [{ "change": change }] });
    let mut cases = vec![
        case("clerkenwell.document.list", json!({ "entity": "Task" })),
        case("clerkenwell.document.list", json!({ "entity": "Board" })),
        case(
            "clerkenwell.document.list",
            json!({ "entity": "Task", "store": { "shard": "a" } }),
        ),
        case("clerkenwell.document.proposals", document("task-2")),
        case("clerkenwell.document.proposal", json!({"entity":"Task","id":"task-2","proposal_id":seed.proposal_ids[0]})),
        case("clerkenwell.document.accept", json!({"entity":"Task","id":"task-2","proposal_id":seed.proposal_ids[0]})),
        case("clerkenwell.document.reject", json!({"entity":"Task","id":"task-2","proposal_id":seed.proposal_ids[1],"reason":"Already covered"})),
        case("clerkenwell.document.withdraw", json!({"entity":"Task","id":"task-2","proposal_id":seed.proposal_ids[2]})),
        case("clerkenwell.document.propose", json!({"entity":"Task","id":"task-1","draft":{"edited":renamed,"base_frontier_base64":first.accepted_frontier_base64,"intent":"suggest title"}}))
            .compare(|r| json!({"status":r["status"],"proposer":r["proposer"],"intent":r["intent"],"document":r["document"],"base":r["base_frontier_base64"]})),
        case("clerkenwell.document.get", document("task-1")),
        case("clerkenwell.document.history", document("task-1")),
        case("clerkenwell.document.history", document(PRIVATE_TASK)),
        case(
            "clerkenwell.document.blame",
            json!({"entity":"Task","id":"task-1","path":[{"field":"title"}]}),
        ),
        case("clerkenwell.document.watch", document(PRIVATE_TASK)),
        case(
            "clerkenwell.document.watch",
            json!({"entity":"Task","id":CLOSED_TASK,"after":seed.before_deletion}),
        ),
        case("clerkenwell.document.get", document("task-9")),
        case("clerkenwell.document.get", document(PRIVATE_TASK)),
        case(
            "clerkenwell.document.edit",
            json!({
                "entity": "Task", "id": "task-1", "operation_id": "rename",
                "etag": first.summary.etag, "document": renamed,
            }),
        )
        .compare(written),
        case(
            "clerkenwell.document.edit",
            json!({
                "entity": "Task", "id": "task-1", "operation_id": "stale",
                "etag": "loro:stale", "document": { "title": "Stale" },
            }),
        ),
        case(
            "clerkenwell.document.editText",
            json!({
                "entity": "Task", "id": "task-2", "operation_id": "annotate",
                "field_path": "notes", "frontier_base64": second.accepted_frontier_base64,
                "read": "", "replacement": "Chapter one.",
            }),
        )
        .compare(written),
        case(
            "clerkenwell.document.editText",
            json!({
                "entity": "Task", "id": "task-9", "operation_id": "absent",
                "field_path": "notes", "frontier_base64": "AA==", "read": "",
                "replacement": "Absent.",
            }),
        ),
        case(
            "clerkenwell.document.create",
            json!({
                "entity": "Task", "id": "task-trip", "operation_id": "plan",
                "document": { "title": "Plan the trip", "notes": "", "status": "open" },
            }),
        )
        .compare(written),
        case(
            "clerkenwell.document.create",
            json!({
                "entity": "Task", "id": "task-1", "operation_id": "report",
                "document": { "title": "Write the report", "notes": "", "status": "open" },
            }),
        ),
        case(
            "clerkenwell.document.delete",
            json!({ "entity": "Task", "id": "task-2", "operation_id": "remove" }),
        ),
        case(
            "clerkenwell.document.delete",
            json!({ "entity": "Task", "id": "task-9", "operation_id": "remove" }),
        ),
        case("clerkenwell.document.revert", revert(&made)),
        case("clerkenwell.document.revert", revert(&unheld)),
        case("clerkenwell.recovery.stores", json!({})),
        case("clerkenwell.recovery.verify", stored("task-1")),
        case(
            "clerkenwell.recovery.verify",
            json!({ "store": "absent", "entity": "Task", "id": "task-1" }),
        ),
        case("clerkenwell.recovery.export", stored("task-1")),
        case("clerkenwell.recovery.export", stored("task-9")),
        case("clerkenwell.recovery.audit", json!({ "store": "tasks" })),
        case(
            "clerkenwell.recovery.audit",
            json!({ "store": "tasks", "entity": "Task" }),
        ),
        case(
            "clerkenwell.recovery.quarantine",
            json!({ "store": "tasks", "entity": "Task", "id": "task-1", "reason": "inspect" }),
        ),
        case(
            "clerkenwell.recovery.repair",
            json!({ "store": "tasks", "entity": "Task", "id": "task-2", "reason": "repair" }),
        ),
        case("clerkenwell.recovery.reindex", json!({ "store": "tasks" })),
        case("clerkenwell.recovery.reindex", json!({ "store": "absent" })),
        case("clerkenwell.recovery.reset", stored("task-1")),
        case("tasks.tasks.list", json!({})),
        case("tasks.task.create", json!({ "title": "Plan the trip" })).compare(|result| {
            json!({
                "modification": result["modification"],
                "task_id": result["result"]["task_id"],
            })
        }),
        case("tasks.task.create", json!({ "title": "" })),
        case("tasks.task.closeAll", json!({})),
        case("tasks.list.rename", json!({ "name": "Errands" })),
    ];
    let mut owner = case("clerkenwell.document.get", document(PRIVATE_TASK));
    owner.auth = grant("owner", EVERY_SCOPE);
    cases.push(owner);
    let mut anonymous = case("clerkenwell.recovery.stores", json!({}));
    anonymous.auth =
        OAuthContext::from_verified(ISSUER, AUDIENCE, "person", EVERY_SCOPE.iter().copied());
    cases.push(anonymous);
    let mut reader = case("tasks.task.closeAll", json!({}));
    reader.auth = grant("reader", &["tasks:read"]);
    cases.push(reader);
    let mut fixture = Fixture::configured(
        move || {
            configured(ProjectionServer::new(
                seed.tasks(clock.clone(), monotonic.clone()),
                PUBLICATION_WINDOW,
                COMMAND_LIMIT,
            ))
        },
        cases,
    );
    fixture.denied_auth = grant("denied", &[]);
    fixture
}
