//! Clerkenwell's operations over the tasks, called through their catalogue as
//! a front end that takes JSON calls them.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use clerkenwell_axum::ProjectionServer;
use clerkenwell_events::{ActorKind, Principal};
use clerkenwell_example_operations::operations::{self, TasksOperations};
use clerkenwell_example_operations::Tasks;
use clerkenwell_operations::{
    Call, Catalogue, Category, Dispatch, DocumentInput, Kind, Records, Refusal, VisitInputs,
};
use clerkenwell_session::Caller;
use clerkenwell_store::WallClock;
use schemars::generate::SchemaSettings;
use schemars::JsonSchema;
use serde::de::DeserializeOwned;
use serde_json::{json, Map, Value};

/// The catalogue of a server of freshly seeded tasks.
/// The tasks' server, on a clock fixed at one moment.
fn server() -> Arc<ProjectionServer<Tasks>> {
    operations::server(
        WallClock::new(|| std::time::UNIX_EPOCH),
        clerkenwell_session::MonotonicClock::new(|| std::time::Duration::ZERO),
    )
}

fn tasks() -> Catalogue {
    clerkenwell_operations::catalogue(&server(), Arc::new(TasksOperations))
        .expect("every entry of the tasks definition is an operation")
}

fn person() -> Call {
    Call::new(Caller::new(
        Principal::new("person", ActorKind::Human),
        None,
    ))
}

async fn call(
    catalogue: &Catalogue,
    call: Call,
    name: &str,
    input: Value,
) -> Result<Value, Refusal> {
    catalogue
        .entry(name)
        .unwrap_or_else(|| panic!("the catalogue holds {name}"))
        .call(call, input)
        .await
}

async fn result(catalogue: &Catalogue, name: &str, input: Value) -> Value {
    call(catalogue, person(), name, input)
        .await
        .unwrap_or_else(|refusal| panic!("{name} is refused: {refusal:?}"))
}

fn task(id: &str) -> Value {
    json!({ "entity": "Task", "id": id })
}

fn creation(id: &str, operation_id: &str, title: &str) -> Value {
    let mut create = task(id);
    create["operation_id"] = json!(operation_id);
    create["document"] = json!({ "title": title, "notes": "", "status": "open" });
    create
}

#[test]
fn the_catalogue_describes_each_operation_under_one_name() {
    let catalogue = tasks();

    let mut names: Vec<&str> = catalogue
        .entries()
        .iter()
        .map(|entry| entry.operation().name.as_str())
        .collect();
    for kind in [Kind::Document, Kind::Recovery, Kind::Generated] {
        assert!(
            catalogue
                .entries()
                .iter()
                .any(|entry| entry.operation().kind == kind),
            "an operation of {kind:?}"
        );
    }
    for entry in catalogue.entries() {
        let operation = entry.operation();
        assert_eq!(operation.input["type"], "object", "{}", operation.name);
        assert!(!operation.description.is_empty(), "{}", operation.name);
        assert!(!operation.scope.is_empty(), "{}", operation.name);
    }
    let held = names.len();
    names.sort_unstable();
    names.dedup();
    assert_eq!(names.len(), held, "each name once");
}

#[test]
fn a_collaborative_entity_s_authoring_state_and_import_mutation_are_not_operations() {
    let catalogue = tasks();

    assert!(catalogue.entry("tasks.tasks.list").is_some());
    assert!(catalogue.entry("tasks.task.create").is_some());
    assert!(catalogue.entry("tasks.tasks.authoringState").is_none());
    assert!(catalogue.entry("tasks.task.importUpdate").is_none());
}

#[tokio::test]
async fn a_document_is_created_as_the_caller_and_then_read() {
    let catalogue = tasks();

    let created = result(
        &catalogue,
        "clerkenwell.document.create",
        creation("task-trip", "plan", "Plan the trip"),
    )
    .await;

    let read = result(&catalogue, "clerkenwell.document.get", task("task-trip")).await;
    assert_eq!(read["document"], created["document"]);
    assert_eq!(read["etag"], created["etag"]);
    let history = result(
        &catalogue,
        "clerkenwell.document.history",
        task("task-trip"),
    )
    .await;
    let [first] = history["records"].as_array().expect("records").as_slice() else {
        panic!("one change: {history}");
    };
    assert_eq!(first["actorid"], "person");
    assert_eq!(first["actorkind"], "human");
}

#[tokio::test]
async fn an_edit_from_a_stale_etag_is_refused_with_the_accepted_document() {
    let catalogue = tasks();
    let read = result(&catalogue, "clerkenwell.document.get", task("task-1")).await;
    let mut document = read["document"].clone();
    document["title"] = json!("Write the summary");
    let mut edit = task("task-1");
    edit["operation_id"] = json!("rename");
    edit["etag"] = read["etag"].clone();
    edit["document"] = document;
    let edited = result(&catalogue, "clerkenwell.document.edit", edit.clone()).await;
    let mut stale = edit;
    stale["operation_id"] = json!("rename-again");

    let refused = call(&catalogue, person(), "clerkenwell.document.edit", stale)
        .await
        .expect_err("the edit is refused");

    assert_eq!(refused.code, "collaboration_revision");
    assert_eq!(refused.category, Category::Conflict);
    assert_eq!(
        catalogue
            .entry("clerkenwell.document.edit")
            .expect("the operation")
            .operation()
            .refusals
            .get("collaboration_revision"),
        Some(&Category::Conflict),
        "the operation declares the code it refuses with"
    );
    let details = refused.details.expect("the accepted document");
    assert_eq!(details["current"], edited["document"]);
    assert_eq!(details["current_etag"], edited["etag"]);
}

#[tokio::test]
async fn input_an_operation_does_not_take_is_refused_before_the_operation_runs() {
    let catalogue = tasks();
    let get = catalogue
        .entry("clerkenwell.document.get")
        .expect("the operation");
    let unknown = json!({ "entity": "Task", "id": "task-1", "colour": "red" });

    let refused = get
        .call(person(), unknown.clone())
        .await
        .expect_err("the call is refused");
    let unreached = get.documents(&unknown).expect_err("the input is refused");

    for refusal in [refused, unreached] {
        assert_eq!(refusal.code, "invalid_params");
        assert_eq!(refusal.category, Category::InvalidInput);
        assert_eq!(refusal.dispatch, Dispatch::NotDispatched);
    }
}

#[tokio::test]
async fn input_that_fails_an_operation_s_schema_is_refused_before_the_operation_runs() {
    let catalogue = tasks();
    let get = catalogue
        .entry("clerkenwell.document.get")
        .expect("the operation");
    let unnamed = json!({ "entity": "Task", "id": "" });

    let refused = get
        .call(person(), unnamed.clone())
        .await
        .expect_err("the call is refused");
    let unreached = get.documents(&unnamed).expect_err("the input is refused");
    let unclosed = call(&catalogue, person(), "tasks.task.closeAll", Value::Null)
        .await
        .expect_err("the command is refused");

    for refusal in [refused, unreached, unclosed] {
        assert_eq!(refusal.code, "invalid_params");
        assert_eq!(refusal.category, Category::InvalidInput);
        assert_eq!(refusal.dispatch, Dispatch::NotDispatched);
    }
    let listed = result(&catalogue, "tasks.tasks.list", json!({})).await;
    let tasks = listed["snapshot"]["tasks"].as_array().expect("tasks");
    assert!(
        tasks.iter().all(|task| task["status"] == "open"),
        "the refused command closed nothing: {listed}"
    );
}

#[tokio::test]
async fn an_operation_names_the_documents_its_input_reaches() {
    let catalogue = tasks();
    let created = result(
        &catalogue,
        "clerkenwell.document.create",
        creation("task-trip", "plan", "Plan the trip"),
    )
    .await;
    let reached = |name: &str, input: &Value| {
        catalogue
            .entry(name)
            .unwrap_or_else(|| panic!("the catalogue holds {name}"))
            .documents(input)
            .expect("the input is the operation's")
    };

    let one = reached("clerkenwell.document.get", &task("task-1"));
    let every = reached("clerkenwell.document.list", &json!({ "entity": "Task" }));
    let reversed = reached(
        "clerkenwell.document.revert",
        &json!({
            "operation_id": "undo",
            "changes": [{ "change": created["change"] }],
        }),
    );
    let stores = reached("clerkenwell.recovery.stores", &json!({}));
    let generated = reached("tasks.tasks.list", &json!({}));

    let [one] = one.as_slice() else {
        panic!("one document: {one:?}");
    };
    assert_eq!(one.entity, "Task");
    assert_eq!(one.id.as_deref(), Some("task-1"));
    assert_eq!(one.store, BTreeMap::new());
    let [every] = every.as_slice() else {
        panic!("one entity: {every:?}");
    };
    assert_eq!((every.entity.as_str(), every.id.as_deref()), ("Task", None));
    let [reversed] = reversed.as_slice() else {
        panic!("the document of the change: {reversed:?}");
    };
    assert_eq!(reversed.id.as_deref(), Some("task-trip"));
    assert!(stores.is_empty(), "{stores:?}");
    assert!(generated.is_empty(), "{generated:?}");
}

#[tokio::test]
async fn a_history_read_sends_each_change_of_its_page_as_a_record() {
    let catalogue = tasks();
    result(
        &catalogue,
        "clerkenwell.document.create",
        creation("task-trip", "plan", "Plan the trip"),
    )
    .await;
    let sent = Arc::new(Mutex::new(Vec::new()));
    let records = {
        let sent = sent.clone();
        Records::new(move |record| {
            sent.lock().expect("the records").push(record);
            async { Ok(()) }
        })
    };

    let page = call(
        &catalogue,
        person().records(records),
        "clerkenwell.document.history",
        task("task-trip"),
    )
    .await
    .expect("the history");

    assert!(
        catalogue
            .entry("clerkenwell.document.history")
            .expect("the operation")
            .operation()
            .streams
    );
    assert_eq!(
        Value::Array(sent.lock().expect("the records").clone()),
        page["records"]
    );
}

#[tokio::test]
async fn a_watch_ends_when_its_call_is_cancelled() {
    let catalogue = tasks();
    let (cancel, cancelled) = tokio::sync::oneshot::channel::<()>();
    let watching = call(
        &catalogue,
        person().cancelled(async move {
            let _ = cancelled.await;
        }),
        "clerkenwell.document.watch",
        task("task-1"),
    );

    cancel.send(()).expect("the call holds the cancellation");
    let delivered = watching.await.expect("the watch ends");

    assert_eq!(delivered["resource_id"], "task-1");
}

#[tokio::test]
async fn a_mutation_a_command_and_a_projection_of_the_definition_run_by_the_server() {
    let catalogue = tasks();

    let created = result(
        &catalogue,
        "tasks.task.create",
        json!({ "title": "Plan the trip" }),
    )
    .await;
    let closed = result(&catalogue, "tasks.task.closeAll", json!({})).await;
    let listed = result(&catalogue, "tasks.tasks.list", json!({})).await;

    let tasks = listed["snapshot"]["tasks"].as_array().expect("tasks");
    assert!(
        tasks
            .iter()
            .any(|task| task["task_id"] == created["result"]["task_id"]),
        "{listed}"
    );
    assert_eq!(closed["result"]["closed"], tasks.len());
    assert!(
        tasks.iter().all(|task| task["status"] == "closed"),
        "{listed}"
    );
}

/// The name and input schema of each document operation, as
/// `document_inputs` gives them.
#[derive(Default)]
struct Inputs(Vec<(String, Map<String, Value>)>);

impl VisitInputs for Inputs {
    fn input<I>(&mut self, operation: &'static str)
    where
        I: DocumentInput + JsonSchema + DeserializeOwned + Send + 'static,
    {
        let schema = SchemaSettings::draft2020_12()
            .for_deserialize()
            .into_generator()
            .into_root_schema_for::<I>();
        self.0.push((
            operation.to_owned(),
            schema.as_object().expect("an object").clone(),
        ));
    }
}

#[test]
fn the_document_inputs_are_the_inputs_of_the_document_operations() {
    let catalogue = tasks();
    let mut inputs = Inputs::default();

    clerkenwell_operations::document_inputs(&mut inputs);

    let operations: Vec<(String, Map<String, Value>)> = catalogue
        .entries()
        .iter()
        .map(|entry| entry.operation())
        .filter(|operation| operation.kind == Kind::Document)
        .map(|operation| (operation.name.clone(), operation.input.clone()))
        .collect();
    assert_eq!(inputs.0, operations);
}

#[tokio::test]
async fn a_call_no_principal_makes_is_refused_before_the_operation_runs() {
    let catalogue = tasks();
    let inputs = [
        (
            "clerkenwell.document.get",
            json!({ "entity": "Task", "id": "task-1" }),
        ),
        ("clerkenwell.recovery.stores", json!({})),
        ("tasks.tasks.list", json!({})),
    ];

    for (name, input) in inputs {
        let refused = catalogue
            .entry(name)
            .expect("the operation")
            .call(Call::unattributed(), input)
            .await
            .expect_err("the call is refused");

        assert_eq!(refused.code, "unauthenticated", "{name}");
        assert_eq!(refused.category, Category::Refused, "{name}");
        assert_eq!(refused.dispatch, Dispatch::NotDispatched, "{name}");
    }
}

#[test]
fn clapham_is_contributed_each_operation_as_the_catalogue_describes_it() {
    let catalogue = tasks();

    let contributions = clerkenwell_clapham::contribute(server(), Arc::new(TasksOperations))
        .expect("the tasks' operations");

    let contributed: Vec<&clapham::Operation> = contributions
        .iter()
        .flat_map(|contribution| contribution.operations.iter())
        .map(|(operation, _)| operation)
        .collect();
    assert_eq!(contributed.len(), catalogue.entries().len());
    for (contributed, entry) in contributed.into_iter().zip(catalogue.entries()) {
        let described = entry.operation();
        assert_eq!(contributed.name.to_string(), described.name);
        assert_eq!(contributed.description, described.description);
        assert_eq!(contributed.input, described.input, "{}", described.name);
        assert_eq!(
            contributed
                .output
                .as_ref()
                .and_then(|output| output.as_object()),
            Some(&described.output),
            "{}",
            described.name
        );
        assert_eq!(contributed.scopes, std::slice::from_ref(&described.scope));
        assert_eq!(contributed.idempotent, described.idempotent);
        assert_eq!(contributed.streams, described.streams);
        assert_eq!(
            contributed.refusals.keys().collect::<Vec<_>>(),
            described.refusals.keys().collect::<Vec<_>>(),
            "{}",
            described.name
        );
        assert_eq!(
            contributed.policies.is_empty(),
            described.kind != Kind::Document,
            "{}",
            described.name
        );
    }
}
