// Session protocol contracts exercised by each transport.
use std::collections::{HashMap, HashSet};
use std::num::NonZeroUsize;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use clerkenwell_axum::{ProjectionServer, RpcFailure};
use clerkenwell_events::{ActorKind, Principal};
use clerkenwell_schema::{
    GeneratedCommandSpec, GeneratedMaterializationPlan, GeneratedMutationSpec,
    GeneratedProjectionSpec,
};
use clerkenwell_session::transport::ProjectionErrorCode;
use clerkenwell_session::{
    AnnouncementFeed, Caller, ConnectionId, Held, ModificationCounter, Modified, MonotonicClock,
    NumberedSnapshot, ProjectionFailure, ProjectionHost, ProjectionRegistry,
    ProjectionSubscription,
};
use serde_json::{json, Value};
use tokio::sync::{Notify, Semaphore};

use super::{connect_as, disconnect, listen, read_message, send_text, Endpoint, Socket};

/// The schema of every parameter, result and snapshot here.
const OBJECT_SCHEMA: &str = r#"{"type":"object"}"#;

/// The description of every projection, mutation and command here.
const DESCRIPTION: &str = "An operation the tests make.";

static PROJECTIONS: &[GeneratedProjectionSpec] = &[
    GeneratedProjectionSpec {
        name: "counters.value",
        description: DESCRIPTION,
        depends_on: &["Counter"],
        materialization: GeneratedMaterializationPlan::Reset,
        params_schema: OBJECT_SCHEMA,
        snapshot_schema: OBJECT_SCHEMA,
    },
    GeneratedProjectionSpec {
        name: "clock.held",
        description: DESCRIPTION,
        depends_on: &["Clock"],
        materialization: GeneratedMaterializationPlan::Reset,
        params_schema: OBJECT_SCHEMA,
        snapshot_schema: OBJECT_SCHEMA,
    },
];
static MUTATIONS: &[GeneratedMutationSpec] = &[GeneratedMutationSpec {
    name: "counter.increment",
    description: DESCRIPTION,
    touches: &["Counter"],
    params_schema: OBJECT_SCHEMA,
    result_schema: OBJECT_SCHEMA,
}];
static COMMANDS: &[GeneratedCommandSpec] = &[
    GeneratedCommandSpec {
        name: "counter.reset",
        description: DESCRIPTION,
        touches: &["Counter"],
        changes_state: true,
        params_schema: OBJECT_SCHEMA,
        result_schema: OBJECT_SCHEMA,
    },
    GeneratedCommandSpec {
        name: "counter.countTo",
        description: DESCRIPTION,
        touches: &["Counter"],
        changes_state: true,
        params_schema: OBJECT_SCHEMA,
        result_schema: OBJECT_SCHEMA,
    },
];
static REGISTRY: ProjectionRegistry =
    ProjectionRegistry::new("counters", PROJECTIONS, MUTATIONS, COMMANDS, &[]);

/// Counters by id, a projection whose snapshot waits to be released, gates a
/// command waits at until the test opens them, and the feed the counters
/// announce each value a count reaches on. The counters keep the connection
/// of each command's caller, in the order the commands start, and each
/// connection the server says has ended.
pub(super) struct Counters {
    values: Mutex<HashMap<String, u64>>,
    released: Semaphore,
    gates: Mutex<HashMap<String, Arc<Semaphore>>>,
    announcements: AnnouncementFeed<Value>,
    /// Numbered while the values' lock is held, as each value is saved.
    modifications: ModificationCounter,
    clock: MonotonicClock,
    callers: Mutex<Vec<Option<ConnectionId>>>,
    ended: Mutex<Vec<ConnectionId>>,
    ending: Notify,
}

impl Default for Counters {
    fn default() -> Self {
        Self {
            values: Mutex::default(),
            released: Semaphore::new(0),
            gates: Mutex::default(),
            announcements: AnnouncementFeed::default(),
            modifications: ModificationCounter::default(),
            clock: MonotonicClock::new(|| Duration::ZERO),
            callers: Mutex::default(),
            ended: Mutex::default(),
            ending: Notify::new(),
        }
    }
}

impl Counters {
    /// The connection of each command's caller, in the order the commands
    /// started.
    pub(super) fn callers(&self) -> Vec<Option<ConnectionId>> {
        self.callers.lock().expect("callers").clone()
    }

    /// Each connection the server has said ended, in order.
    pub(super) fn ended(&self) -> Vec<ConnectionId> {
        self.ended.lock().expect("ended").clone()
    }

    /// Returns once the server has said a connection ended since the last
    /// return.
    pub(super) async fn connection_ended(&self) {
        self.ending.notified().await;
    }

    /// The gate `name`, closed until it is opened.
    fn gate(&self, name: &str) -> Arc<Semaphore> {
        Arc::clone(
            self.gates
                .lock()
                .expect("gates")
                .entry(name.to_owned())
                .or_insert_with(|| Arc::new(Semaphore::new(0))),
        )
    }

    pub(super) fn open(&self, name: &str) {
        self.gate(name).add_permits(1);
    }

    /// Saves `value` as counter `id`, and returns the modification's number.
    fn set(&self, id: &str, value: u64) -> u64 {
        let mut values = self.values.lock().expect("values");
        let modification = self.modifications.take();
        values.insert(id.to_owned(), value);
        modification
    }
}

fn counter_id(params: &Value) -> Result<String, RpcFailure> {
    params["counter_id"]
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| RpcFailure::new(ProjectionErrorCode::InvalidParams, "A counter id.", None))
}

impl ProjectionHost for Counters {
    type Snapshot = Value;
    type Patch = Value;
    type Delivery = ();
    type MutationResult = Value;
    type CommandResult = Value;
    type Announcement = Value;
    type Failure = RpcFailure;

    fn registry(&self) -> &ProjectionRegistry {
        &REGISTRY
    }

    fn announcements(&self) -> Option<&AnnouncementFeed<Value>> {
        Some(&self.announcements)
    }

    fn modifications(&self) -> &ModificationCounter {
        &self.modifications
    }

    fn clock(&self) -> &MonotonicClock {
        &self.clock
    }

    async fn snapshot(
        &self,
        _caller: &Caller,
        projection: &str,
        params: &Value,
        _held: Option<&()>,
    ) -> Result<NumberedSnapshot<Value>, RpcFailure> {
        if projection == "clock.held" {
            let _released = self.released.acquire().await.expect("the release");
            return Ok(NumberedSnapshot {
                snapshot: json!({ "held": false }),
                through: self.modifications.last(),
            });
        }
        let id = counter_id(params)?;
        let values = self.values.lock().expect("values");
        Ok(NumberedSnapshot {
            snapshot: json!({ "value": values.get(&id).copied().unwrap_or(0) }),
            through: self.modifications.last(),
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
        caller: &Caller,
        _mutation: &str,
        params: Value,
    ) -> Result<Modified<Value>, RpcFailure> {
        let principal = caller.principal();
        assert!(params.get("panic").is_none(), "the mutation panicked");
        if let Some(details) = params.get("refuse") {
            return Err(RpcFailure::new(
                ProjectionErrorCode::Conflict,
                "Refused.",
                Some(details.clone()),
            ));
        }
        let id = counter_id(&params)?;
        let mut values = self.values.lock().expect("values");
        let modification = self.modifications.take();
        let value = values.entry(id.clone()).or_default();
        *value += 1;
        Ok(Modified {
            result: json!({ "counter_id": id, "value": *value, "by": principal.id }),
            modification: Some(modification),
        })
    }

    async fn mutation_patch(
        &self,
        _mutation: &str,
        result: &Value,
        subscription: &ProjectionSubscription<Held<()>>,
    ) -> Option<Value> {
        (subscription.params["counter_id"] == result["counter_id"])
            .then(|| json!({ "value": result["value"] }))
    }

    async fn command(
        &self,
        caller: &Caller,
        command: &str,
        params: Value,
    ) -> Result<Modified<Value>, RpcFailure> {
        let principal = caller.principal();
        self.callers
            .lock()
            .expect("callers")
            .push(caller.connection());
        if let Some(gate) = params["gate"].as_str() {
            let _opened = self.gate(gate).acquire_owned().await.expect("the gate");
        }
        assert!(params.get("fail").is_none(), "the command failed");
        let id = counter_id(&params)?;
        if command == "counter.countTo" {
            let to = params["to"].as_u64().expect("a count");
            for value in 1..=to {
                let modification = self.set(&id, value);
                self.announcements.announce(
                    &["Counter"],
                    modification,
                    json!({ "counter_id": id, "value": value }),
                );
            }
            // Each value the count reaches was announced.
            return Ok(Modified {
                result: json!({ "counter_id": id, "value": to, "by": principal.id }),
                modification: None,
            });
        }
        let modification = self.set(&id, 0);
        if let Some(saved) = params["saved"].as_str() {
            self.open(saved);
        }
        if let Some(gate) = params["then_gate"].as_str() {
            let _opened = self.gate(gate).acquire_owned().await.expect("the gate");
        }
        Ok(Modified {
            result: json!({ "counter_id": id, "value": 0, "by": principal.id }),
            modification: Some(modification),
        })
    }

    async fn command_patch(
        &self,
        _command: &str,
        result: &Value,
        subscription: &ProjectionSubscription<Held<()>>,
    ) -> Option<Value> {
        (subscription.params["counter_id"] == result["counter_id"])
            .then(|| json!({ "value": result["value"] }))
    }

    async fn announcement_patch(
        &self,
        announcement: &Value,
        subscription: &ProjectionSubscription<Held<()>>,
    ) -> Option<Value> {
        (subscription.params["counter_id"] == announcement["counter_id"])
            .then(|| json!({ "value": announcement["value"] }))
    }

    fn disconnected(&self, connection: ConnectionId) {
        self.ended.lock().expect("ended").push(connection);
        self.ending.notify_one();
    }
}

pub(super) async fn start(window: usize) -> (Endpoint, std::sync::Arc<ProjectionServer<Counters>>) {
    start_with(window, 8).await
}

/// A server that runs at most `commands` commands at once.
async fn start_with(
    window: usize,
    commands: usize,
) -> (Endpoint, std::sync::Arc<ProjectionServer<Counters>>) {
    let window = NonZeroUsize::new(window).expect("a publication window");
    let commands = NonZeroUsize::new(commands).expect("a command limit");
    let server = ProjectionServer::new(Counters::default(), window, commands);
    let endpoint = listen(&server).await;
    (endpoint, server)
}

pub(super) async fn connect(url: &Endpoint) -> Socket {
    connect_as(url, "client").await
}

async fn send(socket: &mut Socket, frame: Value) {
    send_text(socket, frame.to_string()).await;
}

async fn request(socket: &mut Socket, id: u64, method: &str, params: Value) {
    send(
        socket,
        json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }),
    )
    .await;
}

/// The frames of `message`, in order: the frames of a batch, or the message
/// itself.
fn frames(message: String) -> Vec<String> {
    match serde_json::from_str(&message).expect("a JSON message") {
        Value::Array(frames) => {
            assert!(frames.len() > 1, "a batch of one frame: {message}");
            frames.iter().map(Value::to_string).collect()
        }
        _ => vec![message],
    }
}

/// The next frame `socket` receives, taking the frames of a batch in turn.
async fn read_text(socket: &mut Socket) -> Option<String> {
    if let Some(frame) = socket.pending.pop_front() {
        return Some(frame);
    }
    let mut frames = frames(read_message(socket).await?).into_iter();
    let frame = frames.next();
    socket.pending.extend(frames);
    frame
}

/// The frames of the next message `socket` receives, in order. The test has
/// taken every frame of the messages before it.
async fn next_message(socket: &mut Socket) -> Vec<Value> {
    assert!(socket.pending.is_empty(), "frames of an earlier message");
    let message = read_message(socket).await.expect("an open connection");
    frames(message)
        .iter()
        .map(|frame| serde_json::from_str(frame).expect("a JSON frame"))
        .collect()
}

pub(super) async fn next(socket: &mut Socket) -> Value {
    let text = read_text(socket).await.expect("an open connection");
    serde_json::from_str(&text).expect("a JSON frame")
}

pub(super) async fn closed(socket: &mut Socket) -> bool {
    read_text(socket).await.is_none()
}

/// Starts `server` shutting down, and returns its shutdown once the server
/// has begun refusing what arrives.
pub(super) async fn begin_shutting_down(
    server: &Arc<ProjectionServer<Counters>>,
) -> tokio::task::JoinHandle<()> {
    begin_shutting_down_and_wait(server).await.0
}

/// Starts `server` shutting down, as [`begin_shutting_down`] does, and
/// returns with its shutdown whether the shutdown found something to wait
/// for.
pub(super) async fn begin_shutting_down_and_wait(
    server: &Arc<ProjectionServer<Counters>>,
) -> (tokio::task::JoinHandle<()>, bool) {
    let server = Arc::clone(server);
    let (begun, began) = tokio::sync::oneshot::channel();
    let shutting_down = tokio::spawn(async move {
        let shutdown = server.shut_down();
        tokio::pin!(shutdown);
        // The first poll marks the server as shutting down, and ends the
        // shutdown of a server with nothing to wait for.
        let ended = tokio::select! {
            biased;
            () = &mut shutdown => true,
            () = std::future::ready(()) => false,
        };
        let _ = begun.send(!ended);
        if !ended {
            shutdown.await;
        }
    });
    let waits = began.await.expect("the shutdown began");
    (shutting_down, waits)
}

/// Whether no frame is on its way to `socket`. The socket runs a command, as
/// request `id`, on a counter no subscription follows, and its next frame is
/// the command's answer: a command's caller takes every change published
/// before the command's answer first.
async fn quiet(socket: &mut Socket, id: u64) -> bool {
    request(
        socket,
        id,
        "projection.command",
        json!({
            "command": "counter.reset",
            "operation_id": format!("quiet-{id}"),
            "params": { "counter_id": "followed by no subscription" },
        }),
    )
    .await;
    next(socket).await["id"] == json!(id)
}

async fn subscribe(socket: &mut Socket, id: u64, projection: &str, params: Value) -> Value {
    request(
        socket,
        id,
        "projection.subscribe",
        json!({ "projection": projection, "params": params }),
    )
    .await;
    let response = next(socket).await;
    assert_eq!(response["id"], json!(id), "{response}");
    response["result"].clone()
}

pub(super) async fn increment(socket: &mut Socket, id: u64, counter: &str) -> Value {
    request(
        socket,
        id,
        "projection.mutate",
        json!({ "mutation": "counter.increment", "params": { "counter_id": counter } }),
    )
    .await;
    let response = next(socket).await;
    assert_eq!(response["id"], json!(id), "{response}");
    response["result"].clone()
}

async fn reset(socket: &mut Socket, id: u64, counter: &str) -> Value {
    request(
        socket,
        id,
        "projection.command",
        json!({
            "command": "counter.reset",
            "operation_id": format!("reset-{id}"),
            "params": { "counter_id": counter },
        }),
    )
    .await;
    let response = next(socket).await;
    assert_eq!(response["id"], json!(id), "{response}");
    response["result"].clone()
}

pub(super) async fn reset_at_gate(socket: &mut Socket, id: u64, counter: &str, gate: &str) {
    request(
        socket,
        id,
        "projection.command",
        json!({
            "command": "counter.reset",
            "params": { "counter_id": counter, "gate": gate },
        }),
    )
    .await;
}

fn update(frame: &Value) -> &Value {
    assert_eq!(frame["method"], "projection.update", "{frame}");
    &frame["params"]
}

#[tokio::test]
async fn each_request_is_made_as_the_principal_its_connection_authenticated_as() {
    let (url, _) = start(8).await;
    let mut alice = connect_as(&url, "alice").await;
    let mut bob = connect_as(&url, "bob").await;

    assert_eq!(increment(&mut alice, 1, "a").await["result"]["by"], "alice");
    assert_eq!(increment(&mut bob, 1, "a").await["result"]["by"], "bob");
}

// Every command a connection requests reaches the host with that
// connection, and each connection has a connection of its own.
#[tokio::test]
async fn each_command_reaches_the_host_on_the_connection_that_requested_it() {
    let (url, server) = start(8).await;
    let mut alice = connect_as(&url, "alice").await;
    let mut bob = connect_as(&url, "bob").await;

    reset(&mut alice, 1, "a").await;
    reset(&mut alice, 2, "a").await;
    reset(&mut bob, 1, "a").await;

    let callers = server.application().callers();
    let [Some(first), Some(second), Some(third)] = callers[..] else {
        panic!("a command reached the host on no connection: {callers:?}");
    };
    assert_eq!(first, second);
    assert_ne!(first, third);
}

// The host is told once that a connection has ended, naming the connection
// its commands reached the host on.
#[tokio::test]
async fn the_host_is_told_once_a_connection_has_ended() {
    let (url, server) = start(8).await;
    let mut socket = connect(&url).await;
    reset(&mut socket, 1, "a").await;
    disconnect(socket).await;

    server.application().connection_ended().await;
    let connection = server.application().callers()[0].expect("a connection");
    assert_eq!(server.application().ended(), [connection]);
}

// A shutdown resolves once the host has been told each session ended: the
// session a client ended itself and the session the shutdown closed. The test
// reads what the host was told as soon as the shutdown resolves, with no wait.
#[tokio::test]
async fn a_shutdown_resolves_once_the_host_has_been_told_each_session_ended() {
    let (url, server) = start(8).await;
    let mut ended = connect(&url).await;
    let mut open = connect(&url).await;
    reset(&mut ended, 1, "a").await;
    reset(&mut open, 1, "a").await;
    disconnect(ended).await;

    server.shut_down().await;

    let told = server.application().ended();
    let connections: HashSet<_> = server
        .application()
        .callers()
        .into_iter()
        .flatten()
        .collect();
    assert_eq!(told.len(), 2);
    assert_eq!(told.into_iter().collect::<HashSet<_>>(), connections);
    assert!(closed(&mut open).await);
}

#[tokio::test]
async fn a_subscriber_receives_its_reply_then_its_snapshot() {
    let (url, _) = start(8).await;
    let mut socket = connect(&url).await;

    let accepted = subscribe(
        &mut socket,
        1,
        "counters.value",
        json!({ "counter_id": "a" }),
    )
    .await;

    let snapshot = next(&mut socket).await;
    let snapshot = update(&snapshot);
    assert_eq!(snapshot["kind"], "snapshot");
    assert_eq!(snapshot["subscription_id"], accepted["subscription_id"]);
    assert_eq!(snapshot["revision"], accepted["revision"]);
    assert_eq!(snapshot["snapshot"], json!({ "value": 0 }));
}

#[tokio::test]
async fn a_mutation_on_one_connection_patches_a_subscription_on_another() {
    let (url, _) = start(8).await;
    let mut reader = connect(&url).await;
    let mut writer = connect(&url).await;
    let accepted = subscribe(
        &mut reader,
        1,
        "counters.value",
        json!({ "counter_id": "a" }),
    )
    .await;
    next(&mut reader).await;

    increment(&mut writer, 1, "a").await;

    let patch = next(&mut reader).await;
    let patch = update(&patch);
    assert_eq!(patch["kind"], "patch");
    assert_eq!(patch["subscription_id"], accepted["subscription_id"]);
    assert_eq!(patch["from_revision"], accepted["revision"]);
    assert_eq!(patch["patch"], json!({ "value": 1 }));
}

// The updates one change brings a connection arrive in one message, in the
// order of its subscriptions. The reading connection subscribes twice to the
// counter another connection increments.
#[tokio::test]
async fn the_updates_a_change_brings_a_connection_arrive_in_one_message() {
    let (url, _) = start(8).await;
    let mut reader = connect(&url).await;
    let mut writer = connect(&url).await;
    let mut subscriptions = Vec::new();
    for id in 1..=2 {
        let accepted = subscribe(
            &mut reader,
            id,
            "counters.value",
            json!({ "counter_id": "a" }),
        )
        .await;
        next(&mut reader).await;
        subscriptions.push(accepted["subscription_id"].clone());
    }

    increment(&mut writer, 1, "a").await;

    let message = next_message(&mut reader).await;
    let patched: Vec<_> = message
        .iter()
        .map(|frame| update(frame)["subscription_id"].clone())
        .collect();
    assert_eq!(patched, subscriptions);
}

// A request's response and the updates it brings its own connection arrive
// in one message, the response first.
#[tokio::test]
async fn a_response_and_the_updates_its_request_brings_arrive_in_one_message() {
    let (url, _) = start(8).await;
    let mut socket = connect(&url).await;
    let accepted = subscribe(
        &mut socket,
        1,
        "counters.value",
        json!({ "counter_id": "a" }),
    )
    .await;
    next(&mut socket).await;

    request(
        &mut socket,
        2,
        "projection.mutate",
        json!({ "mutation": "counter.increment", "params": { "counter_id": "a" } }),
    )
    .await;

    let message = next_message(&mut socket).await;
    let [response, patch] = message.as_slice() else {
        panic!("a response and a patch in one message: {message:?}")
    };
    assert_eq!(response["id"], json!(2), "{response}");
    assert_eq!(
        update(patch)["subscription_id"],
        accepted["subscription_id"]
    );
}

#[tokio::test]
async fn a_mutation_patches_its_own_connection_once() {
    let (url, _) = start(8).await;
    let mut socket = connect(&url).await;
    subscribe(
        &mut socket,
        1,
        "counters.value",
        json!({ "counter_id": "a" }),
    )
    .await;
    next(&mut socket).await;

    let accepted = increment(&mut socket, 2, "a").await;

    let patch = next(&mut socket).await;
    assert_eq!(update(&patch)["to_revision"], accepted["revision"]);
    assert!(quiet(&mut socket, 3).await, "a second patch arrived");
}

#[tokio::test]
async fn a_mutation_patches_no_subscription_it_does_not_affect() {
    let (url, _) = start(8).await;
    let mut reader = connect(&url).await;
    let mut writer = connect(&url).await;
    subscribe(
        &mut reader,
        1,
        "counters.value",
        json!({ "counter_id": "a" }),
    )
    .await;
    next(&mut reader).await;

    increment(&mut writer, 1, "b").await;

    assert!(
        quiet(&mut reader, 2).await,
        "a patch arrived for another counter"
    );
}

#[tokio::test]
async fn a_command_answers_its_caller_then_patches_its_own_connection() {
    let (url, _) = start(8).await;
    let mut socket = connect_as(&url, "alice").await;
    subscribe(
        &mut socket,
        1,
        "counters.value",
        json!({ "counter_id": "a" }),
    )
    .await;
    next(&mut socket).await;
    increment(&mut socket, 2, "a").await;
    next(&mut socket).await;

    let accepted = reset(&mut socket, 3, "a").await;

    assert_eq!(accepted["operation_id"], "reset-3");
    assert_eq!(accepted["result"]["by"], "alice");
    let patch = next(&mut socket).await;
    let patch = update(&patch);
    assert_eq!(patch["to_revision"], accepted["revision"]);
    assert_eq!(patch["patch"]["value"], accepted["result"]["value"]);
}

#[tokio::test]
async fn a_command_on_one_connection_patches_a_subscription_on_another() {
    let (url, _) = start(8).await;
    let mut reader = connect(&url).await;
    let mut writer = connect(&url).await;
    let accepted = subscribe(
        &mut reader,
        1,
        "counters.value",
        json!({ "counter_id": "a" }),
    )
    .await;
    next(&mut reader).await;
    increment(&mut writer, 1, "a").await;
    let incremented = next(&mut reader).await;
    let incremented = update(&incremented);

    let reset = reset(&mut writer, 2, "a").await;

    let patch = next(&mut reader).await;
    let patch = update(&patch);
    assert_eq!(patch["kind"], "patch");
    assert_eq!(patch["subscription_id"], accepted["subscription_id"]);
    assert_eq!(patch["from_revision"], incremented["to_revision"]);
    assert_eq!(patch["patch"]["value"], reset["result"]["value"]);
}

#[tokio::test]
async fn a_running_command_holds_back_none_of_its_connections_requests_or_updates() {
    let (url, server) = start(8).await;
    let mut socket = connect(&url).await;
    let mut other = connect(&url).await;
    subscribe(
        &mut socket,
        1,
        "counters.value",
        json!({ "counter_id": "a" }),
    )
    .await;
    next(&mut socket).await;
    reset_at_gate(&mut socket, 2, "a", "reset").await;

    let incremented = increment(&mut socket, 3, "a").await;
    let own = next(&mut socket).await;
    assert_eq!(update(&own)["to_revision"], incremented["revision"]);
    increment(&mut other, 1, "a").await;
    let theirs = next(&mut socket).await;
    let theirs = update(&theirs);
    server.application().open("reset");

    let response = next(&mut socket).await;
    assert_eq!(response["id"], json!(2), "{response}");
    let patch = next(&mut socket).await;
    let patch = update(&patch);
    assert_eq!(patch["from_revision"], theirs["to_revision"]);
    assert_eq!(patch["to_revision"], response["result"]["revision"]);
    assert_eq!(
        patch["patch"]["value"],
        response["result"]["result"]["value"]
    );
}

#[tokio::test]
async fn commands_are_answered_by_their_ids_in_the_order_they_finish() {
    let (url, server) = start(8).await;
    let mut socket = connect(&url).await;
    reset_at_gate(&mut socket, 1, "x", "first").await;
    reset_at_gate(&mut socket, 2, "y", "second").await;

    server.application().open("second");
    let second = next(&mut socket).await;
    server.application().open("first");
    let first = next(&mut socket).await;

    assert_eq!(second["id"], json!(2), "{second}");
    assert_eq!(second["result"]["result"]["counter_id"], "y");
    assert_eq!(first["id"], json!(1), "{first}");
    assert_eq!(first["result"]["result"]["counter_id"], "x");
}

#[tokio::test]
async fn a_command_running_when_its_connection_closes_still_reaches_other_connections() {
    let (url, server) = start(8).await;
    let mut reader = connect(&url).await;
    let mut writer = connect(&url).await;
    subscribe(
        &mut reader,
        1,
        "counters.value",
        json!({ "counter_id": "a" }),
    )
    .await;
    next(&mut reader).await;
    increment(&mut writer, 1, "a").await;
    let incremented = next(&mut reader).await;
    let incremented = update(&incremented);

    reset_at_gate(&mut writer, 2, "a", "reset").await;
    disconnect(writer).await;
    server.application().open("reset");

    let patch = next(&mut reader).await;
    let patch = update(&patch);
    assert_eq!(patch["from_revision"], incremented["to_revision"]);
    assert_ne!(patch["patch"]["value"], incremented["patch"]["value"]);
}

#[tokio::test]
async fn a_command_whose_run_ends_without_a_result_is_refused_addressed_to_it() {
    let (url, _) = start(8).await;
    let mut socket = connect(&url).await;

    request(
        &mut socket,
        1,
        "projection.command",
        json!({ "command": "counter.reset", "params": { "counter_id": "a", "fail": true } }),
    )
    .await;

    let response = next(&mut socket).await;
    assert_eq!(response["id"], json!(1));
    let data = &response["error"]["data"];
    assert_eq!(data["code"], "internal_error");
    assert_eq!(data["projection_error"]["operation"], "command");
    assert_eq!(data["projection_error"]["name"], "counter.reset");
}

#[tokio::test]
async fn a_command_s_announcements_reach_its_caller_before_its_response() {
    let (url, _) = start(8).await;
    let mut socket = connect(&url).await;
    let accepted = subscribe(
        &mut socket,
        1,
        "counters.value",
        json!({ "counter_id": "a" }),
    )
    .await;
    next(&mut socket).await;
    let count = 3;

    request(
        &mut socket,
        2,
        "projection.command",
        json!({ "command": "counter.countTo", "params": { "counter_id": "a", "to": count } }),
    )
    .await;

    let mut held = accepted["revision"].clone();
    for value in 1..=count {
        let patch = next(&mut socket).await;
        let patch = update(&patch);
        assert_eq!(patch["subscription_id"], accepted["subscription_id"]);
        assert_eq!(patch["from_revision"], held);
        assert_eq!(patch["patch"]["value"], json!(value));
        held = patch["to_revision"].clone();
    }
    let response = next(&mut socket).await;
    assert_eq!(response["id"], json!(2), "{response}");
    assert_eq!(response["result"]["result"]["value"], json!(count));
}

#[tokio::test]
async fn an_announcement_reaches_every_connection_subscribed_to_what_it_changed_and_no_other() {
    let (url, server) = start(8).await;
    let mut first = connect(&url).await;
    let mut second = connect(&url).await;
    let mut elsewhere = connect(&url).await;
    for socket in [&mut first, &mut second] {
        subscribe(socket, 1, "counters.value", json!({ "counter_id": "a" })).await;
        next(socket).await;
    }
    subscribe(
        &mut elsewhere,
        1,
        "counters.value",
        json!({ "counter_id": "b" }),
    )
    .await;
    next(&mut elsewhere).await;

    let counters = server.application();
    for (id, value) in [("a", 7), ("b", 9)] {
        counters.announcements.announce(
            &["Counter"],
            counters.set(id, value),
            json!({ "counter_id": id, "value": value }),
        );
    }

    for socket in [&mut first, &mut second] {
        let patch = next(socket).await;
        assert_eq!(update(&patch)["patch"], json!({ "value": 7 }));
    }
    let patch = next(&mut elsewhere).await;
    assert_eq!(
        update(&patch)["patch"],
        json!({ "value": 9 }),
        "the first update another counter's subscriber takes is its own counter's"
    );
}

#[tokio::test]
async fn a_command_beyond_the_servers_limit_is_refused_as_rate_limit_until_one_finishes() {
    let (url, server) = start_with(8, 1).await;
    let mut first = connect(&url).await;
    let mut second = connect(&url).await;
    reset_at_gate(&mut first, 1, "a", "held").await;
    // The first connection serves its frames in order, so its command has
    // started once this answers.
    increment(&mut first, 2, "b").await;

    request(
        &mut second,
        1,
        "projection.command",
        json!({ "command": "counter.reset", "params": { "counter_id": "c" } }),
    )
    .await;
    let refused = next(&mut second).await;
    assert_eq!(refused["id"], json!(1), "{refused}");
    let envelope = &refused["error"]["data"]["projection_error"];
    assert_eq!(envelope["code"], "rate_limit");
    assert_eq!(envelope["retryable"], true);
    assert_eq!(envelope["operation"], "command");
    assert_eq!(envelope["name"], "counter.reset");

    server.application().open("held");
    assert_eq!(next(&mut first).await["id"], json!(1));
    let retried = reset(&mut second, 2, "c").await;
    assert_eq!(retried["result"]["counter_id"], "c");
}

#[tokio::test]
async fn a_connection_that_falls_behind_skips_every_publication_its_snapshots_hold() {
    let (url, server) = start(1).await;
    let mut reader = connect(&url).await;
    let mut writer = connect(&url).await;
    let counter = subscribe(
        &mut reader,
        1,
        "counters.value",
        json!({ "counter_id": "a" }),
    )
    .await;
    next(&mut reader).await;
    // The reader's connection waits on this snapshot while the writer mutates.
    request(
        &mut reader,
        2,
        "projection.subscribe",
        json!({ "projection": "clock.held" }),
    )
    .await;
    for id in 1..=3 {
        increment(&mut writer, id, "a").await;
    }
    server.application().released.add_permits(8);
    let resynced = loop {
        let frame = next(&mut reader).await;
        let params = &frame["params"];
        if frame["method"] == "projection.update"
            && params["kind"] == "snapshot"
            && params["subscription_id"] == counter["subscription_id"]
        {
            break params.clone();
        }
    };

    increment(&mut writer, 4, "a").await;

    let patch = loop {
        let frame = next(&mut reader).await;
        if frame["method"] == "projection.update"
            && frame["params"]["subscription_id"] == counter["subscription_id"]
        {
            break frame["params"].clone();
        }
    };
    assert_eq!(patch["kind"], "patch");
    assert_eq!(patch["from_revision"], resynced["revision"]);
    assert_ne!(patch["patch"]["value"], resynced["snapshot"]["value"]);
}

#[tokio::test]
async fn a_subscription_whose_snapshot_holds_a_running_command_s_modification_is_not_sent_it() {
    let (url, server) = start(8).await;
    let mut socket = connect(&url).await;
    increment(&mut socket, 1, "a").await;
    request(
        &mut socket,
        2,
        "projection.command",
        json!({
            "command": "counter.reset",
            "params": { "counter_id": "a", "saved": "reset saved", "then_gate": "reset" },
        }),
    )
    .await;
    let saved = server.application().gate("reset saved");
    let _saved = saved.acquire().await.expect("the reset is saved");

    let accepted = subscribe(
        &mut socket,
        3,
        "counters.value",
        json!({ "counter_id": "a" }),
    )
    .await;
    let snapshot = next(&mut socket).await;
    server.application().open("reset");
    let response = next(&mut socket).await;
    assert_eq!(response["id"], json!(2), "{response}");
    assert_eq!(
        update(&snapshot)["snapshot"]["value"],
        response["result"]["result"]["value"],
        "the snapshot holds the reset"
    );

    // Nothing is sent between the command's response and the next request's.
    let incremented = increment(&mut socket, 4, "a").await;
    let patch = next(&mut socket).await;
    let patch = update(&patch);
    assert_eq!(patch["from_revision"], accepted["revision"]);
    assert_eq!(patch["patch"]["value"], incremented["result"]["value"]);
}

#[tokio::test]
async fn a_connection_that_falls_behind_takes_a_snapshot_of_each_subscription() {
    let (url, server) = start(1).await;
    let mut reader = connect(&url).await;
    let mut writer = connect(&url).await;
    let counter = subscribe(
        &mut reader,
        1,
        "counters.value",
        json!({ "counter_id": "a" }),
    )
    .await;
    next(&mut reader).await;
    // The reader's connection waits on this snapshot while the writer mutates.
    request(
        &mut reader,
        2,
        "projection.subscribe",
        json!({ "projection": "clock.held" }),
    )
    .await;
    for id in 1..=3 {
        increment(&mut writer, id, "a").await;
    }
    server.application().released.add_permits(8);

    // The held subscription answers, then every subscription is resent.
    let resynced = loop {
        let frame = next(&mut reader).await;
        let params = &frame["params"];
        if frame["method"] == "projection.update"
            && params["kind"] == "snapshot"
            && params["subscription_id"] == counter["subscription_id"]
        {
            break params.clone();
        }
    };
    assert_eq!(resynced["snapshot"], json!({ "value": 3 }));
    assert!(resynced["revision"].as_u64() > counter["revision"].as_u64());
}

#[tokio::test]
async fn a_refused_request_answers_with_its_error_and_envelope() {
    let (url, _) = start(8).await;
    let mut socket = connect(&url).await;

    request(
        &mut socket,
        1,
        "projection.mutate",
        json!({ "mutation": "counter.explode", "params": {} }),
    )
    .await;

    let response = next(&mut socket).await;
    assert_eq!(response["id"], json!(1));
    assert_eq!(response["error"]["code"], json!(-32602));
    let data = &response["error"]["data"];
    assert_eq!(data["code"], "unknown_mutation");
    assert_eq!(data["projection_error"]["code"], "unknown_mutation");
    assert_eq!(data["projection_error"]["operation"], "mutate");
    assert_eq!(data["projection_error"]["name"], "counter.explode");
}

#[tokio::test]
async fn an_unknown_command_answers_with_its_error_and_envelope() {
    let (url, _) = start(8).await;
    let mut socket = connect(&url).await;

    for (id, unknown) in [(1, "counter.explode"), (2, "counter.increment")] {
        request(
            &mut socket,
            id,
            "projection.command",
            json!({ "command": unknown, "params": {} }),
        )
        .await;

        let response = next(&mut socket).await;
        assert_eq!(response["id"], json!(id));
        assert_eq!(response["error"]["code"], json!(-32602));
        let data = &response["error"]["data"];
        assert_eq!(data["code"], "unknown_command");
        assert_eq!(data["projection_error"]["operation"], "command");
        assert_eq!(data["projection_error"]["name"], unknown);
    }
}

#[tokio::test]
async fn a_refusal_s_details_join_its_error_data_beneath_its_protocol_code() {
    let (url, _) = start(8).await;
    let mut socket = connect(&url).await;

    for (id, details) in [
        (1, json!({ "reason": "taken", "code": "spoofed" })),
        (2, json!(7)),
    ] {
        request(
            &mut socket,
            id,
            "projection.mutate",
            json!({ "mutation": "counter.increment", "params": { "refuse": details } }),
        )
        .await;
    }

    let object = next(&mut socket).await;
    let data = &object["error"]["data"];
    assert_eq!(object["id"], json!(1));
    assert_eq!(data["reason"], "taken");
    assert_eq!(data["code"], "conflict");
    assert_eq!(data["projection_error"]["code"], "conflict");

    let other = next(&mut socket).await;
    let data = &other["error"]["data"];
    assert_eq!(other["id"], json!(2));
    assert_eq!(data["payload"], json!(7));
    assert_eq!(data["code"], "conflict");
}

#[tokio::test]
async fn a_request_outside_the_protocol_or_not_json_rpc_is_refused() {
    let (url, _) = start(8).await;
    let mut socket = connect(&url).await;

    request(&mut socket, 1, "session.list", json!({})).await;
    assert_eq!(next(&mut socket).await["error"]["code"], json!(-32601));

    send_text(&mut socket, "not json".into()).await;
    assert_eq!(next(&mut socket).await["error"]["code"], json!(-32700));

    send(
        &mut socket,
        json!({ "jsonrpc": "1.0", "id": 2, "method": "projection.subscribe" }),
    )
    .await;
    let response = next(&mut socket).await;
    assert_eq!(response["id"], json!(2));
    assert_eq!(response["error"]["code"], json!(-32600));
}

#[tokio::test]
async fn shutting_down_answers_each_running_command_then_closes_every_connection() {
    let (url, server) = start(8).await;
    let mut caller = connect(&url).await;
    let mut other = connect(&url).await;
    reset_at_gate(&mut caller, 1, "a", "held").await;
    // The caller's connection serves its frames in order, so its command has
    // started once this answers.
    increment(&mut caller, 2, "b").await;

    let (shutting_down, waits) = begin_shutting_down_and_wait(&server).await;
    assert!(waits, "the shutdown waits for a running command");
    // A connection that answers is open.
    request(&mut other, 1, "projection.unsubscribe", json!({})).await;
    assert_eq!(
        next(&mut other).await["id"],
        json!(1),
        "a connection stays open while a command runs"
    );

    server.application().open("held");
    let response = next(&mut caller).await;
    assert_eq!(response["id"], json!(1), "{response}");
    assert_eq!(response["result"]["result"]["counter_id"], "a");
    assert!(
        closed(&mut caller).await,
        "the caller is closed after its answer"
    );
    assert!(closed(&mut other).await, "every connection is closed");
    shutting_down.await.expect("the shutdown");
}

#[tokio::test]
async fn a_command_sent_while_shutting_down_is_refused_as_interrupted() {
    let (url, server) = start(8).await;
    let mut caller = connect(&url).await;
    let mut late = connect(&url).await;
    reset_at_gate(&mut caller, 1, "a", "held").await;
    increment(&mut caller, 2, "b").await;
    let shutting_down = begin_shutting_down(&server).await;

    request(
        &mut late,
        1,
        "projection.command",
        json!({ "command": "counter.reset", "params": { "counter_id": "c" } }),
    )
    .await;
    let refused = next(&mut late).await;
    assert_eq!(refused["id"], json!(1), "{refused}");
    let envelope = &refused["error"]["data"]["projection_error"];
    assert_eq!(envelope["code"], "interrupted");
    assert_eq!(envelope["retryable"], true);
    assert_eq!(envelope["operation"], "command");
    assert_eq!(envelope["name"], "counter.reset");

    server.application().open("held");
    assert_eq!(next(&mut caller).await["id"], json!(1));
    shutting_down.await.expect("the shutdown");
}

#[tokio::test]
async fn a_command_sent_while_shutting_down_at_the_command_limit_is_refused_as_interrupted() {
    let (url, server) = start_with(8, 1).await;
    let mut caller = connect(&url).await;
    let mut late = connect(&url).await;
    reset_at_gate(&mut caller, 1, "a", "held").await;
    increment(&mut caller, 2, "b").await;
    let shutting_down = begin_shutting_down(&server).await;

    request(
        &mut late,
        1,
        "projection.command",
        json!({ "command": "counter.reset", "params": { "counter_id": "c" } }),
    )
    .await;
    let refused = next(&mut late).await;
    assert_eq!(refused["id"], json!(1), "{refused}");
    assert_eq!(
        refused["error"]["data"]["projection_error"]["code"],
        "interrupted"
    );

    server.application().open("held");
    assert_eq!(next(&mut caller).await["id"], json!(1));
    shutting_down.await.expect("the shutdown");
}

#[tokio::test]
async fn a_shutdown_whose_future_is_dropped_still_closes_every_connection() {
    let (url, server) = start(8).await;
    let mut caller = connect(&url).await;
    let mut other = connect(&url).await;
    reset_at_gate(&mut caller, 1, "a", "held").await;
    increment(&mut caller, 2, "b").await;
    let shutting_down = begin_shutting_down(&server).await;
    shutting_down.abort();
    assert!(shutting_down.await.is_err_and(|error| error.is_cancelled()));

    server.application().open("held");
    assert_eq!(next(&mut caller).await["id"], json!(1));
    assert!(closed(&mut caller).await, "the caller is closed");
    assert!(closed(&mut other).await, "every connection is closed");
    // A later shutdown resolves once the first has ended.
    server.shut_down().await;
}

#[tokio::test]
async fn a_request_whose_host_panics_is_refused_and_its_connection_serves_on() {
    let (url, _) = start(8).await;
    let mut socket = connect(&url).await;

    request(
        &mut socket,
        1,
        "projection.mutate",
        json!({ "mutation": "counter.increment", "params": { "counter_id": "a", "panic": true } }),
    )
    .await;
    let refused = next(&mut socket).await;
    assert_eq!(refused["id"], json!(1), "{refused}");
    let data = &refused["error"]["data"];
    assert_eq!(data["code"], "internal_error");
    assert_eq!(data["projection_error"]["operation"], "mutate");
    assert_eq!(data["projection_error"]["name"], "counter.increment");

    let served = increment(&mut socket, 2, "a").await;
    assert_eq!(served["result"]["counter_id"], "a");
}

fn operator() -> Caller {
    Caller::new(Principal::new("operator", ActorKind::Service), None)
}

/// A connection subscribed to counter `counter`, once its snapshot has
/// arrived.
async fn following(url: &Endpoint, counter: &str) -> Socket {
    let mut socket = connect(url).await;
    subscribe(
        &mut socket,
        1,
        "counters.value",
        json!({ "counter_id": counter }),
    )
    .await;
    next(&mut socket).await;
    socket
}

#[tokio::test]
async fn a_mutation_the_server_makes_as_a_principal_patches_every_connection() {
    let (url, server) = start(8).await;
    let mut first = following(&url, "a").await;
    let mut second = following(&url, "a").await;

    let made = server
        .mutate(
            &operator(),
            "counter.increment",
            json!({ "counter_id": "a" }),
            |result| serde_json::to_value(result),
        )
        .await
        .expect("the mutation");

    assert_eq!(made.result["by"], "operator");
    assert_eq!(made.result["value"], 1);
    for socket in [&mut first, &mut second] {
        let patch = next(socket).await;
        assert_eq!(update(&patch)["patch"], json!({ "value": 1 }));
    }
}

#[tokio::test]
async fn a_mutation_the_server_makes_is_refused_as_a_connections_would_be() {
    let (url, server) = start(8).await;
    let mut socket = following(&url, "a").await;

    let unknown = server
        .mutate(&operator(), "counter.unknown", json!({}), |result| {
            serde_json::to_value(result)
        })
        .await
        .expect_err("an unknown mutation");
    let refused = server
        .mutate(
            &operator(),
            "counter.increment",
            json!({ "counter_id": "a", "refuse": { "reason": "held" } }),
            |result| serde_json::to_value(result),
        )
        .await
        .expect_err("a mutation its host refuses");
    let panicked = server
        .mutate(
            &operator(),
            "counter.increment",
            json!({ "counter_id": "a", "panic": true }),
            |result| serde_json::to_value(result),
        )
        .await
        .expect_err("a mutation whose host panics");

    assert_eq!(
        unknown.describe().code,
        ProjectionErrorCode::UnknownMutation
    );
    assert_eq!(refused.describe().code, ProjectionErrorCode::Conflict);
    assert_eq!(
        refused.describe().details,
        Some(json!({ "reason": "held" }))
    );
    assert_eq!(panicked.describe().code, ProjectionErrorCode::InternalError);
    assert!(
        quiet(&mut socket, 2).await,
        "no refused mutation is published"
    );
}

#[tokio::test]
async fn a_command_the_server_runs_as_a_principal_patches_every_connection() {
    let (url, server) = start(8).await;
    let mut socket = following(&url, "a").await;
    increment(&mut connect(&url).await, 1, "a").await;
    next(&mut socket).await;

    let ran = server
        .command(
            &operator(),
            "counter.reset",
            json!({ "counter_id": "a" }),
            |result| serde_json::to_value(result),
        )
        .await
        .expect("the command");

    assert_eq!(ran.result["by"], "operator");
    assert_eq!(ran.result["value"], 0);
    let patch = next(&mut socket).await;
    assert_eq!(update(&patch)["patch"], json!({ "value": 0 }));
}

#[tokio::test]
async fn a_command_the_server_runs_counts_against_its_limit() {
    let (url, server) = start_with(8, 1).await;
    let mut socket = connect(&url).await;
    reset_at_gate(&mut socket, 1, "a", "held").await;
    // The connection serves its frames in order, so its command has started
    // once this answers.
    increment(&mut socket, 2, "b").await;

    let refused = server
        .command(
            &operator(),
            "counter.reset",
            json!({ "counter_id": "c" }),
            |result| serde_json::to_value(result),
        )
        .await
        .expect_err("a command beyond the limit");

    assert_eq!(refused.describe().code, ProjectionErrorCode::RateLimit);
    server.application().open("held");
    assert_eq!(next(&mut socket).await["id"], json!(1));
    server
        .command(
            &operator(),
            "counter.reset",
            json!({ "counter_id": "c" }),
            |result| serde_json::to_value(result),
        )
        .await
        .expect("a command once the other has finished");
}

#[tokio::test]
async fn a_command_the_server_runs_while_shutting_down_is_refused_as_interrupted() {
    let (_, server) = start(8).await;
    let shutting_down = begin_shutting_down(&server).await;

    let refused = server
        .command(
            &operator(),
            "counter.reset",
            json!({ "counter_id": "a" }),
            |result| serde_json::to_value(result),
        )
        .await
        .expect_err("a command during shutdown");

    assert_eq!(refused.describe().code, ProjectionErrorCode::Interrupted);
    shutting_down.await.expect("the shutdown");
}

#[tokio::test]
async fn a_command_the_server_runs_runs_on_when_its_caller_goes_away() {
    let (url, server) = start(8).await;
    let mut socket = following(&url, "a").await;
    increment(&mut connect(&url).await, 1, "a").await;
    next(&mut socket).await;
    {
        let caller = operator();
        let call = server.command(
            &caller,
            "counter.reset",
            json!({ "counter_id": "a", "gate": "held" }),
            |result| serde_json::to_value(result),
        );
        tokio::pin!(call);
        // The first poll starts the command, which then waits at its gate.
        tokio::select! {
            biased;
            _ = &mut call => panic!("the command waits at its gate"),
            () = std::future::ready(()) => {}
        }
    }
    server.application().open("held");

    let patch = next(&mut socket).await;
    assert_eq!(update(&patch)["patch"], json!({ "value": 0 }));
}
