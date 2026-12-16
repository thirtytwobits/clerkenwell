# Notes example

A walk-through of Clerkenwell over one collaborative note: a title writers overwrite, a body
whose concurrent edits merge, and a status whose concurrent changes are resolved explicitly
and which an agent may not change.

```bash
cargo run -p clerkenwell-example-notes
```

The binary runs these steps against a store in memory:

1. The store creates the note from its seed document.
2. Two writers edit the body concurrently and one retitles the note. Each commit is fenced on
   the frontier its writer read, so the body keeps both edits.
3. A writer whose replica began outside the store is refused and told to resynchronise.
4. A writer fences its edit on the etag it read. Another writer commits first, so the edit is
   refused as stale and the refusal carries the accepted note and its etag.
5. Two writers set the status differently. The second commit is refused as a conflict naming
   `status`, and the refusal carries the accepted note.
6. The refused writer rebases onto the accepted note, restates its status and commits.
7. An agent sets the status while nobody else is changing it. The definition judges an agent's
   change to the status as `immutable`, so the commit is refused naming `status`; the agent's
   edit to the body is accepted.
8. An operator exports the note and reindexes the store. The audit lists every refused import
   and both recovery requests, each with the principal that made it.

Every writer is a principal and writes under a block of peers the store allocated it.

Each step is a function in `src/lib.rs`; `tests/walkthrough.rs` checks each outcome.

[Getting started](../../docs/getting-started.md) builds this application step by step, and
`tests/guide.rs` checks that each code sample of that guide is a passage of the file it names.

## Server

```bash
cargo run -p clerkenwell-example-notes --bin notes-server
```

`notes-server` serves the notes through `clerkenwell-axum` and prints the WebSocket address.
It keeps the notes in memory through `src/storage.rs`, the example's implementation of the
storage port. The tests in `src/storage.rs` run the port's conformance suite.
A client connects as the person its URL's `writer` query parameter names; the example trusts
that name, where an application authenticates its connections.
A client creates a note with `note.create`, subscribes to `notes.authoringState` for the
accepted frontier, operations and a block of peers, and sends the operations its replica wrote
under that block with `note.importUpdate`, naming the block by its nonce. When an edit is accepted, every subscriber to the note takes the
operations it lacks. A refused edit
carries the operations its writer lacks, which the writer takes before sending its edit
again. `src/server.rs` holds the application; `tests/server.rs` runs two clients against it.

### Watching the note list

Subscribe to `notes.list` with empty parameters. The snapshot contains each note’s ID, title
and status in resource ID order. When another writer retitles a note or changes its status,
the store announces the commit and the server sends a reset patch containing the updated rows.
The `note.delete` command removes a row through the same feed. A body edit leaves the list
unchanged.

Keep the rows and the `held` token from the last snapshot or patch. On reconnect, include
that token in `projection.subscribe`. If the rows still match, the server replies with
`up_to_date: true` and the client keeps its list. An edit made while the reader was offline
that changes the rows produces a replacement snapshot. `projection.resync` requests a full
snapshot on an active subscription, and `projection.unsubscribe` ends it.

The server tests also follow a proposed title through withdrawal, rejection and acceptance.
The accepted title reaches the list, and `document.watch` identifies its author and reviewer.
The notes server shares all notes with its named writers and uses the same document validator
for proposals and direct edits.

`tests/session.rs` shows how a transport can serve the same list directly through
`serve_request` and recover from a missed publication with `resync_all`.

## Files

| Path | Holds |
|---|---|
| `notes.projections.json` | the definition |
| `clerkenwell-codegen.json` | the generator configuration |
| `src/model.rs`, `generated/` | the bindings generated from the definition |
| `src/server.rs`, `src/bin/notes-server.rs` | the notes served over the projection protocol |
| `src/storage.rs` | the storage port the notes are kept through |

`tests/generated.rs` fails when the bindings are stale. Regenerate them from the repository
root with `cargo run -p clerkenwell-codegen -- --config examples/notes/clerkenwell-codegen.json`.
