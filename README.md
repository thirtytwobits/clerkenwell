# Clerkenwell

Clerkenwell is a Rust and TypeScript library for applications in which people and AI agents
edit the same documents. An agent is a second writer on every document: it is fast, often
works from a stale read, retries on failure, and must not decide some things. Clerkenwell
exists to refuse that writer safely.

A server holds the authoritative copy of each document. Human and agent clients edit replicas
of it and send their edits to the server. [Loro](https://github.com/loro-dev/loro) merges the
edits. Clerkenwell is the rest: the schema that declares each document, the store that keeps
it, the rules for what the server accepts, and the protocol clients sync over.
[Concepts](docs/concepts.md) defines each term.

| The agent | Clerkenwell |
|---|---|
| writes from a stale read | the etag fence refuses the write and returns the accepted document |
| races a human on a decision | a field with `explicit` conflict policy refuses the concurrent change and names the field |
| makes a decision it must not make, with nobody racing it | a field can judge an agent's change by its own policy, such as `immutable`, and refuse it unopposed |
| appends prose a human is also editing | a field with `merge` policy keeps both edits |
| retries a tool call | the client-minted operation id makes the replay a recorded duplicate |
| writes a shape the application does not understand | the store runs the application's validation on every document it accepts and refuses one that fails |
| edits as someone else | the store accepts its operations only under peers allocated to it, and records it as their author; every refusal is audited under its name |

`examples/notes` sets a note's status from two writers at once. The status has `explicit`
conflict policy, so the second writer is refused:

```text
5. Ada set the status first; Grace's concurrent status was refused:
Conflict: The Note edit by grace conflicts with the policy of: status.
```

The notes definition declares each document field in its JSON Schema. For example, the
`status` property sets both its allowed values and who may change them.

```json
{
  "status": {
    "type": "string",
    "enum": ["draft", "review", "published"],
    "x-clerkenwell": { "conflict": "explicit", "writers": { "agent": "immutable" } }
  }
}
```

The generator derives the field table and the replica import mutation from the
[notes definition](examples/notes/notes.projections.json).

## Status

Clerkenwell has not reached 1.0. Every crate and package is released together at one version.
A minor release may change a contract, and [`CHANGELOG.md`](CHANGELOG.md) lists each such
change under **Breaking**. [Using a Clerkenwell release](docs/using-a-release.md) covers
depending on a release.

## Quickstart

The walk-through needs Rust 1.95 or later:

```bash
cargo run -p clerkenwell-example-notes
```

It runs eight steps against a store in memory, including the refusal above.
[Getting started](docs/getting-started.md) builds the same application step by step: its
definition, its generated bindings, its store, its server and a TypeScript client.

## Components

```text
  people                                   agents
  @clerkenwell/client                      a CLI or an MCP server
  with react, prosemirror or tauri         clerkenwell-operations
        |                                        |
        | session protocol                       | operations
        v                                        v
  +--------------------------------------------------------+
  | the application's server                               |
  | clerkenwell-axum or clerkenwell-tauri                  |
  | clerkenwell-session                                    |
  +--------------------------------------------------------+
                             |
                             v
  +--------------------------------------------------------+
  | clerkenwell-store   fenced commits, validation, audit  |
  | clerkenwell-doc     replicas and conflict policy       |
  | clerkenwell-schema  the plans generated bindings hold  |
  +--------------------------------------------------------+
                             |
                             | storage port
                             v
  clerkenwell-sqlite, clerkenwell-fs-kernel or the application's own
```

### Rust crates

| An application that | Depends on |
|---|---|
| generates bindings from its definition | `clerkenwell-codegen`, as a tool, and `clerkenwell-schema` |
| keeps documents in a store | `clerkenwell-store`, with `clerkenwell-events` for principals and change events |
| holds a replica in Rust | `clerkenwell-doc` |
| serves clients over WebSocket | `clerkenwell-session` and `clerkenwell-axum` |
| serves the webviews of a Tauri application | `clerkenwell-session`, `clerkenwell-axum` and `clerkenwell-tauri` |
| keeps its stores in SQLite | `clerkenwell-sqlite` |
| keeps its stores in files, as a workspace of typed documents | `clerkenwell-fs-kernel`, `clerkenwell-fs-workspace`, `clerkenwell-fs-logs` and `clerkenwell-fs-upgrades`, which implement the [filesystem contract](docs/filesystem-contract.md) |
| offers its documents to agents through a CLI or an MCP server | `clerkenwell-operations`, and `clerkenwell-fs-ops` for a workspace |
| checks that its Rust and TypeScript replicas converge | `clerkenwell-conformance` |

### npm packages

| Package | Provides |
|---|---|
| `@clerkenwell/client` | projections, subscriptions, live documents and replicas, without React |
| `@clerkenwell/react` | React stores and hooks over `@clerkenwell/client` |
| `@clerkenwell/prosemirror` | a ProseMirror plugin that edits text fields |
| `@clerkenwell/tauri` | a transport over the `clerkenwell-tauri` plugin |

[Architecture](docs/architecture.md) describes each crate, package and directory.

## Scope

Clerkenwell has no accounts, logins or per-person permissions. The application authenticates
each connection as a principal; Clerkenwell attributes every change to that principal and
judges it by the principal's kind.

## The London Project

Clerkenwell is one piece of the [London Project](https://github.com/thirtytwobits/london), a
set of modular technologies for assembling agentic and agent-enabled applications.
[Clapham](https://github.com/thirtytwobits/clapham), another piece, is the operations contract
each piece contributes to, and the CLI and MCP server an application assembles from it.
`clerkenwell-clapham` contributes the operations of `clerkenwell-operations` and
`clerkenwell-fs-ops` to Clapham. An application with another CLI or MCP framework offers the
same operations from those two crates, which do not depend on Clapham.

## Documentation

| Document | Covers |
|---|---|
| [`docs/getting-started.md`](docs/getting-started.md) | one application from its definition to a TypeScript client |
| [`docs/concepts.md`](docs/concepts.md) | the life of an edit, and the terms Clerkenwell uses |
| [`examples/notes/README.md`](examples/notes/README.md) | the walk-through step by step, and the notes server |
| [`docs/architecture.md`](docs/architecture.md) | crates, packages and directories |
| [`docs/schema-types.md`](docs/schema-types.md) | the schema types a definition declares and imports, and their bindings |
| [`docs/filesystem-contract.md`](docs/filesystem-contract.md) | what the file-backed storage and workspace crates guarantee |
| [`docs/using-a-release.md`](docs/using-a-release.md) | depending on a released crate, package or generator |
| [`CHANGELOG.md`](CHANGELOG.md) | what each release changed |

## Licence

MIT. See [`LICENSE`](LICENSE).
