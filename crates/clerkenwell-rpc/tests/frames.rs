//! The projection protocol over a pair of in-memory text channels.
use std::collections::VecDeque;
use std::convert::Infallible;
use std::sync::Arc;
use std::time::Duration;

use clerkenwell_events::{ActorKind, Principal};
use clerkenwell_rpc::{ProjectionServer, ServerStopping};
use clerkenwell_session::{Caller, ConnectionId};
use futures_channel::mpsc;
use futures_util::{SinkExt, StreamExt};

#[path = "support/protocol.rs"]
mod protocol;
use protocol::{begin_shutting_down, closed, connect, reset_at_gate, start, Counters};

type Endpoint = Arc<ProjectionServer<Counters>>;
/// A client's channels, and the frames of a message it has read that the
/// test has yet to take.
struct Socket {
    send: mpsc::Sender<String>,
    receive: mpsc::Receiver<String>,
    pending: VecDeque<String>,
}

async fn listen(server: &Endpoint) -> Endpoint {
    Arc::clone(server)
}

async fn connect_as(server: &Endpoint, id: &str) -> Socket {
    let (send, incoming) = mpsc::channel(16);
    let (outgoing, receive) = mpsc::channel(16);
    let principal = Principal::new(id, ActorKind::Human);
    let driver = server.admit().expect("an admission").serve(
        incoming.map(Ok::<_, Infallible>),
        outgoing,
        principal,
    );
    tokio::spawn(driver);
    Socket {
        send,
        receive,
        pending: VecDeque::new(),
    }
}

async fn send_text(socket: &mut Socket, text: String) {
    socket.send.send(text).await.expect("send");
}

async fn read_message(socket: &mut Socket) -> Option<String> {
    socket.receive.next().await
}

async fn disconnect(mut socket: Socket) {
    socket.send.close().await.expect("close");
}

#[tokio::test(start_paused = true)]
async fn shutdown_counts_an_unpolled_driver_and_refuses_new_sessions() {
    let (_, server) = start(8).await;
    let admit = || {
        server.admit().map(|admission| {
            admission.serve(
                futures_util::stream::pending::<Result<String, Infallible>>(),
                futures_util::sink::drain(),
                Principal::new("writer", ActorKind::Human),
            )
        })
    };
    let driver = admit().expect("admitted");
    let shutdown = begin_shutting_down(&server).await;
    assert!(matches!(admit(), Err(ServerStopping)));
    assert!(!shutdown.is_finished());
    drop(driver);
    tokio::time::timeout(Duration::from_secs(5), shutdown)
        .await
        .expect("shutdown after drop")
        .expect("shutdown");
}

#[tokio::test(start_paused = true)]
async fn shutdown_waits_for_an_admission_until_it_is_dropped() {
    let (_, server) = start(8).await;
    let admission = server.admit().expect("admitted");
    let shutdown = begin_shutting_down(&server).await;
    assert!(matches!(server.admit(), Err(ServerStopping)));
    assert!(!shutdown.is_finished());
    drop(admission);
    tokio::time::timeout(Duration::from_secs(5), shutdown)
        .await
        .expect("shutdown after drop")
        .expect("shutdown");
}

#[tokio::test(start_paused = true)]
async fn a_failed_input_or_output_ends_the_session() {
    let (_, server) = start(8).await;
    let (mut input, requests) = mpsc::channel::<Result<String, ()>>(1);
    let (output, responses) = mpsc::channel(1);
    let principal = Principal::new("writer", ActorKind::Human);
    let run = server
        .admit()
        .expect("admitted")
        .serve(requests, output, principal.clone());
    input.send(Err(())).await.expect("input error");
    tokio::time::timeout(Duration::from_secs(5), run)
        .await
        .expect("input error ends the session");
    drop(responses);

    let (mut input, requests) = mpsc::channel::<Result<String, Infallible>>(1);
    let (output, responses) = mpsc::channel(1);
    let run = server
        .admit()
        .expect("admitted")
        .serve(requests, output, principal);
    drop(responses);
    input.send(Ok("invalid".into())).await.expect("request");
    tokio::time::timeout(Duration::from_secs(5), run)
        .await
        .expect("output error ends the session");
}

// A session that ends while a command it started runs is reported to the
// host once the command has run. The test sends the command, which waits at a
// gate, closes the client's input after it, waits for the server to close the
// session's output, and only then opens the gate.
#[tokio::test(start_paused = true)]
async fn the_host_hears_a_session_ended_once_its_running_command_has_run() {
    let (url, server) = start(8).await;
    let counters = server.application();
    let mut socket = connect(&url).await;
    reset_at_gate(&mut socket, 1, "a", "held").await;
    socket.send.close().await.expect("close");
    assert!(closed(&mut socket).await);
    assert!(counters.ended().is_empty());

    counters.open("held");
    counters.connection_ended().await;
    assert_eq!(
        counters.ended(),
        [counters.callers()[0].expect("a connection")]
    );
}

// A command the application runs for a caller reaches the host with the
// caller's connection.
#[tokio::test(start_paused = true)]
async fn a_command_the_application_runs_reaches_the_host_on_its_caller_s_connection() {
    let (_, server) = start(8).await;
    let connection = ConnectionId::allocate();
    let operator = Principal::new("operator", ActorKind::Service);
    let caller = Caller::new(operator, Some(connection));
    server
        .command(
            &caller,
            "counter.reset",
            serde_json::json!({ "counter_id": "a" }),
            |result| serde_json::to_value(result),
        )
        .await
        .expect("the reset");
    assert_eq!(server.application().callers(), [Some(connection)]);
}
