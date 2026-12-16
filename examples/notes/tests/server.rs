//! Two clients editing one note through the notes server.

use std::collections::VecDeque;
use std::convert::Infallible;
use std::sync::Arc;
use std::time::Duration;

use clerkenwell_axum::ProjectionServer;
use clerkenwell_doc::CollaborationReplica;
use clerkenwell_events::{ActorKind, Principal};
use clerkenwell_example_notes::server::{
    writer_named_in, NotesServer, COMMAND_LIMIT, PUBLICATION_WINDOW,
};
use clerkenwell_example_notes::NOTE;
use clerkenwell_store::CollaborationDocumentId;
use futures_channel::mpsc;
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

enum Socket {
    WebSocket(Box<WebSocketStream<MaybeTlsStream<TcpStream>>>),
    Ipc {
        send: mpsc::Sender<String>,
        receive: mpsc::Receiver<String>,
    },
}

impl Socket {
    async fn send(&mut self, text: String) {
        match self {
            Self::WebSocket(socket) => socket.send(Message::Text(text.into())).await.expect("send"),
            Self::Ipc { send, .. } => send.send(text).await.expect("send"),
        }
    }

    async fn read(&mut self) -> Option<String> {
        match self {
            Self::WebSocket(socket) => match socket
                .next()
                .await
                .expect("a frame before EOF")
                .expect("a frame")
            {
                Message::Text(text) => Some(text.to_string()),
                Message::Close(_) => None,
                other => panic!("unexpected frame {other:?}"),
            },
            Self::Ipc { receive, .. } => receive.next().await,
        }
    }
}

/// A client of the server, numbering its requests and keeping a replica of
/// the note it subscribes to in step with every update it is sent.
struct Client {
    socket: Socket,
    requests: u64,
    held: Option<Held>,
    /// The frames of a message the client has read and has yet to take.
    pending: VecDeque<Value>,
}

/// The accepted note a client holds.
struct Held {
    replica: CollaborationReplica,
    frontier: String,
}

impl Client {
    /// A client connected as the writer `writer`.
    async fn connect(url: &str, writer: &str) -> Self {
        Self {
            socket: Socket::WebSocket(Box::new(
                tokio_tungstenite::connect_async(format!("{url}?writer={writer}"))
                    .await
                    .expect("a connection")
                    .0,
            )),
            requests: 0,
            held: None,
            pending: VecDeque::new(),
        }
    }

    fn ipc(server: Arc<ProjectionServer<NotesServer>>, writer: &str) -> Self {
        let (send, incoming) = mpsc::channel(8);
        let (outgoing, receive) = mpsc::channel(8);
        let principal = Principal::new(writer, ActorKind::Human);
        tokio::spawn(
            server
                .try_serve_frames(incoming.map(Ok::<_, Infallible>), outgoing, principal)
                .expect("an admitted session"),
        );
        Self {
            socket: Socket::Ipc { send, receive },
            requests: 0,
            held: None,
            pending: VecDeque::new(),
        }
    }

    /// The next frame, after taking the update it carries. The frames of a
    /// batch the server sent as one message are taken in turn.
    async fn frame(&mut self) -> Value {
        if self.pending.is_empty() {
            let text = tokio::time::timeout(Duration::from_secs(5), self.socket.read())
                .await
                .expect("a message in time")
                .expect("an open connection");
            match serde_json::from_str(&text).expect("a JSON message") {
                Value::Array(frames) => self.pending.extend(frames),
                frame => self.pending.push_back(frame),
            }
        }
        let frame = self.pending.pop_front().expect("a frame");
        let update = &frame["params"];
        match update["kind"].as_str() {
            Some("snapshot") if update["snapshot"]["projection"] == "notes.authoringState" => {
                let state = &update["snapshot"]["value"];
                self.held = Some(Held {
                    replica: replica(state),
                    frontier: frontier(state),
                });
            }
            Some("patch") if update["patch"]["projection"] == "notes.authoringState" => {
                let patch = &update["patch"]["value"];
                match patch["kind"].as_str() {
                    Some("replace") => {
                        let held = self.held.as_mut().expect("a patch follows a snapshot");
                        held.replica
                            .adopt_versioned_update_base64(
                                NOTE.schema_version,
                                patch["state"]["update_base64"].as_str().expect("an update"),
                            )
                            .expect("the accepted operations");
                        held.frontier = frontier(&patch["state"]);
                    }
                    _ => self.held = None,
                }
            }
            _ => {}
        }
        frame
    }

    /// Takes updates until the client holds the note at `frontier`, and
    /// returns the note.
    async fn holding(&mut self, frontier: &str) -> Value {
        loop {
            if let Some(held) = &self.held {
                if held.frontier == frontier {
                    return document(&held.replica);
                }
            }
            self.frame().await;
        }
    }

    /// The response to a request, taking the updates that arrive first.
    async fn call(&mut self, method: &str, params: Value) -> Value {
        self.requests += 1;
        let id = self.requests;
        let request = json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
        self.socket.send(request.to_string()).await;
        loop {
            let frame = self.frame().await;
            if frame["id"] == json!(id) {
                return frame;
            }
        }
    }

    async fn mutate(&mut self, mutation: &str, params: Value) -> Value {
        self.call(
            "projection.mutate",
            json!({ "mutation": mutation, "params": params }),
        )
        .await
    }

    /// Subscribes to a note's authoring state and returns the state its
    /// snapshot delivers.
    async fn subscribe(&mut self, note_id: &str) -> Value {
        let response = self
            .call(
                "projection.subscribe",
                json!({ "projection": "notes.authoringState", "params": { "note_id": note_id } }),
            )
            .await;
        let subscription_id = response["result"]["subscription_id"].clone();
        loop {
            let frame = self.frame().await;
            let update = &frame["params"];
            if update["subscription_id"] == subscription_id && update["kind"] == "snapshot" {
                return update["snapshot"]["value"].clone();
            }
        }
    }
}

/// The address of a new notes server, and the server.
async fn start() -> (String, Arc<ProjectionServer<NotesServer>>) {
    let server = ProjectionServer::new(
        NotesServer::new(
            clerkenwell_store::WallClock::new(|| std::time::UNIX_EPOCH),
            clerkenwell_session::MonotonicClock::new(|| std::time::Duration::ZERO),
        ),
        PUBLICATION_WINDOW,
        COMMAND_LIMIT,
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("a listener");
    let address = listener.local_addr().expect("an address");
    let router = server.clone().router("/projections", writer_named_in);
    tokio::spawn(async move { axum::serve(listener, router).await.expect("serve") });
    (format!("ws://{address}/projections"), server)
}

/// A replica of the note an authoring state delivers.
fn replica(state: &Value) -> CollaborationReplica {
    CollaborationReplica::from_versioned_update_base64(
        NOTE,
        NOTE.schema_version,
        state["update_base64"].as_str().expect("an update"),
    )
    .expect("a replica")
}

fn frontier(state: &Value) -> String {
    state["accepted_frontier_base64"]
        .as_str()
        .expect("a frontier")
        .to_owned()
}

/// The note a replica holds.
fn document(replica: &CollaborationReplica) -> Value {
    replica.materialized_document("client").expect("a note")
}

/// An incremental import under the peer allocated by the authoring state.
fn prepare_edit(
    note_id: &str,
    state: &Value,
    operation_id: &str,
    change: impl FnOnce(&mut Value),
) -> (CollaborationReplica, Value) {
    let mut replica = replica(state);
    let block = &state["peer_block"];
    replica
        .set_peer(
            block["base"]
                .as_str()
                .and_then(|base| base.parse().ok())
                .expect("a block's first peer"),
        )
        .expect("an allocated peer");
    let mut note = document(&replica);
    change(&mut note);
    replica.replace_document(&note).expect("an edit");
    let base = frontier(state);
    let params = json!({
        "note_id": note_id,
        "operation_id": operation_id,
        "collaboration_schema_version": state["schema_version"],
        "fence": {"kind": "frontier"},
        "exchange_mode": "incremental",
        "base_frontier_base64": base,
        "update_base64": replica.export_incremental_update_base64(&base).expect("an update"),
        "peer_nonces": [block["nonce"]],
    });
    (replica, params)
}

async fn edit(
    client: &mut Client,
    note_id: &str,
    state: &Value,
    operation_id: &str,
    change: impl FnOnce(&mut Value),
) -> (CollaborationReplica, Value) {
    let (replica, params) = prepare_edit(note_id, state, operation_id, change);
    (replica, client.mutate("note.importUpdate", params).await)
}

/// The frontier an accepted edit leaves the note at.
fn accepted(response: &Value) -> String {
    frontier(&response["result"]["result"]["value"])
}

async fn create(client: &mut Client, title: &str) -> String {
    let created = client
        .mutate("note.create", json!({ "title": title }))
        .await;
    created["result"]["result"]["value"]["note_id"]
        .as_str()
        .expect("a note id")
        .to_owned()
}

#[tokio::test]
async fn an_edit_one_client_sends_reaches_another_clients_subscription() {
    let (url, _) = start().await;
    let mut ada = Client::connect(&url, "ada").await;
    let mut grace = Client::connect(&url, "grace").await;
    let note_id = create(&mut ada, "Launch plan").await;
    ada.subscribe(&note_id).await;
    let state = grace.subscribe(&note_id).await;

    let (edited, response) = edit(&mut grace, &note_id, &state, "grace-body", |note| {
        note["body"] = json!("Ship on Friday.");
    })
    .await;
    assert!(response.get("error").is_none(), "{response}");

    let delivered = ada.holding(&accepted(&response)).await;
    assert_eq!(delivered["body"], document(&edited)["body"]);
}

#[tokio::test]
async fn a_websocket_subscriber_receives_exactly_one_update_for_an_ipc_document_edit() {
    let (url, server) = start().await;
    let mut writer = Client::ipc(server.clone(), "grace");
    let mut reader = Client::connect(&url, "ada").await;
    let note_id = create(&mut writer, "Launch plan").await;
    let state = writer.subscribe(&note_id).await;
    reader.subscribe(&note_id).await;

    let (_, response) = edit(&mut writer, &note_id, &state, "body-edit", |note| {
        note["body"] = json!("Ship on Friday.");
    })
    .await;
    let accepted = accepted(&response);
    // Shutdown publishes the close after the accepted edit. Any duplicate
    // publication must reach this reader before the close frame.
    tokio::time::timeout(Duration::from_secs(5), server.shut_down())
        .await
        .expect("shutdown");
    let patch = reader.frame().await;
    assert_eq!(patch["method"], "projection.update");
    assert_eq!(patch["params"]["kind"], "patch");
    let held = reader.held.as_ref().expect("the patched note");
    assert_eq!(held.frontier, accepted);
    assert_eq!(document(&held.replica)["body"], "Ship on Friday.");
    assert_eq!(
        reader.socket.read().await,
        None,
        "the next frame must close the WebSocket"
    );
}

#[tokio::test]
async fn a_refused_status_carries_what_its_writer_lacks_to_rebase() {
    let (url, _) = start().await;
    let mut ada = Client::connect(&url, "ada").await;
    let mut grace = Client::connect(&url, "grace").await;
    let note_id = create(&mut ada, "Launch plan").await;
    let ada_state = ada.subscribe(&note_id).await;
    let grace_state = grace.subscribe(&note_id).await;
    let (_, response) = edit(&mut ada, &note_id, &ada_state, "ada-status", |note| {
        note["status"] = json!("review");
    })
    .await;
    assert!(response.get("error").is_none(), "{response}");

    let (mut refused, response) =
        edit(&mut grace, &note_id, &grace_state, "grace-status", |note| {
            note["status"] = json!("published");
        })
        .await;

    let error = &response["error"];
    assert_eq!(
        error["data"]["projection_error"]["code"], "conflict",
        "{response}"
    );
    assert_eq!(error["data"]["projection_error"]["operation"], "mutate");
    refused
        .adopt_versioned_update_base64(
            NOTE.schema_version,
            error["data"]["missing_update_base64"]
                .as_str()
                .expect("what the writer lacks"),
        )
        .expect("take what the writer lacks");
    // The refused operations stay under the block they were written under.
    let rebased_state = json!({
        "schema_version": grace_state["schema_version"],
        "accepted_frontier_base64": error["data"]["accepted_frontier_base64"],
        "update_base64": refused.export_update_base64().expect("the rebased replica"),
        "peer_block": grace_state["peer_block"],
    });
    let (rebased, response) = edit(
        &mut grace,
        &note_id,
        &rebased_state,
        "grace-status-rebased",
        |_| {},
    )
    .await;
    assert!(response.get("error").is_none(), "{response}");
    let delivered = grace.holding(&accepted(&response)).await;
    assert_eq!(delivered["status"], document(&rebased)["status"]);
}

#[tokio::test]
async fn a_note_a_writer_creates_is_attributed_to_that_writer() {
    let (url, server) = start().await;
    let mut ada = Client::connect(&url, "ada").await;

    let note_id = create(&mut ada, "Launch plan").await;

    let attribution = server
        .application()
        .service()
        .attribution(&CollaborationDocumentId::new(NOTE.name, &note_id))
        .expect("attribution")
        .expect("the note");
    let ada = Principal::new("ada", ActorKind::Human);
    assert!(!attribution.operations.is_empty() && !attribution.peers.is_empty());
    assert!(
        attribution
            .operations
            .iter()
            .all(|operation| operation.actor == ada),
        "{attribution:?}"
    );
    assert!(attribution
        .peers
        .values()
        .all(|principal| *principal == ada));
}

#[tokio::test]
async fn a_connection_naming_no_writer_is_refused() {
    let (url, _) = start().await;

    match tokio_tungstenite::connect_async(url.as_str()).await {
        Err(tokio_tungstenite::tungstenite::Error::Http(response)) => {
            assert_eq!(response.status(), 401)
        }
        Err(error) => panic!("expected an unauthorised response, got {error}"),
        Ok(_) => panic!("a connection naming no writer was served"),
    }
}

#[tokio::test]
async fn a_generated_import_checks_the_writers_version_and_etag_and_acknowledges_retries() {
    let server = ProjectionServer::new(
        NotesServer::new(
            clerkenwell_store::WallClock::new(|| std::time::UNIX_EPOCH),
            clerkenwell_session::MonotonicClock::new(|| std::time::Duration::ZERO),
        ),
        PUBLICATION_WINDOW,
        COMMAND_LIMIT,
    );
    let mut writer = Client::ipc(server.clone(), "grace");
    let mut other = Client::ipc(server, "ada");
    let id = create(&mut writer, "Launch plan").await;
    let state = writer.subscribe(&id).await;
    let other_state = other.subscribe(&id).await;
    let (_, mut params) = prepare_edit(&id, &state, "edit-notes", |doc| {
        doc["body"] = json!("Ready")
    });
    params["fence"] = json!({"kind":"etag","expected_etag":state["etag"]});
    let (_, mut competing) = prepare_edit(&id, &other_state, "late-edit", |doc| {
        doc["body"] = json!("Other edit")
    });
    competing["fence"] = params["fence"].clone();

    let mut wrong = params.clone();
    wrong["collaboration_schema_version"] = json!(state["schema_version"].as_u64().unwrap() + 1);
    let refusal = writer.mutate("note.importUpdate", wrong.clone()).await;
    assert_eq!(
        refusal["error"]["data"]["actual"], wrong["collaboration_schema_version"],
        "{refusal}"
    );
    assert_eq!(
        refusal["error"]["data"]["expected"],
        state["schema_version"]
    );
    for fence in [json!({"kind":"frontier"}), params["fence"].clone()] {
        let mut unbased = params.clone();
        unbased["fence"] = fence;
        unbased
            .as_object_mut()
            .unwrap()
            .remove("base_frontier_base64");
        let reply = writer.mutate("note.importUpdate", unbased).await;
        assert_eq!(reply["error"]["data"]["code"], "invalid_params", "{reply}");
    }
    let first = writer.mutate("note.importUpdate", params.clone()).await;
    let ack = &first["result"]["result"]["value"];
    assert_eq!(ack["duplicate"], false, "{first}");
    assert_eq!(ack["operation_id"], params["operation_id"]);
    assert_eq!(ack["collaboration_schema_version"], state["schema_version"]);
    assert_ne!(ack["etag"], state["etag"]);
    let retry = writer.mutate("note.importUpdate", params).await;
    let duplicate = &retry["result"]["result"]["value"];
    assert_eq!(duplicate["duplicate"], true, "{retry}");
    assert_eq!(duplicate["operation_id"], ack["operation_id"]);
    assert_eq!(
        duplicate["collaboration_schema_version"],
        ack["collaboration_schema_version"]
    );
    assert_eq!(duplicate["etag"], ack["etag"]);

    let refusal = other.mutate("note.importUpdate", competing).await;
    assert_eq!(
        refusal["error"]["data"]["conflict_kind"], "collaboration_revision",
        "{refusal}"
    );
    assert_eq!(refusal["error"]["data"]["expected_etag"], state["etag"]);
    assert_eq!(refusal["error"]["data"]["current_etag"], ack["etag"]);
}

#[tokio::test]
async fn a_generated_frontier_import_can_bootstrap_without_a_base_frontier() {
    let server = ProjectionServer::new(
        NotesServer::new(
            clerkenwell_store::WallClock::new(|| std::time::UNIX_EPOCH),
            clerkenwell_session::MonotonicClock::new(|| std::time::Duration::ZERO),
        ),
        PUBLICATION_WINDOW,
        COMMAND_LIMIT,
    );
    let id = CollaborationDocumentId::new(NOTE.name, "new-note");
    let actor = Principal::new("grace", ActorKind::Human);
    let block = server.application().service().allocate_peers(&actor, &id);
    let seed = json!({"title":"Draft","body":"","status":"draft"});
    let replica = CollaborationReplica::from_document(NOTE, &seed, block.base).unwrap();
    let params = json!({
        "note_id": id.resource_id,
        "operation_id": "create-note",
        "exchange_mode":"bootstrap",
        "collaboration_schema_version": NOTE.schema_version,
        "fence":{"kind":"frontier"},
        "update_base64":replica.export_update_base64().unwrap(),
        "peer_nonces":[block.nonce],
    });
    let mut client = Client::ipc(server, &actor.id);
    for malformed in [
        Value::Null,
        json!({"kind":"etag"}),
        json!({"kind":"frontier","expected_etag":"ignored"}),
    ] {
        let mut invalid = params.clone();
        invalid["fence"] = malformed;
        let reply = client.mutate("note.importUpdate", invalid).await;
        assert_eq!(reply["error"]["data"]["code"], "invalid_params", "{reply}");
    }
    let mut fenced_creation = params.clone();
    fenced_creation["fence"] = json!({"kind":"etag","expected_etag":"previous-document"});
    let reply = client.mutate("note.importUpdate", fenced_creation).await;
    assert_eq!(reply["error"]["data"]["code"], "invalid_params", "{reply}");
    for required in ["fence", "collaboration_schema_version"] {
        let mut invalid = params.clone();
        invalid.as_object_mut().unwrap().remove(required);
        let reply = client.mutate("note.importUpdate", invalid).await;
        assert_eq!(reply["error"]["data"]["code"], "invalid_params", "{reply}");
    }
    let reply = client.mutate("note.importUpdate", params.clone()).await;
    let ack = &reply["result"]["result"]["value"];
    assert_eq!(ack["operation_id"], params["operation_id"], "{reply}");
    assert_eq!(
        ack["collaboration_schema_version"],
        params["collaboration_schema_version"]
    );
    assert_eq!(ack["duplicate"], false);
    assert_eq!(client.subscribe(&id.resource_id).await["etag"], ack["etag"]);
}

#[tokio::test]
async fn the_note_list_delivers_committed_edits_and_resumes_from_its_last_patch() {
    let (url, server) = start().await;
    let mut writer = Client::ipc(server, "ada");
    let id = create(&mut writer, "Outline").await;
    let state = writer.subscribe(&id).await;
    let mut reader = Client::connect(&url, "grace").await;
    let subscribe = json!({"projection":"notes.list"});
    let accepted = reader.call("projection.subscribe", subscribe.clone()).await;
    assert!(accepted["result"]["subscription_id"].is_u64(), "{accepted}");
    let sub = &accepted["result"]["subscription_id"];
    let initial = reader.frame().await;
    let initial = &initial["params"];
    assert_eq!(initial["subscription_id"], *sub);
    assert_eq!(
        initial["snapshot"],
        json!({"projection":"notes.list","value":{
            "notes":[{"note_id":id,"title":"Outline","status":"draft"}]
        }})
    );
    let (_, reply) = edit(&mut writer, &id, &state, "retitle", |note| {
        note["title"] = json!("Review draft");
        note["status"] = json!("review");
    })
    .await;
    assert!(reply.get("error").is_none(), "{reply}");
    let updated = reader.frame().await;
    let updated = &updated["params"];
    assert_eq!(updated["subscription_id"], *sub);
    assert_eq!(updated["from_revision"], initial["revision"]);
    assert_eq!(
        updated["patch"],
        json!({"projection":"notes.list","value":{
            "kind":"reset","notes":[{"note_id":id,"title":"Review draft","status":"review"}]
        }})
    );
    assert!(updated["held"].is_string());
    assert_ne!(updated["held"], initial["held"]);
    drop(reader);

    let resume = json!({"projection":"notes.list","held":updated["held"]});
    let mut reader = Client::connect(&url, "grace").await;
    let resumed = reader.call("projection.subscribe", resume.clone()).await;
    assert_eq!(resumed["result"]["up_to_date"], true, "{resumed}");
    let subscription = json!({"subscription_id":resumed["result"]["subscription_id"]});
    let resync = reader.call("projection.resync", subscription.clone()).await;
    let refreshed = reader.frame().await;
    assert_eq!(
        refreshed["params"]["revision"],
        resync["result"]["revision"]
    );
    assert_eq!(
        refreshed["params"]["snapshot"]["value"]["notes"],
        updated["patch"]["value"]["notes"]
    );
    assert_eq!(refreshed["params"]["held"], updated["held"]);
    let removed = reader.call("projection.unsubscribe", subscription).await;
    assert_eq!(removed["result"]["removed"], true);
    drop(reader);

    let another = create(&mut writer, "Second note").await;
    let mut reader = Client::connect(&url, "grace").await;
    let stale = reader.call("projection.subscribe", resume).await;
    assert_ne!(stale["result"]["up_to_date"], true);
    let current = reader.frame().await;
    assert_eq!(
        current["params"]["snapshot"]["value"]["notes"],
        json!([
            {"note_id":id,"title":"Review draft","status":"review"},
            {"note_id":another,"title":"Second note","status":"draft"}
        ])
    );
    assert_ne!(current["params"]["held"], updated["held"]);
}

#[tokio::test]
async fn the_note_list_follows_store_changes_and_deletions() {
    let (url, server) = start().await;
    let mut writer = Client::ipc(server.clone(), "ada");
    let id = create(&mut writer, "Outline").await;
    let mut reader = Client::connect(&url, "grace").await;
    let reply = reader
        .call("projection.subscribe", json!({"projection":"notes.list"}))
        .await;
    let initial = reader.frame().await;
    let service = server.application().service();
    let document = CollaborationDocumentId::new(NOTE.name, &id);
    let change = |operation: &str, field: &str, value: &str| {
        let read = service.read_document(NOTE, &document).unwrap().unwrap();
        let mut edited = read.document;
        edited[field] = json!(value);
        service
            .edit(
                NOTE,
                clerkenwell_store::CollaborationDocumentEdit {
                    document: document.clone(),
                    operation_id: operation.into(),
                    edited,
                    etag: read.summary.etag,
                    actor: Principal::new("ada", ActorKind::Human),
                    intent: None,
                },
                |_| Ok::<(), clerkenwell_store::StoreError>(()),
            )
            .unwrap();
    };
    change("body-edit", "body", "Private draft text");
    change("status-edit", "status", "review");
    let refreshed = reader.frame().await;
    assert_eq!(
        refreshed["params"]["subscription_id"],
        reply["result"]["subscription_id"]
    );
    assert_eq!(
        refreshed["params"]["from_revision"],
        initial["params"]["revision"]
    );
    assert_eq!(
        refreshed["params"]["patch"]["value"]["notes"],
        json!([
            {"note_id":id,"title":"Outline","status":"review"}
        ])
    );
    let deleted = writer
        .call(
            "projection.command",
            json!({
                "command":"note.delete","params":{"note_id":id}
            }),
        )
        .await;
    assert_eq!(
        deleted["result"]["result"]["value"]["deleted"], true,
        "{deleted}"
    );
    let after = reader.frame().await;
    assert_eq!(after["params"]["patch"]["value"]["notes"], json!([]));
}

#[tokio::test]
async fn reviewing_a_proposed_title_updates_the_note_list_and_document_history() {
    let (url, _) = start().await;
    let mut writer = Client::connect(&url, "ada").await;
    let mut reviewer = Client::connect(&url, "grace").await;
    let mut reviews = Client::connect(&url, "jo").await;
    let mut history = Client::connect(&url, "lee").await;
    let id = create(&mut writer, "Outline").await;
    let target = json!({"entity":"Note", "id":id});
    let watched = history.call("document.watch", target.clone()).await;
    assert!(watched["result"]["cursor"].is_object(), "{watched}");
    let review_watch = reviews
        .call("document.proposals.watch", target.clone())
        .await;
    assert_eq!(review_watch["result"]["proposals"], json!([]));
    let mut reader = Client::connect(&url, "pat").await;
    reader
        .call("projection.subscribe", json!({"projection":"notes.list"}))
        .await;
    reader.frame().await;

    let state = writer.subscribe(&id).await;
    let mut edited = document(&replica(&state));
    for (decision, title) in [
        ("withdraw", "First idea"),
        ("reject", "Second idea"),
        ("accept", "Agreed title"),
    ] {
        edited["title"] = json!(title);
        let mut draft = target.clone();
        draft["draft"] = json!({"base_frontier_base64":frontier(&state),"edited":edited});
        let proposed = writer.call("document.propose", draft).await;
        let record = &proposed["result"];
        assert_eq!(record["status"]["state"], "open", "{proposed}");
        let announced = reviews.frame().await;
        assert_eq!(announced["method"], "document.proposals.update");
        assert!(announced["params"]["proposals"]
            .as_array()
            .unwrap()
            .contains(record));
        let mut request = target.clone();
        request["proposal_id"] = record["id"].clone();
        let found = writer.call("document.proposal", request.clone()).await;
        assert_eq!(found["result"], *record);
        let reply = match decision {
            "withdraw" => writer.call("document.withdraw", request).await,
            "reject" => {
                request["reason"] = json!("Try a shorter title");
                reviewer.call("document.reject", request).await
            }
            _ => reviewer.call("document.accept", request).await,
        };
        let decided = &reply["result"];
        assert_eq!(decided["id"], record["id"], "{reply}");
        let update = reviews.frame().await;
        assert!(update["params"]["proposals"]
            .as_array()
            .unwrap()
            .contains(decided));
    }
    let records = writer.call("document.proposals", target).await;
    let mut decisions: Vec<_> = records["result"]
        .as_array()
        .unwrap()
        .iter()
        .map(|record| record["status"]["state"].as_str().unwrap())
        .collect();
    decisions.sort_unstable();
    assert_eq!(decisions, ["accepted", "rejected", "withdrawn"]);
    let change = history.frame().await;
    assert_eq!(change["method"], "document.change");
    assert_eq!(change["params"]["event"]["actorid"], "ada");
    assert_eq!(
        change["params"]["event"]["data"]["accepted_by"]["id"],
        "grace"
    );
    for (client, watch) in [(&mut reviews, review_watch), (&mut history, watched)] {
        let params = json!({"subscription_id":watch["result"]["subscription_id"]});
        assert_eq!(
            client.call("document.unwatch", params.clone()).await["result"],
            params
        );
    }
    assert_eq!(
        reader.frame().await["params"]["patch"]["value"]["notes"][0]["title"],
        "Agreed title"
    );
}
