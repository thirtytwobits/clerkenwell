//! Serves notes over the projection protocol until stopped, and prints the
//! address clients connect to.

use clap::Parser;
use clerkenwell_example_notes::server::{
    writer_named_in, NotesServer, COMMAND_LIMIT, PUBLICATION_WINDOW,
};
use clerkenwell_rpc::ProjectionServer;
use clerkenwell_session::MonotonicClock;
use clerkenwell_store::WallClock;

/// Serves notes over the projection protocol.
#[derive(Parser)]
struct Arguments {
    /// The port to listen on; 0 lets the system choose one.
    #[arg(long, default_value_t = 0)]
    port: u16,
}

#[tokio::main]
async fn main() -> std::io::Result<()> {
    let arguments = Arguments::parse();
    let server = ProjectionServer::new(
        NotesServer::new(WallClock::default(), MonotonicClock::default()),
        PUBLICATION_WINDOW,
        COMMAND_LIMIT,
    );
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", arguments.port)).await?;
    println!("ws://{}/projections", listener.local_addr()?);
    axum::serve(
        listener,
        clerkenwell_axum::router(server, "/projections", writer_named_in),
    )
    .await
}
