# Architecture

## Crates

| Crate | Owns |
|---|---|
| `clerkenwell-schema` | the plan types generated bindings instantiate, the authoring state every collaborative entity's projection delivers, the update and the acknowledgement of a generated import mutation, which names the change the store journalled, the other members of a generated open object and the members of a generated record, which generated bindings re-export, and the value a generated transport snapshot or result holds without its tag |
| `clerkenwell-doc` | plan-driven Loro replicas: whole-document edits written as operations under a given peer, text edits at a captured frontier, forks, the peers an update holds operations of and the version it reaches, the operations a peer holding a version lacks, the reversal of the change between two versions as an edit of the document as it stands, and field conflict policy judged by the writer's kind |
| `clerkenwell-session` | the projection session protocol: wire contracts, registry, per-connection subscriptions and the number of the last modification each one's snapshot holds, the caller of each connection, the principal it is authenticated as and the connection itself, and what each update left its client holding, resuming a subscription from that, and serving each request against an application's host for that caller; it answers every collaborative entity's authoring state from the store keeping the document, with a block of peers allocated to the subscriber, and delivers each change a store announces to the subscriptions following it, and each change the application announces to the subscriptions it affects; it reverses the journalled changes a request names, the changes of each store as one change of that store, and creates and deletes the documents a request names, each judged by the application |
| `clerkenwell-axum` | the session protocol as JSON-RPC 2.0 over ordered text frames or axum WebSocket connections (default feature `websocket`), each authenticated as a principal by the application and carried by a connection of its own, whose end the host is told of once its commands have run, each mutation, command and application announcement published to every connection's subscriptions, the mutations and commands the application makes for a caller among them, and each store change to its authoring-state subscriptions with the application's announcements of it, the frames of one request or one publication sent to a connection as one message, a JSON-RPC batch when there are several, each command run while its connection serves its other requests, and a shutdown that answers every running command before it closes each connection |
| `clerkenwell-tauri` | the session protocol to a Tauri application's webviews: a Tauri plugin whose commands open a text-frame session on a `ProjectionServer` as the principal the application names for the webview, carry the session's frames each way, the server's over a Tauri channel, and end a webview's sessions when the webview loads a page or its window is destroyed |
| `clerkenwell-events` | principals, and the change-event envelope: a CloudEvents 1.0 event naming a document, its generation, the frontiers a change took it between and the principal that made it, and the in-process feed that carries it; it depends on nothing collaborative |
| `clerkenwell-store` | durable single-authority storage: a set of named stores over whatever storage ports the application registers, accepted documents held in memory and written through, envelopes, each document's version and the incarnation it belongs to, a replaceable storage port and the conformance suite its adapters pass, fenced compare-and-swap commits, a change to several documents of one store written all or none, a principal's new document, its edits of a whole document or of one text field, and its reversal of a journalled change, written as operations under a peer allocated to it, the peer blocks writers write under and the principal each peer is bound to, quarantine, repair, and an audit of every recovery request and refused import; each accepted generation has a durable, cursor-addressed change event, the store announces the events of one change together and logs them in the order it accepted them, for a reader to resume from a store cursor; the working storage a portable workspace edits a store in |
| `clerkenwell-codegen` | the definition language, the authoring-state projection it declares for each collaborative entity, its validation, and the Rust, TypeScript and fixture generator |
| `clerkenwell-notebook` | the example definition the tests share, and its generated bindings |
| `clerkenwell-conformance` | cross-language conformance: Rust and TypeScript replicas of one definition's entities exchange the generated fixture operations, concurrent edits and text consumption, and must converge on the wire document a replica holds of what was written; the TypeScript compiler checks each document TypeScript materialises against its entity's generated `CollaborationDocument`; TypeScript clients sync a note through the Rust notes server. An application runs it in its npm project, against the `@clerkenwell/client` installed there |
| `clerkenwell-operations` | Clerkenwell's operations, for a front end to offer: history, watch, blame, creating, reading, editing and deleting an application's collaborative documents, each deletion judged by the application, their proposals, reversing their journalled changes and recovering its stores' documents, and one operation per projection, mutation and command of its definition, run by its server; each operation's name, description, input and result schemas, scope and refusal codes, as typed operations and as a catalogue that takes and gives JSON, which another crate's operations join; each runs as the caller the front end authenticated, each operation that reaches a store has the application ready the store for that caller first, and each document operation names the documents its input reaches |
| `clerkenwell-clapham` | the operations of `clerkenwell-operations` contributed to Clapham: each runs under the caller's verified OAuth grant, as the caller the application maps it to, and each document operation names the resource policy the application registers for it; a `Contributor` contributes the operations another crate makes with `clerkenwell-operations`' types |
| `clerkenwell-fs-kernel` | file-backed collaboration storage, fenced file publication, local records, leases and daemon lifecycle |
| `clerkenwell-fs-workspace` | typed workspace documents, mounts, schema guidance and pending publications |
| `clerkenwell-fs-logs` | ordered log documents, blobs, their storage ports and adapter conformance suites |
| `clerkenwell-fs-upgrades` | journalled workspace upgrades and recovery |
| `clerkenwell-fs-ops` | workspace, upgrade, journal and recovery operations, as `clerkenwell-operations` describes an operation, for a front end to offer |
| `clerkenwell-portable` | a workspace kept in agreement between a working storage and portable files under one seal |
| `clerkenwell-sqlite` | a store held in one SQLite database: collaboration storage and log documents as rows, and the working side of a portable workspace |

The filesystem crates implement the [filesystem contract](filesystem-contract.md).

## Other directories

| Directory | Holds |
|---|---|
| `clients/typescript/` | the TypeScript packages below |
| `conformance/` | the Node scripts Clerkenwell's own conformance tests run |
| `examples/notes` | a runnable walk-through of the framework over one note, and a server of notes |
| `examples/ops` | a workspace daemon and CLI that contribute `clerkenwell-fs-ops`' operations to Clapham through `clerkenwell-clapham`, with Clapham conformance and composition tests |
| `examples/operations` | Clerkenwell's operations over a store of tasks, called through their catalogue and assembled into Clapham's CLI and MCP server, and the fixture Clapham's conformance harness drives through every front end |
| `tools/public-api` | each crate's public API record |
| `tools/release` | the one version every crate and package is released at, and the contracts a patch release keeps |
| `docs/` | this page, and [how to depend on a release](using-a-release.md) |

`loro-release.json` records the approved Rust and npm Loro release pair. No public API
names a Loro type or is named after Loro; an application that uses Loro depends on it itself.

## TypeScript packages

An npm workspace under `clients/typescript/`. Each package publishes ES modules and their
declarations, built into `dist/` under `NodeNext` resolution, so relative imports name their
`.js` file. Clerkenwell's own typecheck, tests and conformance bridge resolve the packages to
their TypeScript source through the `@clerkenwell/source` export condition; a consumer never
sets it. `npm run typecheck`, `npm test` and `npm run package:check` run from the repository
root.

| Package | Owns |
|---|---|
| `@clerkenwell/client` | plan types, the authoring state generated bindings re-export, projection materialisation and subscriptions, the projection protocol over a JSON-RPC WebSocket with reconnection, the authoring runtime and its persisted form, live documents, text bindings, field conflict policy |
| `@clerkenwell/client/replica` | plan-driven Loro replicas, read and written as an application's drafts; the package's only importer of `loro-crdt` |
| `@clerkenwell/tauri` | a frame transport over the commands of the `clerkenwell-tauri` plugin, called through the `@tauri-apps/api/core` module the application passes it |
| `@clerkenwell/prosemirror` | a ProseMirror plugin that shows text fields in the nodes an application names: the editor's edits to each field's text binding, each binding's changes to the editor, a rich text's ranges, line values and embedded values as the marks, textblock attributes and inline nodes the application names, the editor's undo steps across the fields, kept in the editor's order or in the order the application gives, and the hold on imports while the editor composes |
| `@clerkenwell/react` | React stores, a hook that watches a projection by its JSON parameters, edit overlays, text-binding hooks, autosync and the authoring runtime provider |

The code generator's optional `schemaImports` configuration lists JSON Schema bundles with
`$defs`, resolved relative to the configuration file. Each definition name has one owner. A
definition imports the definitions it reaches, each converted to the schema subset or refused;
[`schema-types.md`](schema-types.md) lists the subset and the conversions. The projection
definition supplies collaboration and transport semantics for these imported types.

A replica reads and writes a collaborative document as the application's schema spells it,
at every depth. A member name is data, `__proto__` included. The generated TypeScript module declares `CollaborationDocument<TEntity>`, each
collaborative entity's document as a replica holds it: its generated document type, through
`@clerkenwell/client`'s `CollaborationReplicaDocument<TDocument, TPath>`, which makes optional
the member at each path where a replica may leave out a member the schema requires. A replica
never materialises a `derivedIdentity` member outside keyed items, materialises a
`derivedRevision` member only when its caller names a revision, and writes an object only
beneath a field it writes.

A subscription to the authoring state of a document its store does not hold is accepted with
`absent` and sent no snapshot. The subscription sends the document's state once the store holds
the document, and `watchProjection` gives its caller `null` until then, as after a removal.

`openLiveDocument` keeps one collaborative document's session in an authoring runtime in step
with its store over a projection session. It watches the document's authoring state and gives
the runtime each accepted state, a replaced history and a removal. A live document has no
session while its store holds no document. It sends the operations the
session's replica made since the newest accepted state as one frontier-fenced import, one import
at a time, after a delay the application gives. An edit made while an import is on its way goes
in the next. Operations the store refused wait until the draft changes, and an import lost with
its connection goes again under its id when the connection returns. The application supplies the
entity's replicas, which `CollaborationDrafts` of `@clerkenwell/client/replica` is.

## Document history

A change carries the history blocks each document needs with its conditional write.
SQLite checks the versions and commits the blocks, envelopes and log in one transaction.
The file adapter checks all versions under the write lock and makes the blocks durable
before publishing the change. A change that reads its own journal sees its pending blocks.

`write_together` declares documents the change must write. It takes held versions as
optimistic bases and fetches missing bases with `read_many`. The final comparison fences
every declared document. If any version moved, a retry reads fresh bases. A callback may
run more than once and must keep its effects within the change. `read_documents` returns
the documents in request order. A caller reading an aggregate across batches can check
its manifest version afterwards. The independent first links needed to extend held
journals can be read with `history_blocks`. Following a link can reveal a further read.

A store publishes the document and its newest change event in one fenced write. Each event
identifies the accepting principal, incarnation, generation and per-document sequence. The diff
takes the accepted predecessor to the successor. Text offsets count Unicode scalar values.
Keyed-sequence paths name item identities and positional list splices use indices. A tree's paths
name item identities too, and the index of an item a diff inserts or moves counts among the items
of its parent. A move beneath another parent is the edit of the item's parent member, then the
item's move; the diff names no item beneath the moved item.

A cursor names the store, entity, resource ID, incarnation and generation. A history page starts
after its cursor. Pass the first page's `through` cursor on subsequent requests to read a fixed
interval. Deletion has a terminal generation. A schema migration closes the old incarnation and
starts the new one atomically. History survives checkpoint compaction and deletion.

Use `CollaborationService::initialise_history` to anchor an existing document at its accepted
generation. The first subsequent write also anchors a legacy predecessor. Earlier cursors report
`history_unavailable`. Blame returns the last record to change the requested path and leaves
attribution unknown at the baseline. In a blame path, use an `item` segment for an item of a
keyed sequence or a tree and an `index` segment for a positional list.

A store keeps a change log across its documents: one entry for each change event a document's
journal takes, numbered from 1 in the order the store accepted them. An entry names the document
and the cursor of the change, which `CollaborationService::change` reads from the document's
history. A write that a document's journal does not record takes an entry that names the document
and no change: a change to the document's proposals, and a reset of a document the store cannot
read. `CollaborationService::change_log` reads the entries after a store cursor, which names the
store and a sequence, and `watch_store` replays them and then follows the log. The storage port
appends a write's entries in the same step as it changes the envelope: every write to an envelope
has an entry, and no entry names a change the store did not accept.

`CollaborationService::copy_to` copies a store into another storage port, and keeps the copy by
following the change log from the cursor the copy last reported. For each document the log
names, the copy supplies the journal blocks the target lacks with the envelope, so the
target holds no envelope whose journal it lacks. For a document the target already holds as the
store does, the copy calls the port's `settle`, which makes durable what a write that returned an
error left. A copy without a cursor copies every document. A
service opened on the target under the store's name serves what the store serves. A copy refuses
an envelope of the store that does not name its document.

`CollaborationService::copy_as` copies a store into another storage port as a store of another
name. Each change of a document's journal names that store as its source and is otherwise the
change the first store holds, and a service opened on the target under the name serves each
document the first store holds. The copy supplies a journal's blocks with its envelope,
and refuses a document the target already holds.

`CollaborationService::compare` reports each document whose state differs between a store and a
copy of it, as `copy_to` keeps one: what each side holds of the document, and which side holds
changes the other lacks. The comparison writes to neither side. `CollaborationService::merge`
takes into the store each change the copy holds that the store lacks. A document the copy holds
alone, or holds ahead of the store, takes the copy's envelope and journal. A document both sides
changed after they parted takes each change the copy made as a change of the store by the
principal that made it. A change the store would refuse from a concurrent writer is taken and
then reversed by the principal that merges. A document the store deleted and the copy changed is
restored before it takes the copy's changes. The merge reports each document it takes nothing
of: one held in another incarnation, one the copy cannot give whole, one both sides deleted, and
one the application's validator refuses.

`CollaborationService::digest` reports one value for a store's state, and the position in the
change log that state is at. The digest is a SHA-256 over each document's entity, resource id and
the SHA-256 of its envelope, in order, so two stores report the same digest exactly when they hold
the same envelopes, whatever adapters keep them. A service keeps the digest by following the
change log, and `digest_of_storage` computes it from every stored envelope. Each refuses an
envelope that does not name its document.

The digest covers envelopes, and an envelope names its journal's blocks without holding them, so
two storages of one digest can differ in the blocks they hold. `verify_storage` reads every
envelope and tombstone of every entity the storage keeps and every block each journal reaches,
and reports each document that is not whole: one whose stored bytes the store does not read, or
whose journal names a block the storage does not hold, fails to read, or holds other bytes for.
`verify` and `inspect` apply the same check to the documents they inspect. The check writes
nothing.

`PortableWorkspace` of `clerkenwell-portable` keeps one store, its log documents and its blobs
in a working side, where they are edited, and in portable files, which hold a copy that alone
recovers them. A `Working` is the working side: the working storage of the store's documents, a
log store, a blob store and the leases that fence the last two. The seal's digest covers the
documents, the log documents and the blobs. A write of the files copies all three, an open
compares the log documents with the store's documents and replaces both in one adoption, and
`prepare_close` closes the working side's leases to writes, so each write of a log document or a
blob is refused as `leases_closed` until the workspace is resumed or opened again. The files hold a seal, which names a verified
state of the store by its digest and names the seal before it, and, while a working storage
writes changes after that state, a mark, which names the working storage and the seal it started
from. The working storage holds its own identity and a record of the seal it last agreed and the
position in its change log the files have reached. `PortableWorkspace::create` takes storage that
holds no envelope of any entity, and a name its `CollaborationStores` does not hold, seals the files at the store's first state, and
registers the store once the seal and the record are written.
`write_files` refuses with `portable_files_changed` unless the files hold the agreed seal and no
mark of another writer. Sealed files must hold the state their seal names, and take the mark
before they change; files the working storage has marked must still hold its mark. The write
then keeps the copy as `copy_to` does. The position is recorded once the copy succeeds, so a write that failed is run
again from the position before it. One write of a store's files runs at a time, and edits through
`PortableWorkspace::service` do not wait for a write. `status` reports `Behind` while the working
storage holds changes the files lack, `Current` once the files hold every change under the mark,
and `Sealed` while they hold the sealed state, with the failure of the last write until a write
succeeds. From a write refused as `portable_files_changed` until a write succeeds, it reports
`Changed`. The caller chooses the name and both storages, and chooses when `write_files` runs.

`PortableWorkspace::open` opens the store that files hold, and registers the working storage once
the two storages agree. The files must hold a seal of the store's name in a format the release
reads, every document whole, and, when they hold no mark, the state their seal names. `open`
then compares the working storage with the files, document by document, and decides by which
side holds changes the other lacks; it reads no time. A proposal, or the decision of a proposal,
that the working storage holds and the files lack is a change the files lack.

| The working storage | The files | `open` |
|---|---|---|
| holds nothing, and no record | sealed, without a mark | builds the store from the files |
| holds nothing the files lack | hold later changes | replaces the working storage with the files' state |
| agrees with the files | any seal that follows the store's | records the seal the files hold |
| holds later changes | hold the seal last agreed, and nothing the working storage lacks | keeps the working storage; the next `write_files` compares every document |
| holds later changes | hold later changes | refuses with `portable_diverged` |

A proposal, the decision of a proposal or a proposal policy that the working storage holds of a
document and the files lack is a change of the working storage. A document that the files hold
deleted takes its proposals with it.

A working storage is built or replaced apart from what it holds: `open` copies the files into
the working storage's replacement, verifies the copy, reads the files again, and the working
storage then takes the replacement and its record in one step. That step is refused as
`portable_working_changed` when the working storage's change log has grown since `open` first
read it, and a record that `open` writes names that first position, so a change another writer
keeps during an open is neither replaced nor skipped by the next `write_files`. A failure before
that step leaves the working storage as it was, and a working storage that is replaced keeps its
identity. A working storage that holds a document that is not whole is replaced when the files
hold everything it holds, and is otherwise refused as `portable_working_damaged`.
`open` also refuses files that hold no seal, which a directory that does not exist is
(`portable_files_unsealed`), metadata in another format (`portable_format_unsupported`), files
of another store (`portable_files_replaced`), files that are not whole
(`portable_files_incomplete`), a working storage that holds documents and no record
(`portable_working_damaged`), and files under the mark of another working storage
(`portable_files_marked`). A refusal is a `PortableRefusal`, which carries each document that
differs when the refusal compared the two storages, and it registers no store and changes no
document of either storage. `PortableWorkspace::take_over` opens files under another working
storage's mark and replaces that mark with the mark of the working storage it is given; it
refuses changes on both sides as `open` does.

`PortableWorkspace::prepare_close` takes the store and seals its files. From the call, every clone
of the store's service is refused a write as `collaboration_store_closing`; a write operation
that began before the call ends first, and a refused operation writes nothing. The files are
then brought to what the working storage holds, as `write_files` brings them, and verified:
every document whole and the digest the working storage's. Files under the store's mark take a
seal that names the state and follows the seal before it, the mark is removed, and the working
storage records the seal. Files that were sealed and hold every change keep their seal. The
result is a `PreparedClose`. `resume` returns the store, which accepts writes from the sealed
state. `release` gives up both storages and the store's name in its set and writes to neither
storage; a clone of the released store's service is refused a write as
`collaboration_store_released`, including after the name is opened again. Dropping a
`PreparedClose` resumes the store's writes and drops the store. A preparation that fails returns
the store with the error, and `status` reports the error. After a failure before the seal is
published the store accepts writes. After a failure once the seal is published the store refuses
writes until `prepare_close` succeeds, which then records the seal the files hold as `open` does.
A host that closes several stores prepares each and releases them once all are prepared.

`SqliteCollaborationStorage` is a working storage, and builds its replacement in a database
beside its own. `SqliteWorking` is a `Working` whose documents and log documents are held in one
database, which an adoption replaces in one transaction. A `Database` holds its file against
every other connection for as long as it or a clone of it lives: a second `Database::open` of the
file fails with `database_held`, whichever process asks, and the operating system releases the
hold when the process exits. The exclusions a workspace keeps in its process's memory therefore
cover every writer of the database. `PortableFiles` names the storage the
store's documents are copied into, the `SealStorage` of the seal and the mark, and the log
store, the blob store and the leases of the files. `FileSeals` keeps the seal and the mark as files of
the root of the workspace's files, apart from every document. The hold of
`FileCollaborationStorage` excludes a second process that asks for the hold on the directory. `held` creates a root that does not exist, and `held_existing` refuses one, so a
store is opened without creating its directory.

A session host grants access to a document's history through `ProjectionHost::history_store`.
The `document.watch` reply identifies the subscription and starting cursor. Each
`document.change` notification carries a record, an end or an error. After a disconnect, send the
last processed event's cursor in a new watch request. Without a cursor the watch starts at the
head observed during admission. `document.unwatch` releases a subscription. Clapham's document
policies govern its history, watch and blame operations, including requests for deleted documents.

## Reversal

`CollaborationService::revert` reverses one journalled change as a new change by the principal
who asks, and returns the cursor of that change. The result of an import, a creation, an edit and
a deletion names the change the store journalled for it, and so does a generated import
mutation's acknowledgement.

The reversal of an edit takes back what the edit changed in the document as the store holds it.
Text, lists, keyed sequences and trees keep what other changes have made of them since, and a
`lastWriterWins` member returns to the value it held before the edit. The store judges the
reversal as an edit by that principal: a member changed since the edit is judged by its conflict
policy, and the application's validator judges the document the reversal would leave. The
reversal of a creation deletes the document, once the application's judgement of the deletion
accepts it. The reversal of a deletion restores the document
from the checkpoint the deletion's tombstone keeps, under a new incarnation. A reversal that
would change nothing journals nothing.

Reverse successive changes of one document newest first: the reversal of an older change judges
a newer change of the same member as a change made since. A store refuses a reversal with
`history_unavailable` when its history does not hold the change, and with
`collaboration_change_irreversible` when it cannot make the reversal: the change is a history's
baseline or the opening of a migrated incarnation, the document's operations no longer hold the
change, the tombstone of a deletion keeps no checkpoint, the document was deleted again since, or
another document holds the id.

`clerkenwell_session::reversals::revert` reverses the changes of one request, which may be of
several documents in several stores. It reverses them newest first, each as the operation
`{operation_id}/{position}` of its document, and reports each change as reversed, unchanged or
refused. The changes of one store are reversed as one change of the store: when the reversal of
one is refused, each other change of the store is refused as `collaboration_reversal_withheld`.
The Clapham operation
`clerkenwell.document.revert` runs under the document policy of every document the request names.
On a session, `document.revert` reaches each store through `ProjectionHost::reversal_store` and
validates through `validate_reversal`, and through `validate_deletion` a reversal that deletes a
document. The Clapham operation judges a reversal that deletes a document through
`OperationsHost::validate_deletion`.

A deletion that names its operation is journalled as that operation, and a retry of it is answered
as a duplicate with the change the deletion journalled. The Clapham operation
`clerkenwell.document.delete` runs under the document's policy, and the application judges the
deletion through `OperationsHost::validate_deletion` before the store deletes the document. On a
session, `document.create` and `document.delete` reach the store through
`ProjectionHost::document_store`, and the host judges them through `validate_creation` and
`validate_deletion`. Each answers with the change the store journalled, which `document.revert`
reverses.

`@clerkenwell/prosemirror` gives each undo step its editor records to an `UndoOrder`. An
application that keeps one undo sequence across an editor's text and its other changes supplies
the order, undoes a step through the step, and reverses each other change through
`document.revert`.

## Document proposals

A proposal belongs to a document incarnation. The store forks the supplied base frontier and
records the edited document as incremental operations under a peer allocated to the proposer.
Opening, rejecting or withdrawing a proposal preserves the document generation. Opening it
runs the application validator on the document that accepting it would then leave. Accepting it
merges those operations with the live document, runs the field policies and application validator,
and saves the commit and decision in one conditional write. Its journal event names the proposer
as actor, the proposal ID as operation ID, and the reviewer in `data.accepted_by`.

A document's durable `ProposalPolicy` says when an agent's direct edit requires review: while a
human subscribes to the document's authoring state, history or proposals, always, or never. Each
subscription holds presence until it ends. A document starts with the policy the `CommitPolicy`
of the service that creates it names, and `CollaborationService::set_proposal_policy` gives a
document another. A field's `writers` override can require `propose` for a writer kind. Approval then
applies the field's underlying conflict policy. A refused direct edit carries `proposal_required`.

The Clapham resource `clerkenwell://{entity}/{id}/proposals` reads the proposal list. Store
parameters go in its query string. On a session, `document.proposals.watch` returns a subscription
ID and an initial snapshot. Subsequent `document.proposals.update` snapshots carry the same ID.
`document.unwatch` releases the subscription. Hosts authorise each session operation through
`ProjectionHost::proposal_store` and validate proposed and accepted documents through
`validate_proposal`. A proposer may withdraw an open proposal. Acceptance requires a different
principal, and rejection retains the deciding principal and reason.
