//! Copyright (c) Scott A Dixon
//!
//! A CLI and its daemon: the CLI attaches to the running daemon through the endpoint file of
//! the daemon's local attachment, and a CLI running in-process is refused while a daemon holds
//! the workspace.

use clapham::{Bounds, Cancellation, RecordSink};
use clapham_cli::{Cli, CliError, McpBackend};
use clapham_mcp_server::{Attachment, LocalListener, Server};
use clerkenwell_fs_ops::{codes, Lease, MemoryLock};
use ops_example::operator;
use serde_json::json;

/// The CLI's name, which is also the name it attaches to the daemon under.
const CLI: &str = "clerkenwell";

fn status_args() -> [&'static str; 4] {
    [CLI, "filesystem", "workspace", "status"]
}

#[tokio::test]
async fn a_cli_attaches_to_the_running_daemon_through_its_endpoint_file() {
    let data = tempfile::tempdir().unwrap();
    let endpoint = data.path().join("endpoint.json");
    let listener = LocalListener::bind(&endpoint).await.unwrap();
    let server = Server::new(ops_example::composed().unwrap(), operator()).unwrap();
    let stop = Cancellation::new();
    let daemon = tokio::spawn(listener.serve(
        server,
        |attachment: &Attachment| (attachment.name() == CLI).then(operator),
        stop.clone(),
    ));

    let backend = McpBackend::local(&endpoint, CLI).await.unwrap();
    let cli = Cli::connect(CLI, backend, Bounds::default()).await.unwrap();
    let outcome = cli
        .run_from(
            status_args(),
            std::io::empty(),
            RecordSink::default(),
            Cancellation::new(),
        )
        .await
        .unwrap();
    let in_process = ops_example::composed().unwrap();
    let expected = in_process
        .call(
            &in_process.all(),
            operator(),
            "filesystem.workspace.status",
            json!({}),
            RecordSink::default(),
            Cancellation::new(),
            false,
        )
        .await
        .unwrap();
    assert_eq!(outcome.result, expected.result);

    drop(cli);
    stop.cancel();
    daemon.await.unwrap().unwrap();
    assert!(!endpoint.exists());
}

#[tokio::test]
async fn a_cli_running_in_process_is_refused_while_a_daemon_holds_the_workspace() {
    let lock = MemoryLock::new();
    let set = clapham::compose(
        [ops_example::contribution(ops_example::operations(
            Lease::in_process_memory(lock.clone()),
        ))],
        Bounds::default(),
    )
    .unwrap();
    let cli = Cli::new(CLI, set, operator()).unwrap();
    let run = || {
        cli.run_from(
            status_args(),
            std::io::empty(),
            RecordSink::default(),
            Cancellation::new(),
        )
    };

    let daemon = lock.acquire().unwrap();
    let refused = run().await.unwrap_err();
    assert_eq!(refused.exit_code(), 69);
    let CliError::Refusal(refused) = refused else {
        panic!("a refusal, not help");
    };
    assert_eq!(refused.code, codes::WORKSPACE_HELD);

    drop(daemon);
    let outcome = run().await.unwrap();
    assert_eq!(outcome.result.unwrap()["holder"], "process");
}
