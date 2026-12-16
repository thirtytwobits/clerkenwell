//! Clerkenwell's operations over the tasks, called through the composed set
//! as every front end calls them.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use clapham::{
    Bounds, Cancellation, Category, ComposeOptions, ComposedSet, CompositionCode, Configuration,
    Evidence, ExecutionMode, Exposure, OAuthContext, Outcome, RecordSink, Refusal,
};
use clerkenwell_axum::ProjectionServer;
use clerkenwell_clapham::GrantHost;
use clerkenwell_events::{ActorKind, Principal};
use clerkenwell_example_operations::operations::{
    self, configured, configured_as, TasksOperations, ACTOR_KIND, AUDIENCE, ISSUER, PRIVATE_TASK,
};
use clerkenwell_example_operations::Tasks;
use clerkenwell_operations::{DocumentScope, Invalid, OperationsHost, Unavailable};
use clerkenwell_session::{Caller, ConnectionId};
use clerkenwell_store::{CollaborationCandidate, WallClock};
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio_tungstenite::tungstenite::Message;

/// Every scope Clerkenwell's operations and the tasks' require.
const EVERY_SCOPE: &[&str] = &[
    clerkenwell_operations::DOCUMENTS_READ,
    clerkenwell_operations::DOCUMENTS_WRITE,
    clerkenwell_operations::RECOVERY_READ,
    clerkenwell_operations::RECOVERY_ADMIN,
    clerkenwell_operations::RECOVERY_RESET,
    "tasks:read",
    "tasks:write",
];

/// A grant to `subject`, acting as a person, with `scopes`.
fn grant(subject: &str, scopes: &[&str]) -> OAuthContext {
    OAuthContext::from_verified(ISSUER, AUDIENCE, subject, scopes.iter().copied())
        .with_claim(ACTOR_KIND, json!("human"))
}

/// A clock fixed at one moment.
fn clock() -> WallClock {
    WallClock::new(|| std::time::UNIX_EPOCH)
}

/// A monotonic clock fixed at its origin.
fn monotonic() -> clerkenwell_session::MonotonicClock {
    clerkenwell_session::MonotonicClock::new(|| std::time::Duration::ZERO)
}

/// A server of freshly seeded tasks, whose store reads the fixed clock.
fn server() -> Arc<ProjectionServer<Tasks>> {
    operations::server(clock(), monotonic())
}

fn person() -> OAuthContext {
    grant("person", EVERY_SCOPE)
}

fn compose(configuration: Configuration) -> ComposedSet {
    configuration
        .compose_with_options(
            Bounds::default(),
            ComposeOptions {
                execution: ExecutionMode::Daemon,
                ..Default::default()
            },
        )
        .expect("the tasks compose")
}

/// The tasks' operations over `server`.
fn composed(server: Arc<ProjectionServer<Tasks>>) -> ComposedSet {
    compose(configured(server))
}

async fn call(
    set: &ComposedSet,
    auth: OAuthContext,
    name: &str,
    input: Value,
) -> Result<Outcome, Refusal> {
    set.call(
        &set.all(),
        auth,
        name,
        input,
        RecordSink::default(),
        Cancellation::new(),
        false,
    )
    .await
}

async fn result(set: &ComposedSet, name: &str, input: Value) -> Value {
    call(set, person(), name, input)
        .await
        .unwrap_or_else(|refusal| panic!("{name} is refused: {refusal:?}"))
        .result
        .expect("a result")
}

async fn refusal(set: &ComposedSet, auth: OAuthContext, name: &str, input: Value) -> Refusal {
    call(set, auth, name, input)
        .await
        .expect_err("the call is refused")
}

fn task(id: &str) -> Value {
    json!({ "entity": "Task", "id": id })
}

#[tokio::test]
async fn every_document_operation_names_a_policy_a_composition_must_register() {
    let contributions = clerkenwell_clapham::contribute(server(), Arc::new(TasksOperations))
        .expect("the tasks' operations");
    let mut configuration = Configuration::new(ISSUER, AUDIENCE);
    for contribution in contributions {
        let source = contribution.namespace.clone();
        let names: Vec<String> = contribution
            .operations
            .iter()
            .map(|(operation, _)| operation.name.to_string())
            .collect();
        configuration = configuration.provider(source.clone(), contribution);
        for name in names {
            configuration = configuration.expose(Exposure::new(source.clone(), name));
        }
    }

    let refused = configuration
        .compose_with_options(Bounds::default(), ComposeOptions::default())
        .expect_err("document operations without their policies");

    assert_eq!(refused.code, CompositionCode::InvalidConfiguration);
    assert!(
        refused.message.contains("clerkenwell.document"),
        "{}",
        refused.message
    );
}

#[tokio::test]
async fn a_grant_the_application_maps_to_no_principal_is_refused_before_the_operation_runs() {
    let set = composed(server());
    let anonymous =
        OAuthContext::from_verified(ISSUER, AUDIENCE, "person", EVERY_SCOPE.iter().copied());

    for (name, input) in [
        ("clerkenwell.document.get", task("task-1")),
        ("clerkenwell.recovery.stores", json!({})),
        ("tasks.tasks.list", json!({})),
    ] {
        let refused = refusal(&set, anonymous.clone(), name, input).await;
        assert_eq!(refused.code, "unauthenticated", "{name}");
        assert_eq!(refused.category, Category::Refused, "{name}");
        assert_eq!(refused.evidence, Evidence::NotDispatched, "{name}");
    }
}

#[tokio::test]
async fn a_document_is_read_and_edited_from_the_etag_it_was_read_at() {
    let set = composed(server());
    let read = result(&set, "clerkenwell.document.get", task("task-1")).await;
    assert_eq!(read["document"]["title"], "Write the report");
    let mut document = read["document"].clone();
    document["title"] = json!("Write the summary");
    let mut edit = task("task-1");
    edit["operation_id"] = json!("rename");
    edit["etag"] = read["etag"].clone();
    edit["document"] = document;

    let edited = result(&set, "clerkenwell.document.edit", edit.clone()).await;
    let retried = result(&set, "clerkenwell.document.edit", edit.clone()).await;

    assert_eq!(edited["document"]["title"], "Write the summary");
    assert_eq!(edited["duplicate"], false);
    assert_eq!(retried["duplicate"], true);
    assert_eq!(retried["etag"], edited["etag"]);
    let mut stale = edit;
    stale["operation_id"] = json!("rename-again");
    let refused = refusal(&set, person(), "clerkenwell.document.edit", stale).await;
    assert_eq!(refused.code, "collaboration_revision");
    assert_eq!(refused.category, Category::Conflict);
    let details = refused.details.expect("the accepted document");
    assert_eq!(details["current"], edited["document"]);
    assert_eq!(details["current_etag"], edited["etag"]);
}

/// The creation of the task `id`, titled `title`, as the operation
/// `operation_id` names.
fn creation(id: &str, operation_id: &str, title: &str) -> Value {
    let mut create = task(id);
    create["operation_id"] = json!(operation_id);
    create["document"] = json!({ "title": title, "notes": "", "status": "open" });
    create
}

#[tokio::test]
async fn a_document_is_created_as_the_caller_and_then_read() {
    let set = composed(server());
    let mut create = creation("task-trip", "plan", "Plan the trip");
    create["intent"] = json!("start planning");

    let created = result(&set, "clerkenwell.document.create", create).await;

    assert_eq!(created["document"]["title"], "Plan the trip");
    assert_eq!(created["duplicate"], false);
    let read = result(&set, "clerkenwell.document.get", task("task-trip")).await;
    assert_eq!(read["document"], created["document"]);
    assert_eq!(read["etag"], created["etag"]);
    let history = result(&set, "clerkenwell.document.history", task("task-trip")).await;
    let [first] = history["records"].as_array().expect("records").as_slice() else {
        panic!("one change: {history}");
    };
    assert_eq!(first["actorid"], "person");
    assert_eq!(first["actorkind"], "human");
    assert_eq!(first["intent"], "start planning");
    assert_eq!(first["data"]["operation_id"], "plan");
    let listed = result(
        &set,
        "clerkenwell.document.list",
        json!({ "entity": "Task" }),
    )
    .await;
    let ids: Vec<&Value> = listed["documents"]
        .as_array()
        .expect("documents")
        .iter()
        .map(|document| &document["id"])
        .collect();
    assert!(ids.contains(&&json!("task-trip")), "{ids:?}");
}

#[tokio::test]
async fn a_retried_creation_is_answered_as_a_duplicate() {
    let set = composed(server());
    let create = creation("task-trip", "plan", "Plan the trip");

    let created = result(&set, "clerkenwell.document.create", create.clone()).await;
    let retried = result(&set, "clerkenwell.document.create", create).await;

    assert_eq!(retried["duplicate"], true);
    assert_eq!(retried["etag"], created["etag"]);
    assert_eq!(retried["document"], created["document"]);
}

#[tokio::test]
async fn a_creation_under_an_id_the_store_holds_is_refused_and_changes_nothing() {
    let set = composed(server());
    let before = result(&set, "clerkenwell.document.get", task("task-1")).await;

    let refused = refusal(
        &set,
        person(),
        "clerkenwell.document.create",
        creation("task-1", "replace", "Replace the report"),
    )
    .await;

    assert_eq!(refused.code, "collaboration_document_exists");
    assert_eq!(refused.category, Category::Conflict);
    let after = result(&set, "clerkenwell.document.get", task("task-1")).await;
    assert_eq!(after, before);
}

#[tokio::test]
async fn a_creation_the_application_refuses_is_refused_as_validation_failed_and_stores_nothing() {
    let set = composed(server());

    let refused = refusal(
        &set,
        person(),
        "clerkenwell.document.create",
        creation("task-trip", "untitled", ""),
    )
    .await;

    assert_eq!(refused.code, "validation_failed");
    assert_eq!(refused.category, Category::InvalidInput);
    let absent = refusal(
        &set,
        person(),
        "clerkenwell.document.get",
        task("task-trip"),
    )
    .await;
    assert_eq!(absent.code, "collaboration_document_not_found");
}

#[tokio::test]
async fn the_application_s_policy_judges_a_creation_by_the_id_it_names() {
    let set = composed(server());
    // The store holds the private task, so its owner's creation reaches the
    // store and is refused there; another grant's is refused before it runs.
    let create = creation(PRIVATE_TASK, "surprise", "Plan another surprise");

    let refused = refusal(
        &set,
        person(),
        "clerkenwell.document.create",
        create.clone(),
    )
    .await;
    let owned = refusal(
        &set,
        grant("owner", EVERY_SCOPE),
        "clerkenwell.document.create",
        create,
    )
    .await;

    assert_eq!(refused.code, "forbidden");
    assert_eq!(refused.evidence, Evidence::NotDispatched);
    assert_eq!(owned.code, "collaboration_document_exists");
}

#[tokio::test]
async fn a_creation_is_refused_to_a_grant_without_the_write_scope() {
    let set = composed(server());

    let refused = refusal(
        &set,
        grant("person", &[clerkenwell_operations::DOCUMENTS_READ]),
        "clerkenwell.document.create",
        creation("task-trip", "plan", "Plan the trip"),
    )
    .await;

    assert_eq!(refused.category, Category::Refused);
    assert_eq!(refused.evidence, Evidence::NotDispatched);
    let absent = refusal(
        &set,
        person(),
        "clerkenwell.document.get",
        task("task-trip"),
    )
    .await;
    assert_eq!(absent.code, "collaboration_document_not_found");
}

/// The deletion of the task `id`, as the operation `operation_id` names.
fn deletion(id: &str, operation_id: &str) -> Value {
    let mut delete = task(id);
    delete["operation_id"] = json!(operation_id);
    delete
}

// A deletion deletes the document as the caller, and the store journals it as
// the operation the deletion names, with its intent. The reversal of the
// change the deletion answers with restores the document as it stood.
#[tokio::test]
async fn a_document_is_deleted_as_the_caller_and_the_reversal_of_its_change_restores_it() {
    let set = composed(server());
    let before = result(&set, "clerkenwell.document.get", task("task-1")).await;
    let mut delete = deletion("task-1", "remove");
    delete["intent"] = json!("tidy up");

    let deleted = result(&set, "clerkenwell.document.delete", delete).await;

    assert_eq!(deleted["duplicate"], false);
    let absent = refusal(&set, person(), "clerkenwell.document.get", task("task-1")).await;
    assert_eq!(absent.code, "collaboration_document_not_found");
    let history = result(&set, "clerkenwell.document.history", task("task-1")).await;
    let last = history["records"]
        .as_array()
        .and_then(|records| records.last())
        .expect("the deletion's record");
    assert_eq!(last["actorid"], "person");
    assert_eq!(last["intent"], "tidy up");
    assert_eq!(last["data"]["operation_id"], "remove");
    let undo = revert("undo", &[&deleted["change"]]);
    result(&set, "clerkenwell.document.revert", undo).await;
    let restored = result(&set, "clerkenwell.document.get", task("task-1")).await;
    assert_eq!(restored["document"], before["document"]);
}

// A retry of a deletion is answered as a duplicate, with the change the
// deletion journalled.
#[tokio::test]
async fn a_retried_deletion_is_answered_as_a_duplicate() {
    let set = composed(server());

    let deleted = result(
        &set,
        "clerkenwell.document.delete",
        deletion("task-1", "remove"),
    )
    .await;
    let retried = result(
        &set,
        "clerkenwell.document.delete",
        deletion("task-1", "remove"),
    )
    .await;

    assert_eq!(retried["duplicate"], true);
    assert_eq!(retried["change"], deleted["change"]);
}

// A deletion of a document the store does not hold is refused as not found.
#[tokio::test]
async fn a_deletion_of_a_document_the_store_does_not_hold_is_refused_as_not_found() {
    let set = composed(server());

    let refused = refusal(
        &set,
        person(),
        "clerkenwell.document.delete",
        deletion("task-9", "remove"),
    )
    .await;

    assert_eq!(refused.code, "collaboration_document_not_found");
    assert_eq!(refused.category, Category::NotFound);
}

// The application's policy judges a deletion by the id it names, before the
// operation runs: another grant's deletion of the private task is refused,
// and its owner's deletes it.
#[tokio::test]
async fn the_application_s_policy_judges_a_deletion_by_the_id_it_names() {
    let set = composed(server());

    let refused = refusal(
        &set,
        person(),
        "clerkenwell.document.delete",
        deletion(PRIVATE_TASK, "remove"),
    )
    .await;
    let owned = call(
        &set,
        grant("owner", EVERY_SCOPE),
        "clerkenwell.document.delete",
        deletion(PRIVATE_TASK, "remove"),
    )
    .await;

    assert_eq!(refused.code, "forbidden");
    assert_eq!(refused.evidence, Evidence::NotDispatched);
    assert!(owned.is_ok(), "{owned:?}");
}

/// An application that keeps every task: it refuses each deletion, and keeps
/// the scope of each deletion it judges.
#[derive(Default)]
struct Keeping(Mutex<Vec<DocumentScope>>);

impl GrantHost for Keeping {
    fn caller(&self, auth: &OAuthContext) -> Option<Caller> {
        TasksOperations.caller(auth)
    }
}

impl OperationsHost for Keeping {
    fn validate(
        &self,
        scope: &DocumentScope,
        candidate: &CollaborationCandidate<'_>,
    ) -> Result<(), Invalid> {
        TasksOperations.validate(scope, candidate)
    }

    fn validate_deletion(&self, scope: &DocumentScope) -> Result<(), Invalid> {
        self.0.lock().unwrap().push(scope.clone());
        Err(Invalid::new("Every task is kept."))
    }
}

// The application judges a deletion by the scope of its document, before the
// store deletes it. A deletion the application refuses is refused as
// validation_failed, and the store still holds the document.
#[tokio::test]
async fn a_deletion_the_application_refuses_is_refused_as_validation_failed_and_the_document_stays()
{
    let application = Arc::new(Keeping::default());
    let set = compose(configured_as(server(), application.clone()));

    let refused = refusal(
        &set,
        person(),
        "clerkenwell.document.delete",
        deletion("task-1", "remove"),
    )
    .await;

    assert_eq!(refused.code, "validation_failed");
    assert_eq!(refused.category, Category::InvalidInput);
    let scope = DocumentScope {
        entity: "Task".to_owned(),
        id: Some("task-1".to_owned()),
        store: BTreeMap::new(),
    };
    assert_eq!(*application.0.lock().unwrap(), [scope]);
    assert_eq!(title(&set, "task-1").await, "Write the report");
}

// The reversal of a task's creation is judged as a deletion of the task. A
// reversal whose deletion the application refuses is reported refused as
// validation_failed, and the store still holds the task.
#[tokio::test]
async fn the_reversal_of_a_creation_is_judged_as_a_deletion() {
    let application = Arc::new(Keeping::default());
    let set = compose(configured_as(server(), application.clone()));
    let create = creation("task-trip", "plan", "Plan the trip");
    let created = result(&set, "clerkenwell.document.create", create).await;

    let request = revert("undo", &[&created["change"]]);
    let reverted = result(&set, "clerkenwell.document.revert", request).await;

    let reversal = &reverted["reversals"][0];
    assert_eq!(reversal["outcome"], "refused");
    assert_eq!(reversal["code"], "validation_failed");
    let scope = DocumentScope {
        entity: "Task".to_owned(),
        id: Some("task-trip".to_owned()),
        store: BTreeMap::new(),
    };
    assert_eq!(*application.0.lock().unwrap(), [scope]);
    assert_eq!(title(&set, "task-trip").await, "Plan the trip");
}

/// An application that accepts every task and keeps what its validator is
/// given: the scope, the title the store holds and the title the candidate
/// holds.
#[derive(Default)]
struct Recording(Mutex<Vec<(DocumentScope, Option<String>, String)>>);

impl GrantHost for Recording {
    fn caller(&self, auth: &OAuthContext) -> Option<Caller> {
        TasksOperations.caller(auth)
    }
}

impl OperationsHost for Recording {
    fn validate(
        &self,
        scope: &DocumentScope,
        candidate: &CollaborationCandidate<'_>,
    ) -> Result<(), Invalid> {
        let title = |task: &Value| task["title"].as_str().expect("a title").to_owned();
        self.0.lock().unwrap().push((
            scope.clone(),
            candidate.accepted.map(title),
            title(candidate.document),
        ));
        Ok(())
    }
}

#[tokio::test]
async fn the_application_judges_a_document_with_its_scope_and_the_document_its_store_holds() {
    let application = Arc::new(Recording::default());
    let set = compose(configured_as(server(), application.clone()));
    let create = creation("task-trip", "plan", "Plan the trip");
    let created = result(&set, "clerkenwell.document.create", create).await;
    let mut edit = task("task-trip");
    edit["operation_id"] = json!("rename");
    edit["etag"] = created["etag"].clone();
    edit["document"] = created["document"].clone();
    edit["document"]["title"] = json!("Pack for the trip");
    let edited = result(&set, "clerkenwell.document.edit", edit).await;
    let mut draft = task("task-trip");
    draft["draft"] = json!({
        "edited": edited["document"],
        "base_frontier_base64": edited["accepted_frontier_base64"],
    });
    draft["draft"]["edited"]["title"] = json!("Take the trip");
    let proposer = grant("editor", EVERY_SCOPE);
    let proposed = call(&set, proposer, "clerkenwell.document.propose", draft)
        .await
        .expect("the proposal")
        .result
        .expect("a result");
    let mut accept = task("task-trip");
    accept["proposal_id"] = proposed["id"].clone();
    result(&set, "clerkenwell.document.accept", accept).await;

    let scope = DocumentScope {
        entity: "Task".to_owned(),
        id: Some("task-trip".to_owned()),
        store: BTreeMap::new(),
    };
    let judged = |held: Option<&str>, title: &str| {
        (scope.clone(), held.map(str::to_owned), title.to_owned())
    };
    assert_eq!(
        *application.0.lock().unwrap(),
        [
            judged(None, "Plan the trip"),
            judged(Some("Plan the trip"), "Pack for the trip"),
            judged(Some("Pack for the trip"), "Take the trip"),
            judged(Some("Pack for the trip"), "Take the trip"),
        ]
    );
}

/// An application whose grants' calls are carried by one connection, which
/// keeps each store it is asked to ready with the caller's principal and
/// connection, and which readies no store when `unavailable` is set.
struct Readying {
    connection: ConnectionId,
    unavailable: bool,
    readied: Mutex<Vec<(String, Option<ConnectionId>, String)>>,
}

impl Readying {
    fn new(unavailable: bool) -> Self {
        Self {
            connection: ConnectionId::allocate(),
            unavailable,
            readied: Mutex::default(),
        }
    }
}

impl GrantHost for Readying {
    fn caller(&self, auth: &OAuthContext) -> Option<Caller> {
        let principal = TasksOperations.caller(auth)?.principal().clone();
        Some(Caller::new(principal, Some(self.connection)))
    }
}

impl OperationsHost for Readying {
    fn ready_store(&self, caller: &Caller, store: &str) -> Result<(), Unavailable> {
        let principal = caller.principal().id.clone();
        let readied = (principal, caller.connection(), store.to_owned());
        self.readied.lock().unwrap().push(readied);
        if self.unavailable {
            let mut unavailable = Unavailable::new("The store is closed.");
            unavailable.details = Some(json!({ "store": store }));
            return Err(unavailable);
        }
        Ok(())
    }

    fn validate(&self, _: &DocumentScope, _: &CollaborationCandidate<'_>) -> Result<(), Invalid> {
        Ok(())
    }
}

// A document operation has the application ready the store it reaches, for
// the caller the grant maps to, before it reads the store.
#[tokio::test]
async fn a_document_operation_has_the_application_ready_its_store_for_the_caller() {
    let application = Arc::new(Readying::new(false));
    let set = compose(configured_as(server(), application.clone()));

    let read = result(&set, "clerkenwell.document.get", task("task-1")).await;

    assert_eq!(read["document"]["title"], "Write the report");
    assert_eq!(
        *application.readied.lock().unwrap(),
        [(
            "person".to_owned(),
            Some(application.connection),
            clerkenwell_example_operations::TASKS_STORE.to_owned(),
        )]
    );
}

// A store the application cannot ready refuses the operation as
// store_unavailable, carrying the application's message and details, before
// the operation runs.
#[tokio::test]
async fn a_store_the_application_cannot_ready_is_refused_as_unavailable() {
    let set = compose(configured_as(server(), Arc::new(Readying::new(true))));

    let refused = refusal(&set, person(), "clerkenwell.document.get", task("task-1")).await;

    assert_eq!(
        (refused.code.as_str(), refused.category, refused.evidence),
        (
            "store_unavailable",
            Category::Unavailable,
            Evidence::NotDispatched
        )
    );
    assert_eq!(refused.message, "The store is closed.");
    assert_eq!(
        refused.details,
        Some(json!({ "store": clerkenwell_example_operations::TASKS_STORE }))
    );
}

#[tokio::test]
async fn an_edit_the_application_refuses_is_refused_as_validation_failed() {
    let set = composed(server());
    let read = result(&set, "clerkenwell.document.get", task("task-1")).await;
    let mut document = read["document"].clone();
    document["title"] = json!("");
    let mut edit = task("task-1");
    edit["operation_id"] = json!("untitle");
    edit["etag"] = read["etag"].clone();
    edit["document"] = document;

    let refused = refusal(&set, person(), "clerkenwell.document.edit", edit).await;

    assert_eq!(refused.code, "validation_failed");
    assert_eq!(refused.category, Category::InvalidInput);
}

#[tokio::test]
async fn concurrent_text_edits_from_one_frontier_merge() {
    let set = composed(server());
    let read = result(&set, "clerkenwell.document.get", task("task-2")).await;
    let replace = |operation_id: &str, replacement: &str| {
        let mut edit = task("task-2");
        edit["operation_id"] = json!(operation_id);
        edit["field_path"] = json!("notes");
        edit["frontier_base64"] = read["accepted_frontier_base64"].clone();
        edit["read"] = json!("");
        edit["replacement"] = json!(replacement);
        edit
    };

    result(
        &set,
        "clerkenwell.document.editText",
        replace("first", "Chapter one."),
    )
    .await;
    let merged = result(
        &set,
        "clerkenwell.document.editText",
        replace("second", "Chapter two."),
    )
    .await;

    let notes = merged["document"]["notes"].as_str().expect("notes");
    assert!(
        notes.contains("Chapter one.") && notes.contains("Chapter two."),
        "{notes}"
    );
}

#[tokio::test]
async fn the_private_task_is_reached_only_by_its_owner() {
    let set = composed(server());

    let refused = refusal(
        &set,
        person(),
        "clerkenwell.document.get",
        task(PRIVATE_TASK),
    )
    .await;
    let owned = call(
        &set,
        grant("owner", EVERY_SCOPE),
        "clerkenwell.document.get",
        task(PRIVATE_TASK),
    )
    .await
    .expect("the owner reads it");

    assert_eq!(refused.code, "forbidden");
    assert_eq!(refused.category, Category::Refused);
    assert_eq!(refused.evidence, Evidence::NotDispatched);
    assert_eq!(
        owned.result.expect("a result")["document"]["title"],
        "Plan the surprise"
    );
}

#[tokio::test]
async fn each_projection_mutation_and_command_is_an_operation_under_the_definition_s_namespace() {
    let set = composed(server());
    let names: Vec<String> = set
        .operations()
        .map(|operation| operation.name.to_string())
        .collect();
    assert!(names.contains(&"tasks.tasks.list".to_owned()), "{names:?}");
    assert!(names.contains(&"tasks.task.create".to_owned()), "{names:?}");
    assert!(
        names.contains(&"tasks.task.closeAll".to_owned()),
        "{names:?}"
    );
    assert!(
        !names.contains(&"tasks.tasks.authoringState".to_owned()),
        "{names:?}"
    );
    assert!(
        !names.contains(&"tasks.task.importUpdate".to_owned()),
        "{names:?}"
    );

    let created = result(
        &set,
        "tasks.task.create",
        json!({ "title": "Plan the trip" }),
    )
    .await;
    let closed = result(&set, "tasks.task.closeAll", json!({})).await;
    let listed = result(&set, "tasks.tasks.list", json!({})).await;

    let task_id = created["result"]["task_id"].clone();
    assert_eq!(closed["result"]["closed"], 3);
    let tasks = listed["snapshot"]["tasks"].as_array().expect("tasks");
    assert!(
        tasks.iter().any(|task| task["task_id"] == task_id),
        "{listed}"
    );
    assert!(
        tasks.iter().all(|task| task["status"] == "closed"),
        "{listed}"
    );
    assert!(listed["modification"].is_u64(), "{listed}");
}

/// A command the definition says changes state is a mutation that takes
/// the namespace's write scope, though it touches no entity: the list's name
/// is state no document holds. A command that touches an entity is a mutation
/// too.
///
/// The list is renamed twice, and the second call returns the name the first
/// gave. A grant with the read scope alone is refused before the command
/// runs: a third call still returns the second name.
#[tokio::test]
async fn a_command_that_changes_state_no_entity_holds_is_a_mutation() {
    let set = composed(server());
    let operation = |name: &str| {
        set.operations()
            .find(|operation| operation.name.as_str() == name)
            .unwrap_or_else(|| panic!("{name}"))
            .clone()
    };

    result(&set, "tasks.list.rename", json!({ "name": "Errands" })).await;
    let renamed = result(&set, "tasks.list.rename", json!({ "name": "Chores" })).await;
    let refused = call(
        &set,
        grant("reader", &["tasks:read"]),
        "tasks.list.rename",
        json!({ "name": "Tasks" }),
    )
    .await
    .expect_err("a reader does not rename the list");
    let after = result(&set, "tasks.list.rename", json!({ "name": "Tasks" })).await;

    for name in ["tasks.list.rename", "tasks.task.closeAll"] {
        let operation = operation(name);
        assert_eq!(operation.effect, clapham::Effect::Mutation, "{name}");
        assert_eq!(operation.scopes, ["tasks:write"], "{name}");
        assert!(!operation.idempotent, "{name}");
    }
    assert_eq!(renamed["result"]["previous"], "Errands");
    assert_eq!(refused.code, "insufficient_scope");
    assert_eq!(after["result"]["previous"], "Chores");
}

#[tokio::test]
async fn the_generated_operations_leave_the_private_task_out() {
    let set = composed(server());

    let listed = result(&set, "tasks.tasks.list", json!({})).await;
    result(&set, "tasks.task.closeAll", json!({})).await;
    let private = call(
        &set,
        grant("owner", EVERY_SCOPE),
        "clerkenwell.document.get",
        task(PRIVATE_TASK),
    )
    .await
    .expect("the owner reads it");

    let tasks = listed["snapshot"]["tasks"].as_array().expect("tasks");
    assert!(
        tasks.iter().all(|task| task["task_id"] != PRIVATE_TASK),
        "{listed}"
    );
    assert_eq!(
        private.result.expect("a result")["document"]["status"],
        "open"
    );
}

#[tokio::test]
async fn a_creation_a_whole_document_edit_and_a_deletion_are_idempotent_and_a_text_edit_is_not() {
    let set = composed(server());
    let idempotent = |name: &str| {
        set.operations()
            .find(|operation| operation.name.as_str() == name)
            .unwrap_or_else(|| panic!("{name}"))
            .idempotent
    };

    assert!(idempotent("clerkenwell.document.create"));
    assert!(idempotent("clerkenwell.document.edit"));
    assert!(idempotent("clerkenwell.document.delete"));
    assert!(!idempotent("clerkenwell.document.editText"));
}

#[tokio::test]
async fn an_edit_retried_once_its_operation_is_no_longer_retained_is_refused_as_stale() {
    let set = composed(server());
    let rename = |read: &Value, operation_id: &str, title: &str| {
        let mut document = read["document"].clone();
        document["title"] = json!(title);
        let mut edit = task("task-1");
        edit["operation_id"] = json!(operation_id);
        edit["etag"] = read["etag"].clone();
        edit["document"] = document;
        edit
    };
    let read = result(&set, "clerkenwell.document.get", task("task-1")).await;
    let first = rename(&read, "first", "First");
    result(&set, "clerkenwell.document.edit", first.clone()).await;
    for later in 0..clerkenwell_example_operations::COMMIT_POLICY.retained_operations {
        let read = result(&set, "clerkenwell.document.get", task("task-1")).await;
        let title = format!("Later {later}");
        result(
            &set,
            "clerkenwell.document.edit",
            rename(&read, &title, &title),
        )
        .await;
    }
    let before = result(&set, "clerkenwell.document.get", task("task-1")).await;

    let refused = refusal(&set, person(), "clerkenwell.document.edit", first).await;

    assert_eq!(refused.code, "collaboration_revision");
    let after = result(&set, "clerkenwell.document.get", task("task-1")).await;
    assert_eq!(after, before, "the retry changed nothing");
}

#[tokio::test]
async fn a_write_under_a_blank_operation_id_is_refused_as_invalid_input() {
    let set = composed(server());
    let first = result(&set, "clerkenwell.document.get", task("task-1")).await;
    let second = result(&set, "clerkenwell.document.get", task("task-2")).await;
    let mut edit = task("task-1");
    edit["operation_id"] = json!(" ");
    edit["etag"] = first["etag"].clone();
    edit["document"] = first["document"].clone();
    let mut text = task("task-2");
    text["operation_id"] = json!(" ");
    text["field_path"] = json!("notes");
    text["frontier_base64"] = second["accepted_frontier_base64"].clone();
    text["read"] = json!("");
    text["replacement"] = json!("Blank.");

    for (name, input) in [
        (
            "clerkenwell.document.create",
            creation("task-trip", " ", "Plan the trip"),
        ),
        ("clerkenwell.document.edit", edit),
        ("clerkenwell.document.editText", text),
        ("clerkenwell.document.delete", deletion("task-1", " ")),
    ] {
        let refused = refusal(&set, person(), name, input).await;
        assert_eq!(refused.code, "invalid_collaboration_operation_id", "{name}");
        assert_eq!(refused.category, Category::InvalidInput, "{name}");
    }
}

#[tokio::test]
async fn a_generated_operation_is_refused_to_a_grant_without_its_scope() {
    let set = composed(server());
    let reader = grant("reader", &["tasks:read"]);

    let refused = refusal(
        &set,
        reader.clone(),
        "tasks.task.create",
        json!({ "title": "Plan" }),
    )
    .await;
    let listed = call(&set, reader, "tasks.tasks.list", json!({})).await;

    assert_eq!(refused.category, Category::Refused);
    assert_eq!(refused.evidence, Evidence::NotDispatched);
    assert!(listed.is_ok(), "{listed:?}");
}

#[tokio::test]
async fn a_recovery_operation_is_refused_to_a_grant_without_its_scope() {
    let set = composed(server());
    let operator = grant(
        "operator",
        &[
            clerkenwell_operations::RECOVERY_READ,
            clerkenwell_operations::RECOVERY_ADMIN,
        ],
    );
    let reset = json!({ "store": "tasks", "entity": "Task", "id": "task-1" });

    let refused = refusal(
        &set,
        operator.clone(),
        "clerkenwell.recovery.reset",
        reset.clone(),
    )
    .await;
    let stores = call(&set, operator, "clerkenwell.recovery.stores", json!({}))
        .await
        .expect("the stores");
    result(&set, "clerkenwell.recovery.reset", reset).await;
    let absent = refusal(&set, person(), "clerkenwell.document.get", task("task-1")).await;

    assert_eq!(refused.category, Category::Refused);
    assert_eq!(refused.evidence, Evidence::NotDispatched);
    assert_eq!(
        stores.result.expect("a result"),
        json!({ "stores": ["tasks"] })
    );
    assert_eq!(absent.code, "collaboration_document_not_found");
}

#[tokio::test]
async fn a_held_workspace_is_recovered_without_a_server() {
    let tasks = Tasks::seeded(&[("task-1", "Write the report")], clock(), monotonic());
    let authoring = clerkenwell_session::ProjectionHost::authoring_states(&tasks)
        .expect("the tasks' authoring states")
        .clone();
    let set = clapham::compose_with_options(
        vec![
            clerkenwell_clapham::contribute_held(authoring, Arc::new(TasksOperations))
                .expect("the recovery operations"),
        ],
        Bounds::default(),
        ComposeOptions::default(),
    )
    .expect("the recovery operations compose");

    let verified = result(
        &set,
        "clerkenwell.recovery.verify",
        json!({ "store": "tasks", "entity": "Task", "id": "task-1" }),
    )
    .await;

    assert_eq!(verified["valid"], true);
    assert_eq!(verified["id"], "task-1");
}

/// A WebSocket connection, and the frames of a message it has read that the
/// test has yet to take.
struct Socket {
    stream: tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >,
    pending: std::collections::VecDeque<Value>,
}

impl std::ops::Deref for Socket {
    type Target = tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >;

    fn deref(&self) -> &Self::Target {
        &self.stream
    }
}

impl std::ops::DerefMut for Socket {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.stream
    }
}

async fn connect(url: String) -> Socket {
    let (stream, _) = tokio_tungstenite::connect_async(url)
        .await
        .expect("a connection");
    Socket {
        stream,
        pending: Default::default(),
    }
}

/// The frames of `message`, in order: the frames of a batch, or the message
/// itself.
fn frames(message: &str) -> Vec<Value> {
    match serde_json::from_str(message).expect("a JSON message") {
        Value::Array(frames) => frames,
        frame => vec![frame],
    }
}

/// The next frame `socket` receives, taking the frames of a batch in turn.
async fn next(socket: &mut Socket) -> Value {
    while socket.pending.is_empty() {
        let message = tokio::time::timeout(Duration::from_secs(5), socket.stream.next())
            .await
            .expect("a message in time")
            .expect("an open connection")
            .expect("a message");
        if let Message::Text(text) = message {
            socket.pending.extend(frames(text.as_str()));
        }
    }
    socket.pending.pop_front().expect("a frame")
}

/// The next `count` frames a session sends on `rx`, taking the frames of a
/// batch in turn.
async fn session_frames(
    rx: &mut futures_channel::mpsc::Receiver<String>,
    count: usize,
) -> Vec<Value> {
    let mut taken = Vec::new();
    while taken.len() < count {
        let message = tokio::time::timeout(Duration::from_secs(5), rx.next())
            .await
            .expect("a message in time")
            .expect("an open session");
        taken.extend(frames(&message));
    }
    assert_eq!(taken.len(), count, "{taken:?}");
    taken
}

async fn subscribe(socket: &mut Socket, id: u64, projection: &str, params: Value) {
    socket
        .send(Message::Text(
            json!({
                "jsonrpc": "2.0",
                "id": id,
                "method": "projection.subscribe",
                "params": { "projection": projection, "params": params },
            })
            .to_string()
            .into(),
        ))
        .await
        .expect("a sent frame");
    assert_eq!(next(socket).await["id"], json!(id));
    let snapshot = next(socket).await;
    assert_eq!(snapshot["params"]["kind"], "snapshot", "{snapshot}");
}

#[tokio::test]
async fn a_subscriber_takes_the_change_of_an_edit_and_of_a_mutation_made_through_the_operations() {
    let server = server();
    let set = composed(server.clone());
    let router = server.clone().router("/projections", |_| {
        Some(Principal::new("subscriber", ActorKind::Human))
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("a listener");
    let address = listener.local_addr().expect("an address");
    tokio::spawn(async move { axum::serve(listener, router).await });
    let mut socket = connect(format!("ws://{address}/projections")).await;
    subscribe(&mut socket, 1, "tasks.list", json!({})).await;
    subscribe(
        &mut socket,
        2,
        "tasks.authoringState",
        json!({ "task_id": "task-1" }),
    )
    .await;

    result(
        &set,
        "tasks.task.create",
        json!({ "title": "Plan the trip" }),
    )
    .await;
    let listed = next(&mut socket).await;
    let read = result(&set, "clerkenwell.document.get", task("task-1")).await;
    let mut document = read["document"].clone();
    document["title"] = json!("Write the summary");
    let mut edit = task("task-1");
    edit["operation_id"] = json!("rename");
    edit["etag"] = read["etag"].clone();
    edit["document"] = document;
    result(&set, "clerkenwell.document.edit", edit).await;
    let edited = [next(&mut socket).await, next(&mut socket).await];

    assert_eq!(listed["params"]["kind"], "patch", "{listed}");
    assert!(
        listed["params"]["patch"]["value"]["tasks"]
            .as_array()
            .is_some_and(|tasks| tasks.iter().any(|task| task["title"] == "Plan the trip")),
        "{listed}"
    );
    // The edit reaches the task list, as the store announced it, and the
    // task's authoring state.
    let renamed = |frame: &Value| {
        frame["params"]["patch"]["value"]["tasks"]
            .as_array()
            .is_some_and(|tasks| {
                tasks
                    .iter()
                    .any(|task| task["title"] == "Write the summary")
            })
    };
    assert!(edited.iter().any(renamed), "{edited:?}");
    assert!(
        edited
            .iter()
            .all(|frame| frame["params"]["kind"] == "patch"),
        "{edited:?}"
    );
}

#[tokio::test]
async fn only_an_operation_that_writes_nothing_is_a_query() {
    let set = composed(server());
    let effect = |name: &str| {
        set.operations()
            .find(|operation| operation.name.as_str() == name)
            .unwrap_or_else(|| panic!("{name}"))
            .effect
    };
    let stored = json!({ "store": "tasks", "entity": "Task", "id": "task-1" });
    let audited = |set: &ComposedSet| {
        let set = set.clone();
        async move {
            result(
                &set,
                "clerkenwell.recovery.audit",
                json!({ "store": "tasks" }),
            )
            .await["records"]
                .as_array()
                .expect("records")
                .len()
        }
    };

    let before = audited(&set).await;
    for (name, input) in [
        ("clerkenwell.document.list", json!({ "entity": "Task" })),
        ("clerkenwell.document.get", task("task-1")),
        ("clerkenwell.recovery.stores", json!({})),
        ("clerkenwell.recovery.verify", stored.clone()),
        ("clerkenwell.recovery.audit", json!({ "store": "tasks" })),
    ] {
        assert_eq!(effect(name), clapham::Effect::Query, "{name}");
        result(&set, name, input).await;
    }
    assert_eq!(audited(&set).await, before, "the queries recorded nothing");
    result(&set, "clerkenwell.recovery.export", stored).await;

    assert_eq!(
        effect("clerkenwell.recovery.export"),
        clapham::Effect::Administrative
    );
    assert_eq!(audited(&set).await, before + 1, "the export is audited");
}

#[tokio::test]
async fn history_watch_and_blame_deliver_the_same_accepted_record() {
    use clerkenwell_store::CollaborationDocumentId;
    let server = server();
    let set = composed(server.clone());
    let doc = CollaborationDocumentId::new("Task", "task-1");
    let initial = result(&set, "clerkenwell.document.history", task("task-1")).await;
    assert_eq!(initial["records"].as_array().unwrap().len(), 1);
    let after = initial["through"].clone();
    let input = json!({"entity":"Task","id":"task-1","after":after});
    let router = server.clone().router("/events", |_| {
        Some(Principal::new("reader", ActorKind::Human))
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, router).await });
    let mut socket = connect(format!("ws://{address}/events")).await;
    let request = |id, params: Value| {
        Message::Text(
            json!({"jsonrpc":"2.0","id":id,"method":"document.watch","params":params})
                .to_string()
                .into(),
        )
    };
    socket.send(request(1, task(PRIVATE_TASK))).await.unwrap();
    assert!(next(&mut socket).await["error"].is_object());
    socket.send(request(2, input.clone())).await.unwrap();
    assert_eq!(next(&mut socket).await["result"]["cursor"], after);

    server
        .application()
        .service()
        .delete(&Principal::new("owner", ActorKind::Human), &doc)
        .unwrap();
    let history = result(&set, "clerkenwell.document.history", input.clone()).await;
    let terminal = &history["records"][0];
    let delivered = next(&mut socket).await;
    assert_eq!(delivered["method"], "document.change");
    assert_eq!(&delivered["params"]["event"], terminal);
    assert_eq!(next(&mut socket).await["params"]["kind"], "end");
    let (mut tx, requests) = futures_channel::mpsc::channel(4);
    let (responses, mut rx) = futures_channel::mpsc::channel(4);
    let frames = server
        .clone()
        .try_serve_frames(
            requests.map(Ok::<_, std::convert::Infallible>),
            responses,
            Principal::new("reader", ActorKind::Human),
        )
        .unwrap();
    let driver = tokio::spawn(frames);
    tx.send(request(3, input.clone()).into_text().unwrap().to_string())
        .await
        .unwrap();
    let ipc = session_frames(&mut rx, 3).await;
    assert_eq!(ipc[0]["result"]["cursor"], after);
    assert_eq!(&ipc[1]["params"]["event"], terminal);
    assert_eq!(ipc[2]["params"]["kind"], "end");
    drop(tx);
    driver.await.unwrap();
    let mut blame = task("task-1");
    blame["path"] = json!([{"field":"title"}]);
    assert_eq!(
        &result(&set, "clerkenwell.document.blame", blame).await,
        terminal
    );
    let records = Arc::new(std::sync::Mutex::new(Vec::new()));
    let sink = records.clone();
    set.call(
        &set.all(),
        person(),
        "clerkenwell.document.watch",
        input,
        RecordSink::new(move |record| {
            sink.lock().unwrap().push(record);
            async { Ok(()) }
        }),
        Cancellation::new(),
        false,
    )
    .await
    .unwrap();
    assert_eq!(*records.lock().unwrap(), vec![terminal.clone()]);
    for name in ["history", "watch", "blame"] {
        let mut params = task(PRIVATE_TASK);
        if name == "blame" {
            params["path"] = json!([]);
        }
        assert_eq!(
            refusal(
                &set,
                person(),
                &format!("clerkenwell.document.{name}"),
                params
            )
            .await
            .code,
            "forbidden"
        );
    }
}

#[tokio::test]
async fn a_session_reviewer_observes_and_accepts_a_clapham_agents_proposal() {
    let server = server();
    let set = composed(server.clone());
    let agent = || grant("editor", EVERY_SCOPE).with_claim(ACTOR_KIND, json!("agent"));
    let read = result(&set, "clerkenwell.document.get", task("task-1")).await;
    let mut edited = read["document"].clone();
    edited["title"] = json!("Reviewed");
    let router = server.router("/events", |_| {
        Some(Principal::new("reviewer", ActorKind::Human))
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, router).await });
    let mut socket = connect(format!("ws://{address}/events")).await;
    let rpc = |id: u32, method: &str, params: Value| {
        Message::Text(
            json!({"jsonrpc":"2.0","id":id,"method":method,"params":params})
                .to_string()
                .into(),
        )
    };
    socket
        .send(rpc(1, "document.proposals.watch", task(PRIVATE_TASK)))
        .await
        .unwrap();
    assert!(next(&mut socket).await["error"].is_object());
    socket
        .send(rpc(2, "document.proposals.watch", task("task-1")))
        .await
        .unwrap();
    let subscription = next(&mut socket).await["result"].clone();
    assert_eq!(subscription["proposals"], json!([]));
    let edit = json!({"entity":"Task","id":"task-1","operation_id":"direct","etag":read["etag"],"document":edited});
    assert_eq!(
        refusal(&set, agent(), "clerkenwell.document.edit", edit)
            .await
            .code,
        "proposal_required"
    );
    let draft = json!({"entity":"Task","id":"task-1","draft":{"edited":edited,"base_frontier_base64":read["accepted_frontier_base64"],"intent":"rename"}});
    let open = call(&set, agent(), "clerkenwell.document.propose", draft.clone())
        .await
        .unwrap()
        .result
        .unwrap();
    let snapshot = next(&mut socket).await;
    assert_eq!(snapshot["method"], "document.proposals.update");
    assert_eq!(snapshot["params"]["proposals"], json!([open]));
    let proposal = json!({"entity":"Task","id":"task-1","proposal_id":open["id"]});
    assert_eq!(
        refusal(
            &set,
            agent(),
            "clerkenwell.document.accept",
            proposal.clone()
        )
        .await
        .code,
        "proposal_self_acceptance"
    );
    socket
        .send(rpc(3, "document.accept", proposal.clone()))
        .await
        .unwrap();
    let accepted = next(&mut socket).await["result"].clone();
    assert_eq!(accepted["status"]["state"], "accepted");
    assert_eq!(accepted["status"]["by"]["id"], "reviewer");
    assert_eq!(
        next(&mut socket).await["params"]["proposals"],
        json!([accepted])
    );
    assert_eq!(
        result(&set, "clerkenwell.document.proposal", proposal).await,
        accepted
    );
    let read = result(&set, "clerkenwell.document.get", task("task-1")).await;
    assert_eq!(read["document"]["title"], "Reviewed");
    assert_eq!(accepted["status"]["generation"], read["generation"]);
    socket
        .send(rpc(
            4,
            "document.unwatch",
            json!({"subscription_id":subscription["subscription_id"]}),
        ))
        .await
        .unwrap();
    assert!(next(&mut socket).await["result"].is_object());
    edited["title"] = json!("Direct again");
    call(&set,agent(),"clerkenwell.document.edit",json!({"entity":"Task","id":"task-1","operation_id":"direct-after","etag":read["etag"],"document":edited})).await.unwrap();
}

/// Sets the title of the task `id` as `auth`, and returns the change the
/// store journalled for the edit.
async fn retitle(set: &ComposedSet, auth: OAuthContext, id: &str, title: &str) -> Value {
    let read = call(set, auth.clone(), "clerkenwell.document.get", task(id))
        .await
        .expect("the task")
        .result
        .expect("a result");
    let mut edit = task(id);
    edit["operation_id"] = json!(format!("retitle-{title}"));
    edit["etag"] = read["etag"].clone();
    edit["document"] = read["document"].clone();
    edit["document"]["title"] = json!(title);
    let edited = call(set, auth, "clerkenwell.document.edit", edit)
        .await
        .expect("the edit")
        .result
        .expect("a result");
    assert!(edited["change"].is_object(), "an edit names its change");
    edited["change"].clone()
}

/// The title the store holds for the task `id`.
async fn title(set: &ComposedSet, id: &str) -> Value {
    result(set, "clerkenwell.document.get", task(id)).await["document"]["title"].clone()
}

/// A reversal of `changes`, each of a task in the tasks' one store.
fn revert(operation_id: &str, changes: &[&Value]) -> Value {
    let changes: Vec<Value> = changes
        .iter()
        .map(|change| json!({ "change": change }))
        .collect();
    json!({ "operation_id": operation_id, "changes": changes })
}

// One reversal names an edit of each of two tasks. Both tasks read as they
// did before the edits. The result reports each change as reversed, in the
// order the request names them, with the change its reversal was journalled
// as.
#[tokio::test]
async fn a_reversal_reverses_changes_of_several_documents_and_reports_each() {
    let set = composed(server());
    let originals = [title(&set, "task-1").await, title(&set, "task-2").await];
    let first = retitle(&set, person(), "task-1", "Renamed").await;
    let second = retitle(&set, person(), "task-2", "Reread").await;

    let request = revert("undo", &[&first, &second]);
    let reverted = result(&set, "clerkenwell.document.revert", request).await;

    assert_eq!(
        [title(&set, "task-1").await, title(&set, "task-2").await],
        originals
    );
    let reversals = reverted["reversals"].as_array().expect("reversals");
    assert_eq!(reversals.len(), 2);
    for (reversal, change) in reversals.iter().zip([&first, &second]) {
        assert_eq!(reversal["outcome"], "reversed");
        assert_eq!(&reversal["change"], change);
        assert_eq!(reversal["by"]["resource_id"], change["resource_id"]);
        assert_ne!(&reversal["by"], change);
    }
}

// A reversal names a task's creation and then an edit of the task. The edit
// is reversed first, while the task is stored, then the creation, which
// deletes the task.
#[tokio::test]
async fn the_changes_of_a_reversal_are_reversed_newest_first() {
    let set = composed(server());
    let create = creation("task-trip", "plan", "Plan the trip");
    let created = result(&set, "clerkenwell.document.create", create).await;
    let edit = retitle(&set, person(), "task-trip", "Pack for the trip").await;

    let request = revert("undo", &[&created["change"], &edit]);
    let reverted = result(&set, "clerkenwell.document.revert", request).await;

    let reversals = reverted["reversals"].as_array().expect("reversals");
    assert!(reversals
        .iter()
        .all(|reversal| reversal["outcome"] == "reversed"));
    let read = refusal(
        &set,
        person(),
        "clerkenwell.document.get",
        task("task-trip"),
    )
    .await;
    assert_eq!(read.code, "collaboration_document_not_found");
}

// A change the store does not reverse is reported as refused, with the code
// of its refusal, and the other change of its store is withheld: neither
// task is reversed. The refused change names a generation its task's journal
// does not hold.
#[tokio::test]
async fn a_refused_reversal_withholds_the_other_changes_of_its_store() {
    let set = composed(server());
    let edit = retitle(&set, person(), "task-1", "Renamed").await;
    let mut unheld = retitle(&set, person(), "task-2", "Reread").await;
    unheld["generation"] = json!(99);

    let request = revert("undo", &[&edit, &unheld]);
    let reverted = result(&set, "clerkenwell.document.revert", request).await;

    assert_eq!(reverted["reversals"][0]["outcome"], "refused");
    assert_eq!(
        reverted["reversals"][0]["code"],
        "collaboration_reversal_withheld"
    );
    assert_eq!(reverted["reversals"][1]["outcome"], "refused");
    assert_eq!(reverted["reversals"][1]["code"], "history_unavailable");
    assert_eq!(reverted["reversals"][1]["change"], unheld);
    assert_eq!(title(&set, "task-1").await, "Renamed");
    assert_eq!(title(&set, "task-2").await, "Reread");
}

// A reversal that names a change of a document the grant may not reach is
// refused as forbidden before it runs: the change of the document the grant
// may reach is not reversed.
#[tokio::test]
async fn a_reversal_that_names_a_document_the_grant_may_not_reach_is_refused_whole() {
    let set = composed(server());
    let edit = retitle(&set, person(), "task-1", "Renamed").await;
    let owner = grant("owner", EVERY_SCOPE);
    let private = retitle(&set, owner, PRIVATE_TASK, "Replanned").await;

    let request = revert("undo", &[&edit, &private]);
    let refused = refusal(&set, person(), "clerkenwell.document.revert", request).await;

    assert_eq!(refused.code, "forbidden");
    assert_eq!(title(&set, "task-1").await, "Renamed");
}

// A reversal sent again under its operation id reports the changes the first
// was journalled as.
#[tokio::test]
async fn a_retried_reversal_reports_the_changes_the_first_made() {
    let set = composed(server());
    let edit = retitle(&set, person(), "task-1", "Renamed").await;
    let request = revert("undo", &[&edit]);

    let first = result(&set, "clerkenwell.document.revert", request.clone()).await;
    let retried = result(&set, "clerkenwell.document.revert", request).await;

    assert_eq!(first["reversals"][0]["outcome"], "reversed");
    assert_eq!(retried, first);
}

// A reversal with a blank operation id is refused whole, and reverses
// nothing.
#[tokio::test]
async fn a_reversal_without_an_operation_id_is_refused() {
    let set = composed(server());
    let edit = retitle(&set, person(), "task-1", "Renamed").await;

    let request = revert(" ", &[&edit]);
    let refused = refusal(&set, person(), "clerkenwell.document.revert", request).await;

    assert_eq!(refused.code, "invalid_collaboration_operation_id");
    assert_eq!(title(&set, "task-1").await, "Renamed");
}

// The application judges the document a reversal would leave, with the scope
// of the change's document and the document its store holds. A reversal the
// application refuses is reported as refused, and its change stays.
#[tokio::test]
async fn the_application_judges_the_document_a_reversal_would_leave() {
    let application = Arc::new(Recording::default());
    let set = compose(configured_as(server(), application.clone()));
    let original = title(&set, "task-1").await;
    let edit = retitle(&set, person(), "task-1", "Renamed").await;

    let request = revert("undo", &[&edit]);
    result(&set, "clerkenwell.document.revert", request).await;

    let scope = DocumentScope {
        entity: "Task".to_owned(),
        id: Some("task-1".to_owned()),
        store: BTreeMap::new(),
    };
    let original = original.as_str().expect("a title").to_owned();
    assert_eq!(
        application.0.lock().unwrap().last(),
        Some(&(scope, Some("Renamed".to_owned()), original))
    );
}

// A session reverses a change of a document its principal may reach, and
// reports a change of a document the host does not route for the principal
// as refused.
#[tokio::test]
async fn a_session_reverses_changes_and_reports_an_unreachable_document_as_refused() {
    let server = server();
    let set = composed(server.clone());
    let original = title(&set, "task-1").await;
    let edit = retitle(&set, person(), "task-1", "Renamed").await;
    let owner = grant("owner", EVERY_SCOPE);
    let private = retitle(&set, owner, PRIVATE_TASK, "Replanned").await;
    let (mut tx, incoming) = futures_channel::mpsc::channel(4);
    let (out, mut rx) = futures_channel::mpsc::channel(4);
    let driver = tokio::spawn(
        server
            .try_serve_frames(
                incoming.map(Ok::<_, std::convert::Infallible>),
                out,
                Principal::new("person", ActorKind::Human),
            )
            .unwrap(),
    );

    let request = revert("undo", &[&edit, &private]);
    let reverted = frame_request(&mut tx, &mut rx, "document.revert", request).await;

    assert_eq!(reverted["reversals"][0]["outcome"], "reversed");
    assert_eq!(reverted["reversals"][0]["change"], edit);
    assert_eq!(reverted["reversals"][1]["outcome"], "refused");
    assert_eq!(reverted["reversals"][1]["code"], "not_found");
    assert_eq!(title(&set, "task-1").await, original);
    drop(tx);
    driver.await.unwrap();
}

// A session creates a task and deletes it as the session's principal, and
// the reversal of the deletion's change restores the task. A deletion of a
// task the host does not route for the principal is refused as not found.
#[tokio::test]
async fn a_session_creates_and_deletes_a_document_and_reverses_the_deletion() {
    let server = server();
    let set = composed(server.clone());
    let (mut tx, incoming) = futures_channel::mpsc::channel(4);
    let (out, mut rx) = futures_channel::mpsc::channel(4);
    let driver = tokio::spawn(
        server
            .try_serve_frames(
                incoming.map(Ok::<_, std::convert::Infallible>),
                out,
                Principal::new("person", ActorKind::Human),
            )
            .unwrap(),
    );

    let create = creation("task-trip", "plan", "Plan the trip");
    let created = frame_request(&mut tx, &mut rx, "document.create", create).await;
    assert_eq!(created["duplicate"], false);
    assert_eq!(title(&set, "task-trip").await, "Plan the trip");
    let deleted = frame_request(
        &mut tx,
        &mut rx,
        "document.delete",
        deletion("task-trip", "remove"),
    )
    .await;
    let absent = refusal(
        &set,
        person(),
        "clerkenwell.document.get",
        task("task-trip"),
    )
    .await;
    assert_eq!(absent.code, "collaboration_document_not_found");
    let undo = revert("undo", &[&deleted["change"]]);
    frame_request(&mut tx, &mut rx, "document.revert", undo).await;
    assert_eq!(title(&set, "task-trip").await, "Plan the trip");
    tx.send(
        json!({
            "jsonrpc": "2.0", "id": 2, "method": "document.delete",
            "params": deletion(PRIVATE_TASK, "remove"),
        })
        .to_string(),
    )
    .await
    .unwrap();
    let reply = session_frames(&mut rx, 1).await.remove(0);
    assert_eq!(reply["error"]["data"]["code"], "not_found", "{reply}");
    drop(tx);
    driver.await.unwrap();
}

/// Sends a request on a session and returns its result and the `then`
/// frames the session sends after its response.
async fn frame_exchange(
    tx: &mut futures_channel::mpsc::Sender<String>,
    rx: &mut futures_channel::mpsc::Receiver<String>,
    method: &str,
    params: Value,
    then: usize,
) -> (Value, Vec<Value>) {
    tx.send(json!({"jsonrpc":"2.0","id":1,"method":method,"params":params}).to_string())
        .await
        .unwrap();
    let mut frames = session_frames(rx, 1 + then).await;
    let reply = frames.remove(0);
    assert_eq!(reply["id"], 1, "{reply}");
    assert!(reply["error"].is_null(), "{reply}");
    (reply["result"].clone(), frames)
}

async fn frame_request(
    tx: &mut futures_channel::mpsc::Sender<String>,
    rx: &mut futures_channel::mpsc::Receiver<String>,
    method: &str,
    params: Value,
) -> Value {
    frame_exchange(tx, rx, method, params, 0).await.0
}

#[tokio::test]
async fn session_proposals_can_be_read_rejected_and_withdrawn() {
    let server = server();
    let set = composed(server.clone());
    let read = result(&set, "clerkenwell.document.get", task("task-1")).await;
    let mut edited = read["document"].clone();
    edited["title"] = json!("Draft title");
    let propose = json!({"entity":"Task","id":"task-1","draft":{"edited":edited,"base_frontier_base64":read["accepted_frontier_base64"]}});
    let (mut tx, incoming) = futures_channel::mpsc::channel(4);
    let (out, mut rx) = futures_channel::mpsc::channel(4);
    let driver = tokio::spawn(
        server
            .try_serve_frames(
                incoming.map(Ok::<_, std::convert::Infallible>),
                out,
                Principal::new("author", ActorKind::Agent),
            )
            .unwrap(),
    );
    for decision in ["withdraw", "reject"] {
        let open = frame_request(&mut tx, &mut rx, "document.propose", propose.clone()).await;
        let mut input = task("task-1");
        input["proposal_id"] = open["id"].clone();
        assert_eq!(
            frame_request(&mut tx, &mut rx, "document.proposal", input.clone()).await,
            open
        );
        if decision == "withdraw" {
            assert_eq!(
                frame_request(&mut tx, &mut rx, "document.withdraw", input).await["status"]
                    ["state"],
                "withdrawn"
            );
        } else {
            input["reason"] = json!("Duplicate suggestion");
            assert_eq!(
                frame_request(&mut tx, &mut rx, "document.reject", input).await["status"]["reason"],
                "Duplicate suggestion"
            );
        }
    }
    assert_eq!(
        frame_request(&mut tx, &mut rx, "document.proposals", task("task-1"))
            .await
            .as_array()
            .unwrap()
            .len(),
        2
    );
    tx.send(json!({"jsonrpc":"2.0","method":"document.propose","params":propose}).to_string())
        .await
        .unwrap();
    let proposals = frame_request(&mut tx, &mut rx, "document.proposals", task("task-1")).await;
    let open = proposals
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["status"]["state"] == "open")
        .expect("the notification opened a proposal");
    let input = json!({"entity":"Task","id":"task-1","proposal_id":open["id"]});
    tx.send(json!({"jsonrpc":"2.0","method":"document.withdraw","params":input}).to_string())
        .await
        .unwrap();
    assert_eq!(
        frame_request(&mut tx, &mut rx, "document.proposal", input).await["status"]["state"],
        "withdrawn"
    );
    drop(tx);
    driver.await.unwrap();
}

#[tokio::test]
async fn authoring_presence_ends_on_unsubscribe_and_disconnect() {
    let server = server();
    let set = composed(server.clone());
    let (mut tx, incoming) = futures_channel::mpsc::channel(4);
    let (out, mut rx) = futures_channel::mpsc::channel(4);
    let driver = tokio::spawn(
        server
            .try_serve_frames(
                incoming.map(Ok::<_, std::convert::Infallible>),
                out,
                Principal::new("subscriber", ActorKind::Human),
            )
            .unwrap(),
    );
    async fn agent_edit(set: &ComposedSet, title: &str) -> Result<Outcome, Refusal> {
        let read = result(set, "clerkenwell.document.get", task("task-1")).await;
        let mut edited = read["document"].clone();
        edited["title"] = json!(title);
        call(set, grant("editor",EVERY_SCOPE).with_claim(ACTOR_KIND,json!("agent")), "clerkenwell.document.edit", json!({"entity":"Task","id":"task-1","document":edited,"etag":read["etag"],"operation_id":title})).await
    }
    let subscribe = json!({"projection":"tasks.authoringState","params":{"task_id":"task-1"}});
    for unsubscribe in [true, false] {
        let (sub, then) = frame_exchange(
            &mut tx,
            &mut rx,
            "projection.subscribe",
            subscribe.clone(),
            1,
        )
        .await;
        let snapshot = &then[0];
        assert_eq!(snapshot["params"]["kind"], "snapshot");
        assert_eq!(
            agent_edit(&set, "Present").await.unwrap_err().code,
            "proposal_required"
        );
        if unsubscribe {
            let answer = frame_request(
                &mut tx,
                &mut rx,
                "projection.unsubscribe",
                json!({"subscription_id":sub["subscription_id"]}),
            )
            .await;
            assert_eq!(answer["removed"], true);
            agent_edit(&set, "Unsubscribed").await.unwrap();
        }
    }
    drop(tx);
    driver.await.unwrap();
    agent_edit(&set, "Disconnected").await.unwrap();
}
