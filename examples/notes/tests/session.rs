//! Inspecting a host and serving its projection protocol without a WebSocket.
use std::sync::Mutex;

use clerkenwell_events::{ActorKind, Principal};
use clerkenwell_example_notes::{model, server::NotesServer};
use clerkenwell_session::{
    resync_all, run_mutation, serve_request, Caller, ProjectionHost, ProjectionSubscriptions,
};
use serde_json::json;

#[test]
fn the_registry_describes_the_operations_that_can_change_the_list() {
    let host = NotesServer::new(
        clerkenwell_store::WallClock::new(|| std::time::UNIX_EPOCH),
        clerkenwell_session::MonotonicClock::new(|| std::time::Duration::ZERO),
    );
    let registry = host.registry();
    assert_eq!(registry.namespace(), model::NAMESPACE);
    assert!(registry
        .projection_names()
        .contains(&model::NOTES_LIST_PROJECTION));
    let list = registry
        .projections()
        .iter()
        .find(|p| p.name == model::NOTES_LIST_PROJECTION)
        .unwrap();
    assert_eq!(list.depends_on, [model::NOTE_ENTITY]);
    let authoring = host.authoring_states().unwrap();
    let note = authoring.entity(model::NOTE_ENTITY).unwrap();
    assert!(registry
        .projection_names()
        .contains(&note.authoring_projection));
    assert!(registry.mutation_names().contains(&note.import_mutation));
    assert!(registry
        .command_names()
        .contains(&model::NOTE_DELETE_COMMAND));
    for mutation in registry.mutations() {
        assert!(!registry.plans_only(mutation.name));
        assert!(registry.mutation_affects_projection(mutation.name, list.name));
    }
    for command in registry.commands() {
        assert!(registry.command_affects_projection(command.name, list.name));
    }
}

#[tokio::test]
async fn a_transport_that_missed_a_publication_resynchronises_its_subscriptions() {
    let host = NotesServer::new(
        clerkenwell_store::WallClock::new(|| std::time::UNIX_EPOCH),
        clerkenwell_session::MonotonicClock::new(|| std::time::Duration::ZERO),
    );
    let actor = Caller::new(Principal::new("ada", ActorKind::Human), None);
    let connection = Mutex::new(ProjectionSubscriptions::new(actor.clone()));
    let subscribed = serve_request(
        &host,
        &connection,
        "projection.subscribe",
        Some(json!({"projection":"notes.list"})),
    )
    .await
    .unwrap()
    .unwrap();
    let event = serde_json::to_value(&subscribed.events[0]).unwrap();
    assert_eq!(event["snapshot"]["value"]["notes"], json!([]));

    let created = run_mutation(&host, &actor, "note.create", json!({"title":"New note"}))
        .await
        .unwrap();
    let model::ProjectionTransportMutationResult::NoteCreate(note) = created.result else {
        panic!("expected the create result");
    };
    connection.lock().unwrap().record_dropped_updates(1);
    let events = resync_all(&host, &connection, "broadcastLag").await;
    let snapshot = serde_json::to_value(&events[0]).unwrap();
    assert_eq!(
        snapshot["subscription_id"],
        subscribed.result["subscription_id"]
    );
    assert_eq!(
        snapshot["snapshot"]["value"]["notes"],
        json!([
            {"note_id":note.note_id,"title":"New note","status":"draft"}
        ])
    );
    let diagnostics = connection.lock().unwrap().diagnostics();
    assert_eq!(diagnostics.dropped_update_count, 1);
    assert_eq!(
        diagnostics.last_resync_reason.as_deref(),
        Some("broadcastLag")
    );
}
