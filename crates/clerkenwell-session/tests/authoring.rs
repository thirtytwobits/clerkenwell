//! Authoring states and ordinary projections backed by collaborative stores.

use std::collections::BTreeMap;
use std::future::Future;
use std::num::NonZeroU32;
use std::pin::pin;
use std::sync::{mpsc, Arc, Mutex};
use std::task::{Context, Poll, Waker};
use std::time::Duration;

use clerkenwell_doc::CollaborationReplica;
use clerkenwell_events::{ActorKind, ChangeEvent, Principal};
use clerkenwell_schema::{
    AuthoringState, AuthoringStatePatch, AuthoringStatePatchKind, CollaborationExchangeMode,
    GeneratedCollaborationConflict, GeneratedCollaborationEntitySpec,
    GeneratedCollaborationFieldSpec, GeneratedCollaborationStorageKind,
    GeneratedCollaborationValueCodec, GeneratedMaterializationPlan, GeneratedMutationSpec,
    GeneratedProjectionSpec,
};
use clerkenwell_session::documents::{
    self, CreateRequest, DeleteRequest, DocumentChanged, DocumentTarget,
};
use clerkenwell_session::reversals::{self, Reversal, Reversals, RevertRequest, RevertTarget};
use clerkenwell_session::transport::{
    ProjectionErrorCode, ProjectionErrorEnvelope, ProjectionMutationRequest,
    ProjectionResyncRequest, ProjectionSubscribeAccepted, ProjectionSubscribeRequest,
    ProjectionTransportEvent,
};
use clerkenwell_session::{
    deliver_announcement, deliver_change, resync_all, serve, Announced, AnnouncementFeed,
    AuthoringHeld, AuthoringStates, Caller, Held, ModificationCounter, Modified, MonotonicClock,
    NumberedSnapshot, ProjectionFailure, ProjectionHost, ProjectionRefusal, ProjectionRegistry,
    ProjectionRequest, ProjectionSubscription, ProjectionSubscriptions,
};
use clerkenwell_store::testing::MemoryStorage;
use clerkenwell_store::{
    CollaborationCandidate, CollaborationDocumentId, CollaborationImportRequest,
    CollaborationService, CollaborationStores, CommitPolicy, ImportFence, PeerKey, StoreError,
    StoreResult,
};
use serde_json::{json, Value};

const fn field(
    path: &'static str,
    storage_kind: GeneratedCollaborationStorageKind,
    container: Option<&'static str>,
    key: Option<&'static str>,
    conflict: GeneratedCollaborationConflict,
) -> GeneratedCollaborationFieldSpec {
    GeneratedCollaborationFieldSpec {
        path,
        storage_kind,
        container,
        container_template: None,
        key,
        identity_path: None,
        identity_variable: None,
        order_container: None,
        item_container_template: None,
        metadata_container: None,
        metadata_container_template: None,
        metadata_key: None,
        codec: GeneratedCollaborationValueCodec::String,
        value_schema: None,
        rich_text: None,
        required: true,
        required_in_parent: true,
        conflict,
        writers: &[],
    }
}

/// The fields of a document named by `id` whose body concurrent edits merge.
macro_rules! fields {
    ($id:literal, $container:literal) => {
        &[
            field(
                $id,
                GeneratedCollaborationStorageKind::Scalar,
                Some($container),
                Some($id),
                GeneratedCollaborationConflict::Immutable,
            ),
            field(
                "body",
                GeneratedCollaborationStorageKind::Text,
                Some("body"),
                None,
                GeneratedCollaborationConflict::Merge,
            ),
            field(
                "etag",
                GeneratedCollaborationStorageKind::DerivedRevision,
                None,
                None,
                GeneratedCollaborationConflict::Immutable,
            ),
        ]
    };
}

/// Notes, each named by its id.
const NOTE_PLAN: GeneratedCollaborationEntitySpec = GeneratedCollaborationEntitySpec {
    name: "Note",
    id_field: "note_id",
    schema_version: 1,
    authoring_projection: "notes.authoringState",
    authoring_document: None,
    authoring_store_params: &[],
    import_mutation: "note.importUpdate",
    root_container: "note",
    fields: fields!("note_id", "note"),
};
/// The one catalogue.
const CATALOGUE_PLAN: GeneratedCollaborationEntitySpec = GeneratedCollaborationEntitySpec {
    name: "Catalogue",
    id_field: "catalogue_id",
    schema_version: 1,
    authoring_projection: "catalogue.authoringState",
    authoring_document: Some("catalogue"),
    authoring_store_params: &[],
    import_mutation: "catalogue.importUpdate",
    root_container: "catalogue",
    fields: fields!("catalogue_id", "catalogue"),
};
/// Drafts, kept in the store of the session they belong to.
const DRAFT_PLAN: GeneratedCollaborationEntitySpec = GeneratedCollaborationEntitySpec {
    name: "Draft",
    id_field: "draft_id",
    schema_version: 1,
    authoring_projection: "drafts.authoringState",
    authoring_document: None,
    authoring_store_params: &["session_id"],
    import_mutation: "draft.importUpdate",
    root_container: "draft",
    fields: fields!("draft_id", "draft"),
};
/// The schema of every parameter, result and snapshot here.
const OBJECT_SCHEMA: &str = r#"{"type":"object"}"#;

/// The description of every projection, mutation and command here.
const DESCRIPTION: &str = "An operation the tests make.";

static PLANS: &[GeneratedCollaborationEntitySpec] = &[NOTE_PLAN, CATALOGUE_PLAN, DRAFT_PLAN];
static NOTE: &GeneratedCollaborationEntitySpec = &PLANS[0];
static CATALOGUE: &GeneratedCollaborationEntitySpec = &PLANS[1];
static DRAFT: &GeneratedCollaborationEntitySpec = &PLANS[2];

static PROJECTIONS: &[GeneratedProjectionSpec] = &[
    GeneratedProjectionSpec {
        name: "notes.body",
        description: DESCRIPTION,
        depends_on: &["Note"],
        materialization: GeneratedMaterializationPlan::Reset,
        params_schema: OBJECT_SCHEMA,
        snapshot_schema: OBJECT_SCHEMA,
    },
    GeneratedProjectionSpec {
        name: "notes.authoringState",
        description: DESCRIPTION,
        depends_on: &["Note"],
        materialization: GeneratedMaterializationPlan::Reset,
        params_schema: OBJECT_SCHEMA,
        snapshot_schema: OBJECT_SCHEMA,
    },
    GeneratedProjectionSpec {
        name: "catalogue.authoringState",
        description: DESCRIPTION,
        depends_on: &["Catalogue"],
        materialization: GeneratedMaterializationPlan::Reset,
        params_schema: OBJECT_SCHEMA,
        snapshot_schema: OBJECT_SCHEMA,
    },
    GeneratedProjectionSpec {
        name: "drafts.authoringState",
        description: DESCRIPTION,
        depends_on: &["Draft"],
        materialization: GeneratedMaterializationPlan::Reset,
        params_schema: OBJECT_SCHEMA,
        snapshot_schema: OBJECT_SCHEMA,
    },
];
static MUTATIONS: &[GeneratedMutationSpec] = &[GeneratedMutationSpec {
    name: "note.touch",
    description: DESCRIPTION,
    touches: &["Note"],
    params_schema: OBJECT_SCHEMA,
    result_schema: OBJECT_SCHEMA,
}];
static REGISTRY: ProjectionRegistry =
    ProjectionRegistry::new("notebook", PROJECTIONS, MUTATIONS, &[], &[]);

const POLICY: CommitPolicy = CommitPolicy {
    retained_operations: 8,
    attempts: match NonZeroU32::new(8) {
        Some(attempts) => attempts,
        None => panic!("attempts are non-zero"),
    },
    backoff: Duration::from_millis(2),
    proposals: clerkenwell_store::ProposalPolicy::WhenHumanPresent,
};

const WORKSPACE: &str = "workspace";

fn accept(_: &CollaborationCandidate<'_>) -> StoreResult<()> {
    Ok(())
}

#[derive(Debug)]
struct Failure(ProjectionRefusal);

impl ProjectionFailure for Failure {
    fn refused(refusal: ProjectionRefusal) -> Self {
        Self(refusal)
    }

    fn describe(&self) -> ProjectionRefusal {
        self.0.clone()
    }

    fn described(self, _envelope: ProjectionErrorEnvelope) -> Self {
        self
    }
}

type Subscriptions = Mutex<ProjectionSubscriptions<Value, Held<()>>>;

/// The principal the tests' clients connect as.
fn client() -> Principal {
    Principal::new("client", ActorKind::Human)
}

fn subscriptions_of_a_client() -> Subscriptions {
    Mutex::new(ProjectionSubscriptions::new(Caller::new(client(), None)))
}

/// Notes and the catalogue in a workspace store, and drafts in a store per session.
struct Library {
    authoring: AuthoringStates,
    changes: Arc<Mutex<Vec<ChangeEvent>>>,
    modifications: Arc<ModificationCounter>,
    clock: MonotonicClock,
    announcements: Arc<AnnouncementFeed<String>>,
    /// A test can hold a note snapshot between reading its number and its document.
    snapshot_started: Option<mpsc::Sender<mpsc::Sender<()>>>,
}

impl Library {
    fn new(sessions: &[&str]) -> Self {
        let stores = CollaborationStores::new(
            PLANS,
            POLICY,
            PeerKey::new([7; 32]).expect("a key of 32 bytes"),
            clerkenwell_store::WallClock::new(|| std::time::UNIX_EPOCH),
        );
        let changes = Arc::new(Mutex::new(Vec::new()));
        let heard = changes.clone();
        stores
            .changes()
            .listen(move |change| heard.lock().unwrap().extend_from_slice(change));
        for name in std::iter::once(WORKSPACE.to_owned())
            .chain(sessions.iter().map(|session| format!("session/{session}")))
        {
            stores
                .register(&name, MemoryStorage::default())
                .expect("register");
        }
        let modifications: Arc<ModificationCounter> = Arc::default();
        let announcements: Arc<AnnouncementFeed<String>> = Arc::default();
        // Each change to a note is announced, numbered, as a host's server announces it.
        let (numbering, announcing) = (Arc::clone(&modifications), Arc::clone(&announcements));
        stores.changes().listen(move |change| {
            for event in change.iter().filter(|event| event.data.entity == "Note") {
                let resource_id = event.data.resource_id.clone();
                announcing.announce(&["Note"], numbering.take(), resource_id);
            }
        });
        Self {
            modifications,
            clock: MonotonicClock::new(|| std::time::Duration::ZERO),
            announcements,
            snapshot_started: None,
            authoring: AuthoringStates::new(stores, PLANS, |entity, params| match entity {
                "Draft" => Some(format!("session/{}", params["session_id"].as_str()?)),
                _ => Some(WORKSPACE.to_owned()),
            }),
            changes,
        }
    }

    fn store(&self, name: &str) -> CollaborationService {
        self.authoring.stores().store(name).expect("the store")
    }

    fn note_body(&self, id: &str) -> Value {
        self.store(WORKSPACE)
            .read_document(NOTE, &CollaborationDocumentId::new(NOTE.name, id))
            .expect("read")
            .expect("a stored note")
            .document["body"]
            .clone()
    }

    fn listen(&self) -> mpsc::Receiver<Arc<Announced<String>>> {
        let (sender, receiver) = mpsc::channel();
        self.announcements
            .listen(move |announcement| sender.send(Arc::clone(announcement)).expect("listener"));
        receiver
    }

    /// Writes the first state of `plan`'s document `id` in `store`.
    fn create(&self, store: &str, plan: &'static GeneratedCollaborationEntitySpec, id: &str) {
        self.store(store)
            .bootstrap(
                plan,
                &CollaborationDocumentId::new(plan.name, id),
                &json!({ plan.id_field: id, "body": "First.", "etag": "" }),
                accept,
            )
            .expect("bootstrap");
    }

    /// Commits a new body for `plan`'s document `id` in `store`, and returns
    /// the change the commit announced.
    fn commit(
        &self,
        store: &str,
        plan: &'static GeneratedCollaborationEntitySpec,
        id: &str,
        body: &str,
    ) -> ChangeEvent {
        self.commit_as(store, plan, id, body, &client())
            .expect("import");
        self.last_change()
    }

    /// Commits a new body for `plan`'s document `id` in `store` as `actor`.
    fn commit_as(
        &self,
        store: &str,
        plan: &'static GeneratedCollaborationEntitySpec,
        id: &str,
        body: &str,
        actor: &Principal,
    ) -> StoreResult<()> {
        let service = self.store(store);
        let document = CollaborationDocumentId::new(plan.name, id);
        let state = service
            .authoring_state(plan, &document, None)
            .expect("the accepted state");
        let mut replica = CollaborationReplica::from_versioned_update_base64(
            plan,
            plan.schema_version,
            &state.update_base64,
        )
        .expect("a replica");
        let block = service.allocate_peers(actor, &document);
        replica.set_peer(block.base).expect("an allocated peer");
        let mut edited = replica.materialized_document("writer").expect("a document");
        edited["body"] = json!(body);
        replica.replace_document(&edited).expect("an edit");
        service
            .import(
                plan,
                CollaborationImportRequest {
                    document,
                    schema_version: plan.schema_version,
                    operation_id: format!("{id}-{body}"),
                    exchange_mode: CollaborationExchangeMode::Incremental,
                    base_frontier_base64: state.accepted_frontier_base64.clone(),
                    update_base64: replica
                        .export_incremental_update_base64(&state.accepted_frontier_base64)
                        .expect("an update"),
                    fence: ImportFence::Frontier,
                    actor: actor.clone(),
                    peer_nonces: vec![block.nonce],
                    intent: None,
                },
                accept,
            )
            .map(|_| ())
    }

    fn last_change(&self) -> ChangeEvent {
        self.changes
            .lock()
            .unwrap()
            .last()
            .cloned()
            .expect("an announced change")
    }
}

impl ProjectionHost for Library {
    type Snapshot = Value;
    type Patch = Value;
    type Delivery = ();
    type MutationResult = Value;
    type CommandResult = Value;
    type Announcement = String;
    type Failure = Failure;

    fn registry(&self) -> &ProjectionRegistry {
        &REGISTRY
    }

    fn authoring_states(&self) -> Option<&AuthoringStates> {
        Some(&self.authoring)
    }

    fn modifications(&self) -> &ModificationCounter {
        &self.modifications
    }

    fn clock(&self) -> &MonotonicClock {
        &self.clock
    }

    fn announcements(&self) -> Option<&AnnouncementFeed<String>> {
        Some(&self.announcements)
    }

    async fn snapshot(
        &self,
        _caller: &Caller,
        projection: &str,
        params: &Value,
        _held: Option<&()>,
    ) -> Result<NumberedSnapshot<Value>, Failure> {
        assert_eq!(projection, "notes.body");
        let through = self.modifications.last();
        if let Some(started) = &self.snapshot_started {
            let (resume, wait) = mpsc::channel();
            started.send(resume).expect("notify test");
            wait.recv_timeout(Duration::from_secs(5))
                .expect("resume snapshot");
        }
        Ok(NumberedSnapshot {
            through,
            snapshot: self.note_body(params["note_id"].as_str().expect("note id")),
        })
    }

    fn delivered(&self, _snapshot: &Value) -> Option<()> {
        None
    }

    fn delivered_by_patch(&self, _patch: &Value) -> Option<()> {
        None
    }

    async fn mutate(
        &self,
        _caller: &Caller,
        _mutation: &str,
        _params: Value,
    ) -> Result<Modified<Value>, Failure> {
        // Every document this host keeps is an authoring state, which takes
        // the operations its store announces.
        Ok(Modified {
            result: json!({}),
            modification: None,
        })
    }

    async fn mutation_patch(
        &self,
        _mutation: &str,
        _result: &Value,
        subscription: &ProjectionSubscription<Held<()>>,
    ) -> Option<Value> {
        panic!(
            "the session asked the host to patch {}",
            subscription.projection
        )
    }

    async fn command(
        &self,
        _caller: &Caller,
        command: &str,
        _params: Value,
    ) -> Result<Modified<Value>, Failure> {
        panic!("the session asked the host to run {command}")
    }

    async fn command_patch(
        &self,
        command: &str,
        _result: &Value,
        subscription: &ProjectionSubscription<Held<()>>,
    ) -> Option<Value> {
        panic!(
            "the session asked the host to patch {} after {command}",
            subscription.projection
        )
    }

    async fn announcement_patch(
        &self,
        note_id: &String,
        subscription: &ProjectionSubscription<Held<()>>,
    ) -> Option<Value> {
        assert_eq!(subscription.projection, "notes.body");
        (subscription.params["note_id"] == note_id.as_str()).then(|| self.note_body(note_id))
    }
}

fn block_on<F: Future>(future: F) -> F::Output {
    let mut future = pin!(future);
    let mut context = Context::from_waker(Waker::noop());
    loop {
        if let Poll::Ready(output) = future.as_mut().poll(&mut context) {
            return output;
        }
    }
}

fn subscribe(
    library: &Library,
    connection: &Subscriptions,
    projection: &str,
    params: Value,
    held: Option<Value>,
) -> Result<
    (
        ProjectionSubscribeAccepted,
        Vec<ProjectionTransportEvent<Value, Value>>,
    ),
    Failure,
> {
    let reply = block_on(serve(
        library,
        connection,
        ProjectionRequest::Subscribe(ProjectionSubscribeRequest {
            projection: projection.to_owned(),
            params: Some(params),
            held,
        }),
    ))?;
    Ok((
        serde_json::from_value(reply.result).expect("an accepted subscription"),
        reply.events,
    ))
}

/// The authoring state a snapshot delivers, and the token it leaves held.
fn snapshot_state(event: &ProjectionTransportEvent<Value, Value>) -> (AuthoringState, Value) {
    let ProjectionTransportEvent::Snapshot { snapshot, held, .. } = event else {
        panic!("a snapshot: {event:?}");
    };
    (
        serde_json::from_value(snapshot["value"].clone()).expect("an authoring state"),
        held.clone().expect("a snapshot names what it leaves held"),
    )
}

/// The patch an authoring-state delivery sends.
fn authoring_patch(event: &ProjectionTransportEvent<Value, Value>) -> AuthoringStatePatch {
    let ProjectionTransportEvent::Patch { patch, .. } = event else {
        panic!("a patch: {event:?}");
    };
    serde_json::from_value(patch["value"].clone()).expect("an authoring-state patch")
}

/// A replica built from `state`, as a client that held nothing builds it.
fn replica(
    plan: &'static GeneratedCollaborationEntitySpec,
    state: &AuthoringState,
) -> CollaborationReplica {
    CollaborationReplica::from_versioned_update_base64(
        plan,
        state.schema_version,
        &state.update_base64,
    )
    .expect("a replica")
}

#[test]
fn an_authoring_state_allocates_its_subscriber_a_block_of_peers_to_write_under() {
    let library = Library::new(&[]);
    library.create(WORKSPACE, NOTE, "note-1");
    let connection = subscriptions_of_a_client();
    let (_, events) = subscribe(
        &library,
        &connection,
        "notes.authoringState",
        note("note-1"),
        None,
    )
    .expect("subscribe");
    let (state, _) = snapshot_state(&events[0]);
    let block = &state.peer_block;
    let base: u64 = block.base.parse().expect("a decimal peer");
    assert_eq!(base % (1 << block.index_bits), 0, "the block's first peer");

    let mut writer = replica(NOTE, &state);
    writer
        .set_peer(base | 3)
        .expect("a peer of the allocated block");
    let mut edited = writer.materialized_document("writer").expect("a document");
    edited["body"] = json!("Written under the allocated block.");
    writer.replace_document(&edited).expect("an edit");
    let document = CollaborationDocumentId::new("Note", "note-1");
    let import = |actor: Principal| {
        library.store(WORKSPACE).import(
            NOTE,
            CollaborationImportRequest {
                document: document.clone(),
                schema_version: NOTE.schema_version,
                operation_id: "allocated".to_owned(),
                exchange_mode: CollaborationExchangeMode::Incremental,
                base_frontier_base64: state.accepted_frontier_base64.clone(),
                update_base64: writer
                    .export_incremental_update_base64(&state.accepted_frontier_base64)
                    .expect("an update"),
                fence: ImportFence::Frontier,
                actor,
                peer_nonces: vec![block.nonce.clone()],
                intent: None,
            },
            accept,
        )
    };

    import(Principal::new("someone else", ActorKind::Human))
        .expect_err("the block is the subscriber's");
    import(client()).expect("the subscriber writes under its block");
    assert_eq!(library.last_change().actorid, client().id);
}

fn body(replica: &CollaborationReplica) -> Value {
    replica.materialized_document("reader").expect("a document")["body"].clone()
}

fn note(id: &str) -> Value {
    json!({ "note_id": id })
}

#[test]
fn a_subscription_takes_the_accepted_state_of_the_document_it_names() {
    let library = Library::new(&[]);
    library.create(WORKSPACE, NOTE, "note-1");
    let connection = subscriptions_of_a_client();

    let (_, events) = subscribe(
        &library,
        &connection,
        "notes.authoringState",
        note("note-1"),
        None,
    )
    .expect("subscribe");

    let (state, held) = snapshot_state(&events[0]);
    let accepted = library
        .store(WORKSPACE)
        .authoring_state(NOTE, &CollaborationDocumentId::new("Note", "note-1"), None)
        .expect("the accepted state");
    assert_eq!(
        state.accepted_frontier_base64,
        accepted.accepted_frontier_base64
    );
    assert_eq!(state.etag, accepted.etag);
    assert_eq!(state.schema_version, NOTE.schema_version);
    assert_eq!(
        serde_json::from_value::<AuthoringHeld>(held).expect("an authoring token"),
        AuthoringHeld::from(&state)
    );
}

#[test]
fn a_client_that_holds_the_accepted_state_is_sent_nothing_when_it_subscribes_again() {
    let library = Library::new(&[]);
    library.create(WORKSPACE, NOTE, "note-1");
    let (_, first) = subscribe(
        &library,
        &subscriptions_of_a_client(),
        "notes.authoringState",
        note("note-1"),
        None,
    )
    .expect("subscribe");
    let (_, held) = snapshot_state(&first[0]);

    let (accepted, events) = subscribe(
        &library,
        &subscriptions_of_a_client(),
        "notes.authoringState",
        note("note-1"),
        Some(held),
    )
    .expect("subscribe again");

    assert!(accepted.up_to_date);
    assert!(events.is_empty(), "{events:?}");
}

#[test]
fn a_client_holding_a_state_of_a_reseeded_document_is_told_to_replace_it() {
    let library = Library::new(&[]);
    library.create(WORKSPACE, NOTE, "note-1");
    let (_, first) = subscribe(
        &library,
        &subscriptions_of_a_client(),
        "notes.authoringState",
        note("note-1"),
        None,
    )
    .expect("subscribe");
    let (state, held) = snapshot_state(&first[0]);
    assert!(
        !state.replaces_held,
        "a client that held nothing replaces nothing"
    );
    library
        .store(WORKSPACE)
        .delete(&client(), &CollaborationDocumentId::new("Note", "note-1"))
        .expect("delete");
    library.create(WORKSPACE, NOTE, "note-1");

    let (accepted, events) = subscribe(
        &library,
        &subscriptions_of_a_client(),
        "notes.authoringState",
        note("note-1"),
        Some(held),
    )
    .expect("subscribe again");

    assert!(!accepted.up_to_date);
    let (state, _) = snapshot_state(&events[0]);
    assert!(
        state.replaces_held,
        "the client's state is of another history"
    );
}

#[test]
fn a_commit_sends_each_subscription_following_the_document_the_operations_its_client_lacks() {
    let library = Library::new(&[]);
    library.create(WORKSPACE, NOTE, "note-1");
    library.create(WORKSPACE, NOTE, "note-2");
    let connection = subscriptions_of_a_client();
    let (first, events) = subscribe(
        &library,
        &connection,
        "notes.authoringState",
        note("note-1"),
        None,
    )
    .expect("subscribe");
    let (snapshot, _) = snapshot_state(&events[0]);
    subscribe(
        &library,
        &connection,
        "notes.authoringState",
        note("note-2"),
        None,
    )
    .expect("subscribe");

    let change = library.commit(WORKSPACE, NOTE, "note-1", "Second.");
    let events = block_on(deliver_change(&library, &connection, &change));

    assert_eq!(events.len(), 1, "{events:?}");
    let ProjectionTransportEvent::Patch {
        subscription_id,
        from_revision,
        ..
    } = &events[0]
    else {
        panic!("a patch: {events:?}");
    };
    assert_eq!(*subscription_id, first.subscription_id);
    assert_eq!(*from_revision, first.revision);
    let patch = authoring_patch(&events[0]);
    assert_eq!(patch.kind, AuthoringStatePatchKind::Replace);
    let state = patch.state.expect("a replacement's state");
    let mut held = replica(NOTE, &snapshot);
    held.adopt_versioned_update_base64(state.schema_version, &state.update_base64)
        .expect("the operations the client lacks");
    assert_eq!(body(&held), "Second.");
    assert_eq!(
        Some(state.accepted_frontier_base64),
        change.data.frontier_after
    );
}

#[test]
fn a_change_a_subscription_already_holds_is_not_sent_again() {
    let library = Library::new(&[]);
    library.create(WORKSPACE, NOTE, "note-1");
    let connection = subscriptions_of_a_client();
    subscribe(
        &library,
        &connection,
        "notes.authoringState",
        note("note-1"),
        None,
    )
    .expect("subscribe");
    let change = library.commit(WORKSPACE, NOTE, "note-1", "Second.");
    assert_eq!(
        block_on(deliver_change(&library, &connection, &change)).len(),
        1
    );

    let again = block_on(deliver_change(&library, &connection, &change));

    assert!(again.is_empty(), "{again:?}");
}

#[test]
fn a_deleted_document_is_removed_from_every_subscription_following_it() {
    let library = Library::new(&[]);
    library.create(WORKSPACE, NOTE, "note-1");
    let connection = subscriptions_of_a_client();
    let (accepted, _) = subscribe(
        &library,
        &connection,
        "notes.authoringState",
        note("note-1"),
        None,
    )
    .expect("subscribe");

    library
        .store(WORKSPACE)
        .delete(&client(), &CollaborationDocumentId::new("Note", "note-1"))
        .expect("delete");
    let events = block_on(deliver_change(
        &library,
        &connection,
        &library.last_change(),
    ));

    assert_eq!(events.len(), 1, "{events:?}");
    assert_eq!(authoring_patch(&events[0]), AuthoringStatePatch::remove());
    assert!(connection
        .lock()
        .unwrap()
        .get(accepted.subscription_id)
        .expect("the subscription")
        .delivered
        .is_none());
    let again = block_on(deliver_change(
        &library,
        &connection,
        &library.last_change(),
    ));
    assert!(again.is_empty(), "{again:?}");
    library.create(WORKSPACE, NOTE, "note-1");
    let recreated = block_on(deliver_change(
        &library,
        &connection,
        &library.last_change(),
    ));
    let state = authoring_patch(&recreated[0]).state.unwrap();
    let mut writer = replica(NOTE, &state);
    let mut edit = writer.materialized_document("edit").unwrap();
    edit["body"] = json!("Offline First.");
    writer.replace_document(&edit).unwrap();
    for body in ["First. Second.", "First. Second. Third."] {
        library.commit(WORKSPACE, NOTE, "note-1", body);
    }
    let reply = block_on(serve(
        &library,
        &connection,
        ProjectionRequest::Resync(ProjectionResyncRequest {
            subscription_id: accepted.subscription_id,
            authoring_frontier: None,
        }),
    ))
    .unwrap();
    let (fresh, _) = snapshot_state(&reply.events[0]);
    assert!(!fresh.replaces_held);
    writer
        .adopt_versioned_update_base64(fresh.schema_version, &fresh.update_base64)
        .unwrap();
    assert_eq!(body(&writer), "Offline First. Second. Third.");
}

#[test]
fn a_change_reaches_only_subscriptions_to_the_store_that_announced_it() {
    let library = Library::new(&["one", "two"]);
    library.create("session/one", DRAFT, "draft-1");
    library.create("session/two", DRAFT, "draft-1");
    let connection = subscriptions_of_a_client();
    let (one, _) = subscribe(
        &library,
        &connection,
        "drafts.authoringState",
        json!({ "draft_id": "draft-1", "session_id": "one" }),
        None,
    )
    .expect("subscribe");
    subscribe(
        &library,
        &connection,
        "drafts.authoringState",
        json!({ "draft_id": "draft-1", "session_id": "two" }),
        None,
    )
    .expect("subscribe");

    let change = library.commit("session/one", DRAFT, "draft-1", "Second.");
    let events = block_on(deliver_change(&library, &connection, &change));

    assert_eq!(events.len(), 1, "{events:?}");
    let ProjectionTransportEvent::Patch {
        subscription_id, ..
    } = &events[0]
    else {
        panic!("a patch: {events:?}");
    };
    assert_eq!(*subscription_id, one.subscription_id);
}

#[test]
fn an_entity_with_one_document_is_followed_without_naming_it() {
    let library = Library::new(&[]);
    library.create(WORKSPACE, CATALOGUE, "catalogue");
    let connection = subscriptions_of_a_client();
    subscribe(
        &library,
        &connection,
        "catalogue.authoringState",
        json!({}),
        None,
    )
    .expect("subscribe");

    let change = library.commit(WORKSPACE, CATALOGUE, "catalogue", "Second.");
    let events = block_on(deliver_change(&library, &connection, &change));

    assert_eq!(events.len(), 1, "{events:?}");
    assert_eq!(
        authoring_patch(&events[0]).kind,
        AuthoringStatePatchKind::Replace
    );
}

#[test]
fn a_subscription_missing_a_parameter_that_chooses_the_store_is_refused() {
    let library = Library::new(&["one"]);
    library.create("session/one", DRAFT, "draft-1");

    let refused = subscribe(
        &library,
        &subscriptions_of_a_client(),
        "drafts.authoringState",
        json!({ "draft_id": "draft-1" }),
        None,
    )
    .expect_err("a refusal");

    assert_eq!(refused.0.code, ProjectionErrorCode::InvalidParams);
}

#[test]
fn a_document_no_store_keeps_is_not_found() {
    let library = Library::new(&[]);

    let refused = subscribe(
        &library,
        &subscriptions_of_a_client(),
        "drafts.authoringState",
        json!({ "draft_id": "draft-1", "session_id": "gone" }),
        None,
    )
    .expect_err("a refusal");

    assert_eq!(refused.0.code, ProjectionErrorCode::NotFound);
}

#[test]
fn a_subscription_to_a_document_its_store_does_not_hold_takes_the_document_once_stored() {
    let library = Library::new(&[]);
    let connection = subscriptions_of_a_client();

    let (accepted, events) = subscribe(
        &library,
        &connection,
        "notes.authoringState",
        note("note-1"),
        None,
    )
    .expect("subscribe");

    assert!(accepted.absent);
    assert!(events.is_empty(), "{events:?}");

    library.create(WORKSPACE, NOTE, "note-1");
    let stored = block_on(deliver_change(
        &library,
        &connection,
        &library.last_change(),
    ));

    assert_eq!(stored.len(), 1, "{stored:?}");
    let ProjectionTransportEvent::Patch { from_revision, .. } = &stored[0] else {
        panic!("a patch: {stored:?}");
    };
    assert_eq!(*from_revision, accepted.revision);
    let state = authoring_patch(&stored[0])
        .state
        .expect("the document's state");
    assert_eq!(body(&replica(NOTE, &state)), "First.");
}

#[test]
fn a_client_holding_a_state_of_a_document_its_store_holds_no_longer_is_told_it_is_absent() {
    let library = Library::new(&[]);
    library.create(WORKSPACE, NOTE, "note-1");
    let (_, first) = subscribe(
        &library,
        &subscriptions_of_a_client(),
        "notes.authoringState",
        note("note-1"),
        None,
    )
    .expect("subscribe");
    let (_, held) = snapshot_state(&first[0]);
    library
        .store(WORKSPACE)
        .delete(&client(), &CollaborationDocumentId::new("Note", "note-1"))
        .expect("delete");

    let (accepted, events) = subscribe(
        &library,
        &subscriptions_of_a_client(),
        "notes.authoringState",
        note("note-1"),
        Some(held),
    )
    .expect("subscribe again");

    assert!(accepted.absent);
    assert!(!accepted.up_to_date);
    assert!(events.is_empty(), "{events:?}");
}

#[test]
fn a_human_following_a_document_its_store_does_not_hold_is_present_on_it_once_stored() {
    let library = Library::new(&[]);
    let connection = subscriptions_of_a_client();
    subscribe(
        &library,
        &connection,
        "notes.authoringState",
        note("note-1"),
        None,
    )
    .expect("subscribe");
    library.create(WORKSPACE, NOTE, "note-1");

    let agent = Principal::new("agent", ActorKind::Agent);
    let refused = library
        .commit_as(WORKSPACE, NOTE, "note-1", "An agent's.", &agent)
        .expect_err("a refusal");

    assert_eq!(
        refused.data.expect("the refusal's data")["code"],
        "proposal_required"
    );
}

#[test]
fn a_connection_that_missed_a_deletion_is_sent_the_removal_when_it_resynchronises() {
    let library = Library::new(&[]);
    library.create(WORKSPACE, NOTE, "note-1");
    let connection = subscriptions_of_a_client();
    subscribe(
        &library,
        &connection,
        "notes.authoringState",
        note("note-1"),
        None,
    )
    .expect("subscribe");
    library
        .store(WORKSPACE)
        .delete(&client(), &CollaborationDocumentId::new("Note", "note-1"))
        .expect("delete");

    let events = block_on(resync_all(&library, &connection, "broadcastLag"));

    assert_eq!(events.len(), 1, "{events:?}");
    assert_eq!(authoring_patch(&events[0]), AuthoringStatePatch::remove());
    let again = block_on(resync_all(&library, &connection, "broadcastLag"));
    assert!(again.is_empty(), "{again:?}");
}

#[test]
fn a_resynchronisation_of_a_document_its_store_does_not_hold_is_not_found() {
    let library = Library::new(&[]);
    let connection = subscriptions_of_a_client();
    let (accepted, _) = subscribe(
        &library,
        &connection,
        "notes.authoringState",
        note("note-1"),
        None,
    )
    .expect("subscribe");

    let refused = block_on(serve(
        &library,
        &connection,
        ProjectionRequest::Resync(ProjectionResyncRequest {
            subscription_id: accepted.subscription_id,
            authoring_frontier: None,
        }),
    ))
    .expect_err("a refusal");

    assert_eq!(refused.0.code, ProjectionErrorCode::NotFound);
}

#[test]
fn a_mutation_sends_authoring_state_subscriptions_nothing() {
    let library = Library::new(&[]);
    library.create(WORKSPACE, NOTE, "note-1");
    let connection = subscriptions_of_a_client();
    subscribe(
        &library,
        &connection,
        "notes.authoringState",
        note("note-1"),
        None,
    )
    .expect("subscribe");

    let reply = block_on(serve(
        &library,
        &connection,
        ProjectionRequest::Mutate(ProjectionMutationRequest {
            mutation: "note.touch".to_owned(),
            operation_id: None,
            base_revision: None,
            params: json!({}),
        }),
    ))
    .expect("mutate");

    assert!(reply.events.is_empty(), "{:?}", reply.events);
}

#[test]
fn a_resynchronised_subscription_takes_the_whole_accepted_state() {
    let library = Library::new(&[]);
    library.create(WORKSPACE, NOTE, "note-1");
    let connection = subscriptions_of_a_client();
    let (accepted, events) = subscribe(
        &library,
        &connection,
        "notes.authoringState",
        note("note-1"),
        None,
    )
    .expect("subscribe");
    let (start, _) = snapshot_state(&events[0]);
    let mut writer = replica(NOTE, &start);
    let mut edited = writer.materialized_document("local").unwrap();
    edited["body"] = json!("Offline First.");
    writer.replace_document(&edited).unwrap();
    for body in ["First. Second.", "First. Second. Third."] {
        library.commit(WORKSPACE, NOTE, "note-1", body);
    }

    let reply = block_on(serve(
        &library,
        &connection,
        ProjectionRequest::Resync(ProjectionResyncRequest {
            authoring_frontier: None,
            subscription_id: accepted.subscription_id,
        }),
    ))
    .expect("resync");

    let (state, _) = snapshot_state(&reply.events[0]);
    assert_eq!(body(&replica(NOTE, &state)), "First. Second. Third.");
    writer
        .adopt_versioned_update_base64(state.schema_version, &state.update_base64)
        .unwrap();
    assert_eq!(body(&writer), "Offline First. Second. Third.");
}

#[test]
fn a_new_subscription_can_resync_from_a_restored_drafts_base() {
    let library = Library::new(&[]);
    library.create(WORKSPACE, NOTE, "note-1");
    let subscribe_note = |connection| {
        subscribe(
            &library,
            connection,
            "notes.authoringState",
            note("note-1"),
            None,
        )
        .unwrap()
    };
    let original_connection = subscriptions_of_a_client();
    let (_, old_events) = subscribe_note(&original_connection);
    let (old, _) = snapshot_state(&old_events[0]);
    let mut draft = replica(NOTE, &old);
    let mut edited = draft.materialized_document("draft").unwrap();
    edited["body"] = json!("Offline First.");
    draft.replace_document(&edited).unwrap();
    let unsent = draft
        .export_incremental_update_base64(&old.accepted_frontier_base64)
        .unwrap();
    for body in ["First. Second.", "First. Second. Third."] {
        library.commit(WORKSPACE, NOTE, "note-1", body);
    }
    let connection = subscriptions_of_a_client();
    let (accepted, events) = subscribe_note(&connection);
    let (fresh, _) = snapshot_state(&events[0]);
    assert!(draft
        .adopt_versioned_update_base64(fresh.schema_version, &fresh.update_base64)
        .is_err());
    assert_eq!(
        draft
            .export_incremental_update_base64(&old.accepted_frontier_base64)
            .unwrap(),
        unsent
    );

    let reply = block_on(serve(
        &library,
        &connection,
        ProjectionRequest::Resync(ProjectionResyncRequest {
            subscription_id: accepted.subscription_id,
            authoring_frontier: Some(old.accepted_frontier_base64),
        }),
    ))
    .unwrap();
    let (recovered, _) = snapshot_state(&reply.events[0]);
    draft
        .adopt_versioned_update_base64(recovered.schema_version, &recovered.update_base64)
        .unwrap();
    assert_eq!(body(&draft), "Offline First. Second. Third.");
}

#[test]
fn the_authoring_states_name_each_entity_s_plan_and_the_store_that_keeps_its_documents() {
    let library = Library::new(&["s1"]);

    assert_eq!(library.authoring.entity("Draft"), Some(&DRAFT_PLAN));
    assert_eq!(library.authoring.entity("Unknown"), None);
    assert_eq!(
        library
            .authoring
            .route("Draft", &json!({ "session_id": "s1" }))
            .as_deref(),
        Some("session/s1")
    );
    assert_eq!(
        library.authoring.route("Note", &json!({})).as_deref(),
        Some(WORKSPACE)
    );
    assert_eq!(library.authoring.route("Draft", &json!({})), None);
}

#[test]
fn a_commit_after_the_snapshot_reads_its_number_still_patches_the_subscription() {
    let mut library = Library::new(&[]);
    library.create(WORKSPACE, NOTE, "note-1");
    let announcements = library.listen();
    let connection = subscriptions_of_a_client();
    let (started, snapshot) = mpsc::channel();
    library.snapshot_started = Some(started);

    let (accepted, events) = std::thread::scope(|scope| {
        let reading = scope.spawn(|| {
            subscribe(&library, &connection, "notes.body", note("note-1"), None).expect("subscribe")
        });
        let resume = snapshot
            .recv_timeout(Duration::from_secs(5))
            .expect("snapshot captured its number");
        library.commit(WORKSPACE, NOTE, "note-1", "Edited during snapshot.");
        resume.send(()).expect("resume snapshot");
        reading.join().expect("subscription")
    });

    assert!(
        matches!(events.as_slice(),
            [ProjectionTransportEvent::Snapshot { snapshot, .. }] if snapshot == "Edited during snapshot."
        ),
        "{events:?}"
    );
    let change = announcements.try_recv().expect("store announcement");
    let patches = block_on(deliver_announcement(&library, &connection, &change));
    assert!(
        matches!(patches.as_slice(),
            [ProjectionTransportEvent::Patch { subscription_id, patch, .. }]
            if *subscription_id == accepted.subscription_id && patch == "Edited during snapshot."
        ),
        "{patches:?}"
    );
}

#[test]
fn a_snapshot_taken_after_the_commit_covers_its_queued_announcement() {
    let library = Library::new(&[]);
    library.create(WORKSPACE, NOTE, "note-1");
    let announcements = library.listen();
    library.commit(WORKSPACE, NOTE, "note-1", "Edited before snapshot.");
    let change = announcements.try_recv().expect("store announcement");

    let connection = subscriptions_of_a_client();
    let (_, events) =
        subscribe(&library, &connection, "notes.body", note("note-1"), None).expect("subscribe");
    assert!(
        matches!(events.as_slice(),
            [ProjectionTransportEvent::Snapshot { snapshot, .. }] if snapshot == "Edited before snapshot."
        ),
        "{events:?}"
    );
    assert!(block_on(deliver_announcement(&library, &connection, &change)).is_empty());
}

#[test]
fn a_store_announcement_patches_the_subscription_for_its_resource() {
    let library = Library::new(&[]);
    library.create(WORKSPACE, NOTE, "note-1");
    library.create(WORKSPACE, NOTE, "note-2");
    let connection = subscriptions_of_a_client();
    subscribe(&library, &connection, "notes.body", note("note-1"), None).expect("first note");
    let (second, _) =
        subscribe(&library, &connection, "notes.body", note("note-2"), None).expect("second note");
    let announcements = library.listen();
    library.commit(WORKSPACE, NOTE, "note-2", "Second note edited.");

    let change = announcements.try_recv().expect("store announcement");
    let patches = block_on(deliver_announcement(&library, &connection, &change));
    assert!(
        matches!(patches.as_slice(),
            [ProjectionTransportEvent::Patch { subscription_id, patch, .. }]
            if *subscription_id == second.subscription_id && patch == "Second note edited."
        ),
        "{patches:?}"
    );
}

/// Reverses `changes` as the client, each in the store that journalled it,
/// judging the document each reversal leaves by `validate` and accepting each
/// deletion a reversal makes. A refusal is reported with its store error's
/// code, message and details.
fn revert(
    library: &Library,
    changes: &[ChangeEvent],
    validate: impl Fn(&RevertTarget, &CollaborationCandidate<'_>) -> StoreResult<()>,
) -> Reversals {
    revert_judging_deletions(library, changes, validate, |_| Ok(()))
}

/// Reverses `changes` as `revert` does, judging each deletion a reversal makes
/// by `validate_deletion`.
fn revert_judging_deletions(
    library: &Library,
    changes: &[ChangeEvent],
    validate: impl Fn(&RevertTarget, &CollaborationCandidate<'_>) -> StoreResult<()>,
    validate_deletion: impl Fn(&RevertTarget) -> StoreResult<()>,
) -> Reversals {
    let request = RevertRequest {
        changes: changes
            .iter()
            .map(|event| RevertTarget {
                change: event.cursor().expect("a journalled change"),
                store: BTreeMap::new(),
            })
            .collect(),
        operation_id: "undo".to_owned(),
        intent: None,
    };
    reversals::revert(
        &request,
        &client(),
        |target| Ok(library.store(&target.change.store)),
        validate,
        validate_deletion,
        |error: StoreError| {
            let code = error
                .data
                .as_ref()
                .and_then(|data| data["code"].as_str())
                .unwrap_or("refused")
                .to_owned();
            (code, error.message, error.data)
        },
    )
    .expect("the reversals")
}

/// A validator that refuses the document a reversal of a change to
/// `resource_id` would leave, and accepts every other.
fn refusing(
    resource_id: &'static str,
) -> impl Fn(&RevertTarget, &CollaborationCandidate<'_>) -> StoreResult<()> {
    move |target, _| {
        if target.change.resource_id != resource_id {
            return Ok(());
        }
        Err(StoreError::invalid_request("The document is refused.")
            .with_data(json!({ "code": "validation_failed" })))
    }
}

/// The number of events in each change the stores announce from now.
fn sizes_of_changes(library: &Library) -> Arc<Mutex<Vec<usize>>> {
    let sizes: Arc<Mutex<Vec<usize>>> = Arc::default();
    let heard = Arc::clone(&sizes);
    library
        .authoring
        .stores()
        .changes()
        .listen(move |change| heard.lock().unwrap().push(change.len()));
    sizes
}

/// The code of `reversal`, when it is a refusal.
fn refusal_code(reversal: &Reversal) -> Option<&str> {
    match reversal {
        Reversal::Refused { code, .. } => Some(code),
        _ => None,
    }
}

// The changes of one store that a request names are reversed as one change
// of the store: each is reported reversed, and the stores announce one
// change holding the events of both reversals.
#[test]
fn the_changes_of_one_store_a_request_names_are_reversed_as_one_change() {
    let library = Library::new(&[]);
    library.create(WORKSPACE, &NOTE_PLAN, "note-1");
    library.create(WORKSPACE, &NOTE_PLAN, "note-2");
    let first = library.commit(WORKSPACE, &NOTE_PLAN, "note-1", "First edited.");
    let second = library.commit(WORKSPACE, &NOTE_PLAN, "note-2", "Second edited.");
    let sizes = sizes_of_changes(&library);

    let reversals = revert(&library, &[first, second], |_, _| Ok(()));

    assert!(
        reversals
            .reversals
            .iter()
            .all(|reversal| matches!(reversal, Reversal::Reversed { .. })),
        "{reversals:?}"
    );
    assert_eq!(library.note_body("note-1"), json!("First."));
    assert_eq!(library.note_body("note-2"), json!("First."));
    assert_eq!(*sizes.lock().unwrap(), [2]);
}

// When the reversal of one change of a store is refused, no change of that
// store is reversed: the refused change carries its refusal, and every other
// change of the store is withheld.
#[test]
fn a_refused_reversal_withholds_the_reversals_of_its_stores_other_changes() {
    let library = Library::new(&[]);
    library.create(WORKSPACE, &NOTE_PLAN, "note-1");
    library.create(WORKSPACE, &NOTE_PLAN, "note-2");
    let first = library.commit(WORKSPACE, &NOTE_PLAN, "note-1", "First edited.");
    let second = library.commit(WORKSPACE, &NOTE_PLAN, "note-2", "Second edited.");
    let sizes = sizes_of_changes(&library);

    let reversals = revert(&library, &[first, second], refusing("note-2"));

    let codes: Vec<_> = reversals.reversals.iter().map(refusal_code).collect();
    assert_eq!(
        codes,
        [
            Some("collaboration_reversal_withheld"),
            Some("validation_failed")
        ]
    );
    assert_eq!(library.note_body("note-1"), json!("First edited."));
    assert_eq!(library.note_body("note-2"), json!("Second edited."));
    assert!(sizes.lock().unwrap().is_empty());
}

// A refused reversal in one store leaves the reversals of another store's
// changes made. A note is kept in the workspace store and a draft in a
// session's store.
#[test]
fn a_refused_reversal_in_one_store_leaves_another_stores_reversals_made() {
    let library = Library::new(&["a"]);
    library.create(WORKSPACE, &NOTE_PLAN, "note-1");
    library.create("session/a", &DRAFT_PLAN, "draft-1");
    let note = library.commit(WORKSPACE, &NOTE_PLAN, "note-1", "Note edited.");
    let draft = library.commit("session/a", &DRAFT_PLAN, "draft-1", "Draft edited.");

    let reversals = revert(&library, &[note, draft], refusing("draft-1"));

    assert!(
        matches!(reversals.reversals[0], Reversal::Reversed { .. }),
        "{reversals:?}"
    );
    assert_eq!(
        refusal_code(&reversals.reversals[1]),
        Some("validation_failed")
    );
    assert_eq!(library.note_body("note-1"), json!("First."));
}

/// Creates the note `id` holding `body` as the client, as the operation
/// `operation_id`, in the workspace store, judging the document the creation
/// leaves by `validate`.
fn create_note(
    library: &Library,
    id: &str,
    operation_id: &str,
    body: &str,
    validate: impl Fn(&DocumentTarget, &CollaborationCandidate<'_>) -> Result<(), ProjectionRefusal>,
) -> Result<DocumentChanged, ProjectionRefusal> {
    let request = CreateRequest {
        entity: "Note".to_owned(),
        id: id.to_owned(),
        store: BTreeMap::new(),
        operation_id: operation_id.to_owned(),
        document: json!({ "note_id": id, "body": body, "etag": "" }),
        intent: None,
    };
    documents::create(
        request,
        &client(),
        |entity| {
            library.authoring.entity(entity).ok_or_else(|| {
                ProjectionRefusal::new(ProjectionErrorCode::NotFound, "No such entity.", None)
            })
        },
        |_| Ok(library.store(WORKSPACE)),
        validate,
    )
}

/// Deletes the note `id` as the client, as the operation `operation_id`,
/// from the workspace store, judging the deletion by `validate`.
fn delete_note(
    library: &Library,
    id: &str,
    operation_id: &str,
    validate: impl FnOnce(&DocumentTarget) -> Result<(), ProjectionRefusal>,
) -> Result<DocumentChanged, ProjectionRefusal> {
    let request = DeleteRequest {
        entity: "Note".to_owned(),
        id: id.to_owned(),
        store: BTreeMap::new(),
        operation_id: operation_id.to_owned(),
        intent: Some("tidy up".to_owned()),
    };
    documents::delete(
        request,
        &client(),
        |_| Ok(library.store(WORKSPACE)),
        validate,
    )
}

/// The application's refusal of a document or a deletion.
fn refused_by_the_application() -> ProjectionRefusal {
    ProjectionRefusal::new(
        ProjectionErrorCode::ValidationFailed,
        "The application refuses the note.",
        None,
    )
}

/// Whether the workspace store holds the note `id`.
fn holds_note(library: &Library, id: &str) -> bool {
    library
        .store(WORKSPACE)
        .read_document(NOTE, &CollaborationDocumentId::new(NOTE.name, id))
        .expect("read")
        .is_some()
}

// A session's creation commits the document as the session's principal, and
// answers with the change the store journalled. A subscription that followed
// the absent document is sent the created document's state.
#[test]
fn a_created_document_is_committed_as_the_caller_and_sent_to_its_subscription() {
    let library = Library::new(&[]);
    let connection = subscriptions_of_a_client();
    let (accepted, _) = subscribe(
        &library,
        &connection,
        "notes.authoringState",
        note("note-1"),
        None,
    )
    .expect("subscribe");
    assert!(accepted.absent);

    let created =
        create_note(&library, "note-1", "make", "Made.", |_, _| Ok(())).expect("the creation");

    assert!(!created.duplicate);
    let journalled = library.last_change();
    assert_eq!(created.change, journalled.cursor());
    assert_eq!(journalled.actorid, client().id);
    assert_eq!(journalled.data.operation_id.as_deref(), Some("make"));
    let events = block_on(deliver_change(&library, &connection, &journalled));
    let state = authoring_patch(&events[0])
        .state
        .expect("the document's state");
    assert_eq!(body(&replica(NOTE, &state)), "Made.");
}

// A retry of a creation is answered as a duplicate, and the store journals
// nothing more.
#[test]
fn a_retried_creation_is_answered_as_a_duplicate() {
    let library = Library::new(&[]);
    create_note(&library, "note-1", "make", "Made.", |_, _| Ok(())).expect("the creation");
    let journalled = library.changes.lock().unwrap().len();

    let retried =
        create_note(&library, "note-1", "make", "Made.", |_, _| Ok(())).expect("the retry");

    assert!(retried.duplicate);
    assert_eq!(library.changes.lock().unwrap().len(), journalled);
}

// A creation of a document the store holds is refused as a conflict, and the
// document stays as it was.
#[test]
fn a_creation_of_a_document_its_store_holds_is_refused_as_a_conflict() {
    let library = Library::new(&[]);
    library.create(WORKSPACE, NOTE, "note-1");

    let refused =
        create_note(&library, "note-1", "make", "Made.", |_, _| Ok(())).expect_err("a refusal");

    assert_eq!(refused.code, ProjectionErrorCode::Conflict);
    assert_eq!(
        refused.details.as_ref().map(|details| &details["code"]),
        Some(&json!("collaboration_document_exists"))
    );
    assert_eq!(library.note_body("note-1"), json!("First."));
}

// A creation the application refuses is refused with the application's
// refusal, and the store holds no document.
#[test]
fn a_creation_the_application_refuses_stores_nothing() {
    let library = Library::new(&[]);

    let refused = create_note(&library, "note-1", "make", "Made.", |_, _| {
        Err(refused_by_the_application())
    })
    .expect_err("a refusal");

    assert_eq!(refused.code, ProjectionErrorCode::ValidationFailed);
    assert!(!holds_note(&library, "note-1"));
}

// A session's deletion deletes the document as the session's principal, and
// the store journals it as the operation the request names. A subscription
// following the document is told it is gone.
#[test]
fn a_deleted_document_is_journalled_as_the_caller_and_its_subscription_is_told_it_is_gone() {
    let library = Library::new(&[]);
    library.create(WORKSPACE, NOTE, "note-1");
    let connection = subscriptions_of_a_client();
    subscribe(
        &library,
        &connection,
        "notes.authoringState",
        note("note-1"),
        None,
    )
    .expect("subscribe");

    let deleted = delete_note(&library, "note-1", "remove", |_| Ok(())).expect("the deletion");

    assert!(!deleted.duplicate);
    let journalled = library.last_change();
    assert_eq!(deleted.change, journalled.cursor());
    assert_eq!(journalled.actorid, client().id);
    assert_eq!(journalled.intent.as_deref(), Some("tidy up"));
    assert_eq!(journalled.data.operation_id.as_deref(), Some("remove"));
    assert!(!holds_note(&library, "note-1"));
    let events = block_on(deliver_change(&library, &connection, &journalled));
    assert_eq!(authoring_patch(&events[0]), AuthoringStatePatch::remove());
}

// A retry of a deletion is answered as a duplicate, with the change the
// deletion journalled.
#[test]
fn a_retried_deletion_is_answered_as_a_duplicate() {
    let library = Library::new(&[]);
    library.create(WORKSPACE, NOTE, "note-1");
    let deleted = delete_note(&library, "note-1", "remove", |_| Ok(())).expect("the deletion");

    let retried = delete_note(&library, "note-1", "remove", |_| Ok(())).expect("the retry");

    assert!(retried.duplicate);
    assert_eq!(retried.change, deleted.change);
}

// A deletion of a document the store does not hold is refused as not found.
#[test]
fn a_deletion_of_a_document_its_store_does_not_hold_is_refused_as_not_found() {
    let library = Library::new(&[]);

    let refused = delete_note(&library, "note-1", "remove", |_| Ok(())).expect_err("a refusal");

    assert_eq!(refused.code, ProjectionErrorCode::NotFound);
    assert_eq!(
        refused.details.as_ref().map(|details| &details["code"]),
        Some(&json!("collaboration_document_not_found"))
    );
}

// A deletion the application refuses is refused with the application's
// refusal, and the store still holds the document.
#[test]
fn a_deletion_the_application_refuses_leaves_the_document() {
    let library = Library::new(&[]);
    library.create(WORKSPACE, NOTE, "note-1");

    let refused = delete_note(&library, "note-1", "remove", |_| {
        Err(refused_by_the_application())
    })
    .expect_err("a refusal");

    assert_eq!(refused.code, ProjectionErrorCode::ValidationFailed);
    assert_eq!(library.note_body("note-1"), json!("First."));
}

// The reversal of a document's creation is judged as a deletion of the
// document. A reversal whose deletion the application refuses is refused with
// the application's refusal, and the store still holds the document.
#[test]
fn the_reversal_of_a_creation_is_judged_as_a_deletion() {
    let library = Library::new(&[]);
    create_note(&library, "note-1", "make", "First.", |_, _| Ok(())).expect("the creation");
    let created = library.last_change();

    let reversals = revert_judging_deletions(
        &library,
        &[created],
        |_, _| Ok(()),
        |target| {
            Err(
                StoreError::invalid_request(format!("{} is kept.", target.change.resource_id))
                    .with_data(json!({ "code": "validation_failed" })),
            )
        },
    );

    assert!(
        matches!(&reversals.reversals[0],
            Reversal::Refused { code, message, .. }
            if code == "validation_failed" && message == "note-1 is kept."
        ),
        "{reversals:?}"
    );
    assert!(holds_note(&library, "note-1"));
}

// The reversal of the change a session's deletion answers with restores the
// document as it stood.
#[test]
fn the_reversal_of_a_deletion_restores_the_document() {
    let library = Library::new(&[]);
    library.create(WORKSPACE, NOTE, "note-1");
    library.commit(WORKSPACE, NOTE, "note-1", "Edited.");
    delete_note(&library, "note-1", "remove", |_| Ok(())).expect("the deletion");

    let reversals = revert(&library, &[library.last_change()], |_, _| Ok(()));

    assert!(
        matches!(reversals.reversals[0], Reversal::Reversed { .. }),
        "{reversals:?}"
    );
    assert_eq!(library.note_body("note-1"), json!("Edited."));
}
