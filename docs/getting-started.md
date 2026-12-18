# Getting started

This guide builds the notes application of [`examples/notes`](../examples/notes/README.md): a
definition, the bindings generated from it, a store, a server and a TypeScript client. Each
code sample is the text of the file named above it, and a test of the example refuses a sample
that differs from its file.

[Concepts](concepts.md) defines each term this guide uses.

## Prerequisites

- Rust 1.95 or later.
- Node.js 22 or later, for the TypeScript client.
- A checkout of this repository, with `npm ci` run at its root before the TypeScript client
  runs.

[Using a Clerkenwell release](using-a-release.md) covers depending on Clerkenwell from another
project.

## The definition

An application declares its documents in one JSON file, the definition. The notes definition
declares one entity, `Note`, whose documents writers edit collaboratively:

<!-- source: examples/notes/notes.projections.json -->
```json
"entities": {
  "Note": {
    "id": "note_id",
    "schema": {
      "$ref": "#/$defs/NoteDocument"
    },
    "revision": {
      "kind": "replica"
    },
    "authoring": {
      "kind": "collaborative",
      "planningMutations": []
    }
  }
},
```

The `collaboration` section names the projection that delivers a note's authoring state to a
client and the mutation that imports the operations a client wrote. `"fields": "schema"` takes
each field's storage and conflict policy from the entity's JSON Schema:

<!-- source: examples/notes/notes.projections.json -->
```json
"collaboration": {
  "version": 1,
  "entities": {
    "Note": {
      "schemaVersion": 1,
      "authoringState": {
        "projection": "notes.authoringState",
        "importMutation": {
          "name": "note.importUpdate",
          "paramsType": "ReplicaUpdateParams",
          "resultType": "ReplicaUpdateResult",
          "description": "Imports operations a replica of a note wrote, under the peers allocated to its writer."
        }
      },
      "rootContainer": "note",
      "fields": "schema"
    }
  }
},
```

Each property of the schema is a field. `title` is a scalar with the default conflict policy,
`lastWriterWins`. `body` is stored as text, so concurrent edits merge. `status` has `explicit`
conflict policy, and judges an agent's change as `immutable`:

<!-- source: examples/notes/notes.projections.json -->
```json
"title": {
  "description": "The note's title. A later write replaces an earlier one.",
  "type": "string",
  "minLength": 1
},
"body": {
  "description": "The note's text. Concurrent edits merge.",
  "type": "string",
  "x-clerkenwell": {
    "storage": "text"
  }
},
"status": {
  "description": "Where the note stands. Concurrent changes are resolved explicitly, and an agent may not change it.",
  "x-clerkenwell": {
    "conflict": "explicit",
    "writers": {
      "agent": "immutable"
    }
  },
  "$ref": "#/$defs/NoteDocumentStatus"
}
```

The definition also declares the `notes.list` projection, the `note.create` mutation and the
`note.delete` command. [Schema types](schema-types.md) covers the types a definition declares.

## Generated bindings

The generator configuration names the definition and each file the generator writes:

<!-- source: examples/notes/clerkenwell-codegen.json -->
```json
{
  "definition": "notes.projections.json",
  "regenerateCommand": "cargo run -p clerkenwell-codegen -- --config examples/notes/clerkenwell-codegen.json",
  "header": ["SPDX-License-Identifier: MIT"],
  "outputs": {
    "collaborationFixtures": "generated/notes.collaboration.fixtures.json",
    "contractFixtures": "generated/notes.projections.fixtures.json",
    "normalizedDefinition": "generated/notes.projections.normalized.json",
    "typescriptModel": "generated/typescript/index.ts",
    "rustModel": "src/model.rs"
  }
}
```

Run the generator from the repository root:

```bash
cargo run -p clerkenwell-codegen -- --config examples/notes/clerkenwell-codegen.json
```

`src/model.rs` holds the Rust bindings: a type for each schema, a name for each projection,
mutation and command, and the plan of each collaborative entity. `generated/typescript/index.ts`
holds the same for a TypeScript client. Commit the generated files. With `--check` the
generator writes nothing and fails when a generated file is stale.

## The store

A store accepts or refuses every write to a document. The server makes a set of stores from
the generated plans, a commit policy, the key the stores allocate peers from and a clock, then
registers one store over a storage port:

<!-- source: examples/notes/src/server.rs -->
```rust
/// Notes kept in a new store, which reads the time from `clock`. A session
/// measures how long each mutation takes by `monotonic`.
pub fn new(clock: WallClock, monotonic: MonotonicClock) -> Self {
    let stores = CollaborationStores::new(
        GENERATED_COLLABORATION_SPECS,
        COMMIT_POLICY,
        peer_key(),
        clock,
    );
    let service = stores
        .register(NOTES_STORE, MemoryStorage::default())
        .expect("a new set holds no other store");
    let modifications = Arc::new(ModificationCounter::default());
    Self {
        service,
        authoring: AuthoringStates::new(stores, GENERATED_COLLABORATION_SPECS, |_, _| {
            Some(NOTES_STORE.to_owned())
        }),
        modifications,
        clock: monotonic,
        created: AtomicU64::new(1),
    }
}
```

The commit policy sets how many operations a stored document keeps past its checkpoint, how
many times a store attempts a commit when another writer commits first, and the proposal
policy each new document starts with:

<!-- source: examples/notes/src/lib.rs -->
```rust
pub const COMMIT_POLICY: CommitPolicy = CommitPolicy {
    retained_operations: 8,
    attempts: match NonZeroU32::new(8) {
        Some(attempts) => attempts,
        None => panic!("attempts are non-zero"),
    },
    backoff: Duration::from_millis(2),
    proposals: clerkenwell_store::ProposalPolicy::WhenHumanPresent,
};
```

An application keeps its peer key as secret configuration:

<!-- source: examples/notes/src/lib.rs -->
```rust
/// The key the example's stores allocate peers from. An application keeps
/// its key secret, as configuration.
pub fn peer_key() -> PeerKey {
    PeerKey::new(b"the notes example's own peer key").expect("a key of 32 bytes")
}
```

`MemoryStorage` is the example's implementation of `CollaborationStoragePort`, in
[`src/storage.rs`](../examples/notes/src/storage.rs). Its tests run the conformance suite of
the storage port, which the `conformance` feature of `clerkenwell-store` provides.
`clerkenwell-sqlite` provides `SqliteCollaborationStorage`, an implementation of the storage
port over one SQLite database.

## Validation

The store runs the application's validation on every document it would accept, and refuses a
document that fails:

<!-- source: examples/notes/src/lib.rs -->
```rust
/// The application's check on every document the store accepts: a title,
/// and a status the definition declares.
fn validate(candidate: &CollaborationCandidate<'_>) -> std::result::Result<(), StoreError> {
    let note = candidate.document;
    if note["title"].as_str().is_none_or(str::is_empty) {
        return Err(StoreError::invalid_request("A note needs a title."));
    }
    serde_json::from_value::<NoteDocumentStatus>(note["status"].clone())
        .map(|_| ())
        .map_err(|_| StoreError::invalid_request(format!("{} is not a status.", note["status"])))
}
```

## The server

A server implements `ProjectionHost`. The registry gives the session protocol the
projections, mutations and commands the definition declares:

<!-- source: examples/notes/src/server.rs -->
```rust
static REGISTRY: ProjectionRegistry = ProjectionRegistry::new(
    NAMESPACE,
    GENERATED_PROJECTION_SPECS,
    GENERATED_MUTATION_SPECS,
    GENERATED_COMMAND_SPECS,
    GENERATED_ENTITY_AUTHORING_SPECS,
);
```

The host runs each mutation by name, as the principal the connection is authenticated as:

<!-- source: examples/notes/src/server.rs -->
```rust
async fn mutate(
    &self,
    caller: &Caller,
    mutation: &str,
    params: Value,
) -> Result<Modified<ProjectionTransportMutationResult>, RpcFailure> {
    let principal = caller.principal();
    let result = match mutation {
        NOTE_CREATE_MUTATION => self
            .create(principal, decode(params)?)
            .map(ProjectionTransportMutationResult::NoteCreate),
        NOTE_IMPORT_UPDATE_MUTATION => self
            .import(principal, decode(params)?)
            .map(ProjectionTransportMutationResult::NoteImportUpdate),
        other => Err(RpcFailure::new(
            ProjectionErrorCode::UnsupportedMutation,
            format!("The notes server does not run \"{other}\"."),
            None,
        )),
    }?;
    Ok(Modified {
        result,
        modification: None,
    })
}
```

The import mutation passes the client's operations to the store with the validation function.
The store checks the fence, judges each changed field by its conflict policy, and accepts or
refuses:

<!-- source: examples/notes/src/server.rs -->
```rust
/// Commits `principal`'s operations: a new note, or edits to one.
fn import(
    &self,
    principal: &Principal,
    params: ReplicaUpdateParams,
) -> Result<ReplicaUpdateResult, RpcFailure> {
    let note_id = params.note_id.clone();
    let imported = self
        .service
        .import_update(NOTE, note(&note_id), principal, params, validate)
        .map_err(refused)?;
    Ok(ReplicaUpdateResult::acknowledging(note_id, imported))
}
```

[`src/server.rs`](../examples/notes/src/server.rs) holds the rest of the host: the snapshot
and patches of `notes.list`, the `note.delete` command, and the stores that serve history and
proposals.

## Serving WebSocket connections

`ProjectionServer` serves the host over the session protocol, and `clerkenwell_axum::router`
accepts WebSocket connections to it at a path:

<!-- source: examples/notes/src/bin/notes-server.rs -->
```rust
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
```

The third argument of `router` authenticates a connection: it names the principal of an
upgrade request, and the router refuses a request it names none for. The example trusts a
query parameter. An application authenticates the request and returns the principal it
authenticated, with its kind:

<!-- source: examples/notes/src/server.rs -->
```rust
/// The principal an upgrade request to the example's server names in its
/// `writer` query parameter, as a person. The example trusts the name a
/// client gives; an application authenticates its connections.
pub fn writer_named_in(parts: &Parts) -> Option<Principal> {
    parts
        .uri
        .query()?
        .split('&')
        .find_map(|pair| pair.strip_prefix("writer="))
        .filter(|writer| !writer.is_empty())
        .map(|writer| Principal::new(writer, ActorKind::Human))
}
```

Start the server. It prints the address clients connect to:

```bash
cargo run -p clerkenwell-example-notes --bin notes-server -- --port 4000
```

```text
ws://127.0.0.1:4000/projections
```

## A TypeScript client

[`conformance/notes-client.ts`](../conformance/notes-client.ts) connects two writers to the
server. It imports the client, the replica and the generated bindings:

<!-- source: conformance/notes-client.ts -->
```ts
import {
  ProjectionClient,
  RpcSocket,
  subscribeProjection,
  watchProjection
} from "@clerkenwell/client";
import { CollaborationReplica } from "@clerkenwell/client/replica";

import {
  COLLABORATION_PLANS,
  PROJECTION_COMPOSITION_PLANS,
  type AuthoringState,
  type CollaborationDocument,
  type GeneratedProjectionModel
} from "../examples/notes/generated/typescript/index.js";
```

Each writer has a connection of its own. A replica is built from the operations an authoring
state delivers, and writes under the peer block the server allocated to its writer:

<!-- source: conformance/notes-client.ts -->
```ts
/** A client connected as the writer `writer`, whom the notes server takes the name of. */
function client(writer: string): ProjectionClient<Model> {
  return new ProjectionClient<Model>(
    new RpcSocket({ url: `${url}?writer=${writer}`, reconnectOnClose: false })
  );
}

/** A replica of what an authoring state delivers, writing under the block it allocated. */
function replica(state: AuthoringState): CollaborationReplica<Note> {
  return CollaborationReplica.from<Note>(
    "Note",
    COLLABORATION_PLANS.Note,
    { kind: "update", updateBase64: state.update_base64 },
    state.peer_block
  );
}
```

Ada creates a note, then watches its authoring state. The first delivery carries every
accepted operation, and each later delivery carries the operations her replica lacks. `body`
is the text the script's `--body` argument names:

<!-- source: conformance/notes-client.ts -->
```ts
const ada = client("ada");
const grace = client("grace");
await Promise.all([ada.socket.connect(), grace.socket.connect()]);
const { note_id } = await ada.projectionMutate("note.create", { title: "Launch plan" });

let delivered!: (note: Note) => void;
let failed!: (error: unknown) => void;
const written = new Promise<Note>((resolve, reject) => { delivered = resolve; failed = reject; });
let held: CollaborationReplica<Note> | undefined;
const watch = await watchProjection<Model, "notes.authoringState">({
  client: ada,
  plans: PROJECTION_COMPOSITION_PLANS,
  projection: "notes.authoringState",
  params: { note_id },
  // The first delivery carries every accepted operation; each later one, those Ada lacked.
  onValue: (state) => {
    if (held === undefined) held = replica(state);
    else held.importUpdateBase64(state.update_base64);
    const note = held.currentDocument();
    if (note.body === body) delivered(note);
  },
  onError: failed
});
```

Grace reads the note, edits the body in her replica and sends the operations the edit wrote.
The import names the etag she read as its fence, the frontier her operations are based on and
the peer block they are written under:

<!-- source: conformance/notes-client.ts -->
```ts
const read = await subscribeProjection<Model, "notes.authoringState">({
  client: grace,
  projection: "notes.authoringState",
  params: { note_id }
});
const edited = replica(read.snapshot);
edited.replaceDocument({ ...edited.currentDocument(), body });
await grace.projectionMutate("note.importUpdate", {
  note_id,
  operation_id: "grace-body",
  collaboration_schema_version: read.snapshot.schema_version,
  fence: { kind: "etag", expected_etag: read.snapshot.etag },
  exchange_mode: "incremental",
  base_frontier_base64: read.snapshot.accepted_frontier_base64,
  update_base64: edited.exportIncrementalUpdateBase64(read.snapshot.accepted_frontier_base64),
  peer_nonces: [...edited.peerNonces()]
});
```

Run the client against the server from the repository root. It prints the note Ada's watch
holds once Grace's edit is accepted:

```bash
node --conditions=@clerkenwell/source --import tsx conformance/notes-client.ts --url ws://127.0.0.1:4000/projections --body "Written by Grace."
```

```text
{"title":"Launch plan","body":"Written by Grace.","status":"draft"}
```

`--conditions=@clerkenwell/source` resolves the packages of this repository to their
TypeScript source. An application that installs the packages does not set it.

## A refused conflict

Two writers read the note and set its status differently. The store accepts the first commit
and refuses the second, because `status` has `explicit` conflict policy:

<!-- source: examples/notes/src/lib.rs -->
```rust
/// Step 5: two writers set the explicit status to different values. The
/// first commits; the second is refused as a conflict naming the status.
/// Returns the refused writer and the refusal.
pub fn conflict_on_status(notes: &Notes) -> Result<(Writer, StoreError)> {
    let mut ada = notes.writer(human("ada"))?;
    let mut grace = notes.writer(human("grace"))?;
    ada.edit(|note| note["status"] = json!("review"))?;
    grace.edit(|note| note["status"] = json!("published"))?;
    notes.submit(&ada, "ada-status")?;
    match notes.submit(&grace, "grace-status") {
        Err(Error::Store(refusal)) => Ok((grace, refusal)),
        Err(other) => Err(other),
        Ok(_) => Err(StoreError::internal("The store accepted a conflicting status.").into()),
    }
}
```

```bash
cargo run -p clerkenwell-example-notes
```

```text
5. Ada set the status first; Grace's concurrent status was refused:
Conflict: The Note edit by grace conflicts with the policy of: status.
```

Over the session protocol the refused import is a JSON-RPC error. Its `data` carries
`projection_error.code`, which is `conflict`, the accepted frontier in
`accepted_frontier_base64`, and the operations the refused writer lacks in
`missing_update_base64`. The writer's replica takes those operations, the writer restates its
status, and the writer sends the import again.
[`tests/server.rs`](../examples/notes/tests/server.rs) runs that exchange between two
connections.

## An application of your own

1. Write a definition and a generator configuration, and generate the bindings.
2. Choose a storage port: `SqliteCollaborationStorage`, or an implementation of
   `CollaborationStoragePort` that passes the conformance suite of the storage port.
3. Write the validation function of each collaborative entity.
4. Implement `ProjectionHost`, and serve it with `ProjectionServer`.
5. Authenticate each connection as a principal.
6. Connect clients with `@clerkenwell/client` and the generated TypeScript bindings.

[Architecture](architecture.md) lists each crate and package.
