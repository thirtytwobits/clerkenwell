# Changelog

## Unreleased

### Breaking

- `clerkenwell-fs-kernel`, `clerkenwell-fs-workspace`, `clerkenwell-fs-logs`,
  `clerkenwell-fs-upgrades`, `clerkenwell-fs-ops` and `clerkenwell-portable` are removed, with
  the filesystem contract. A store is kept in SQLite or in an application's own adapter of
  `CollaborationStoragePort`.
- `clerkenwell-sqlite` depends only on `clerkenwell-store` and `clerkenwell-events`.
  `Database::open` takes the crate's `Durability` and returns a `StoreResult`; a refusal as
  `database_held` carries the code in its `data`. `SqliteLogStore` and `SqliteWorking` are
  removed, and `SqliteCollaborationStorage` is not a `WorkingStorage`. A database is in format 3,
  and `Database::open` refuses a database in format 2.
- `Kind::Workspace` of `clerkenwell-operations` and `Contributor::unattributed` of
  `clerkenwell-clapham` are removed. A `Contributor` calls each operation as the caller its
  `GrantHost` maps the grant to.
- `WorkingStorage`, `working_storage_conformance!`, `CollaborationStoragePort::settle`,
  `CollaborationStores::register_once` and `unregistered` are removed from `clerkenwell-store`, with
  `CollaborationService`'s `name`, `log_end`, `log_cursor`, `close_to_writes`,
  `reopen_to_writes`, `release` and `unjournalled_ahead_of`. A store does not refuse a write as
  `collaboration_store_closing` or `collaboration_store_released`. `WallClock::rfc3339`,
  `WallClock::epoch_ms` and `clock::utc_rfc3339` are removed.
- The copy, comparison and merge of a store, its digest and the check of its storage are
  removed from `clerkenwell-store`: `CollaborationService`'s `copy_to`, `copy_as`, `compare`,
  `merge`, `digest`, `digest_of_storage`, `verify_storage`, `named_blobs`, `checkpoint` and
  `bootstrap_update`, with `StoreDigest`, `MergeReport`, `MergedDocument`, `UnmergedDocument`,
  `Unmerged`, `DifferingDocument`, `DocumentDifference`, `HeldDocument`, `NewerChanges`,
  `UnsoundDocument`, `DocumentFault`, `JournalBlock`, `NamedBlob` and `BlobNaming`.
  `collaboration_merge_conformance!` and `collaboration_soundness_conformance!` are removed, and
  `collaboration_storage_conformance!` runs the rules of `conformance::inspection`.
  `clerkenwell_doc::named_blobs` is removed. A document is created from a writer's history by an
  import in `Bootstrap` mode.
- `CollaborationService` reads and writes each document under the plan of its entity.
  `read_document`, `read_documents`, `detail`, `authoring_state`, `text_anchor`,
  `resolve_text_anchor`, `bootstrap`, `migrate`, `create`, `edit`, `edit_text`, `import` and
  `import_update` do not take a plan, and `clerkenwell_session::documents::create` does not
  take a lookup of one. A document of an entity none of the service's plans names is refused
  as `collaboration_document_not_found`.
- `clerkenwell-rpc` holds the projection server: `ProjectionServer`, `RpcFailure`,
  `ServerStopping` and the wire-protocol record move to it from `clerkenwell-axum`.
  `ProjectionServer::admit` and `Admission::serve` replace `ProjectionServer::try_serve_frames`.
  `clerkenwell-axum` serves a server over WebSockets with `router` and `serve_socket`, which take
  the server as their first argument, and has no `websocket` feature. `clerkenwell-tauri`,
  `clerkenwell-operations` and `clerkenwell-clapham` depend on `clerkenwell-rpc`.

## 0.29.0

### Breaking

- `CollaborationService::new` and `CollaborationStores::new` take the `WallClock` the store reads
  the time from, and an audit record carries the time on that clock.
- `WallClock` and `clock::utc_rfc3339` are defined in `clerkenwell-store`. `clerkenwell-fs-kernel`
  exports them under the names it did.
- `clerkenwell-ops` is renamed `clerkenwell-clapham`, and is the Clapham adapter of the new
  `clerkenwell-operations`. `OperationsHost`, `GeneratedHost`, `Invalid`, `Unavailable`,
  `DocumentScope`, `NAMESPACE`, the scope constants, `DOCUMENT_RESOURCE` and `PROPOSALS_RESOURCE`
  are `clerkenwell-operations`'. `OperationsHost` no longer maps a grant to a caller: an
  application implements `clerkenwell_clapham::GrantHost` for that, and `contribute` and
  `contribute_held` take the `GrantHost`. `contribute_held` returns a `Result`.
- `clerkenwell-fs-ops` does not depend on Clapham. `WorkspaceOps::operations` gives a
  `clerkenwell_operations::Visit` each `filesystem` operation and replaces
  `WorkspaceOps::contribution`; an application contributes the operations to Clapham through
  `clerkenwell_clapham::Contributor::unattributed`. `codes::category` returns
  `clerkenwell-operations`' `Category`.
- A `clerkenwell_sqlite::Database` holds its file against every other connection for as long as
  it or a clone of it lives. A second `Database::open` of the file fails with `database_held`,
  whichever process asks, and another program fails to read the file or to write to it. A
  process shares a database through clones of one `Database`.
- `Leases` gains `close_to_writes` and `reopen_to_writes`. Leases closed to writes refuse each
  fenced write with `leases_closed`, once each write that was running has returned.
- `LogImage` carries the document's next position in `next`, which is past its last record, and
  `create` gives the document that position. `LogImage::past` gives the position one past a list
  of records. `LogStore` gains `entities`, which names each entity the store holds a document
  of, and `settle`, which makes durable what the store holds for a document. `BlobStore` gains
  `settle`, which makes durable what the store holds for a blob. The conformance rule `an_image_sets_the_next_position_one_past_its_highest` is
  `an_image_sets_the_next_position`.
- `CollaborationStoragePort` gains `entities`, which names each entity the port keeps an
  envelope of, and `settle`, which makes durable what the port holds for a document. An
  application's adapter implements both: a port whose failed write changes nothing has nothing
  to settle. `copy_to` settles each document its target already holds as the store does, so
  an envelope that a failed write left in a file target without syncing its directory is durable
  when the copy reports its cursor.
- `CollaborationStoragePort::history_block` returns `None` for a block the port does not hold,
  and an error only when it fails to read. `history_blocks` still fails on a block the port does
  not hold, and `missing_block` gives an adapter that failure. The conformance rule
  `a_history_block_never_staged_is_an_error` is `a_history_block_never_staged_reads_as_none`.
- `CollaborationService::verify` and `inspect` read every block a document's journal reaches. A
  document whose journal names a block the storage does not hold is inspected as invalid, with
  the failure code `collaboration_history_missing`. So is a deleted document, which `inspect`
  otherwise leaves out.
- A `clerkenwell-sqlite` database is in format 2, which holds the identity the database is given
  when it is created and the record of a portable store. `Database::open` refuses a database in
  format 1.
- `ProjectionHost` gains `clock`, which gives the `MonotonicClock` the session measures how long
  each mutation takes by. `MonotonicClock::default()` reads the system's monotonic clock.

### Added

- A blob store reports `digest`, one value for the blobs it holds, and `broken`, each blob whose
  bytes do not match its name. `copy_to` gives another blob store each blob the store holds, and
  `prune` removes from the other store each blob the store does not hold. A log store's
  `blob_faults` reports each blob its records name that a blob store lacks or holds corrupt.
  `blob_copy_conformance!` runs the rules over a pair of adapters, and
  `conformance::blobs::MemoryBlobHarness` builds a `MemoryBlobStore` for the pair (#189, #190).
- A log store reports `digest`, one value for the log documents it holds, and `unreadable`, each
  document it cannot read. `copy_to` brings another log store to the documents the store holds,
  from memory, files or a SQLite database into any of them, and returns the `LogCursor` the next
  copy follows. A copy brings back a document that anything changed in its target since the copy
  before it. `log_copy_conformance!` runs the rules of the three over a pair of adapters, and
  `conformance::MemoryHarness` builds a `MemoryLogStore` for the pair (#189, #190).
- `CollaborationService::verify_storage` reports each document a store's storage holds that is
  not whole (#231): an envelope or a tombstone the store does not read, or a journal that names
  a block the storage does not hold, fails to read, or holds other bytes for. It reads every
  document of every entity the storage keeps, deleted documents included, and writes nothing.
  `collaboration_soundness_conformance!` runs its rules over an adapter.
- `Pause` of `clerkenwell-store` is how a store waits before it tries a contended commit again.
  `CollaborationService::with_pause` and `CollaborationStores::with_pause` give a store its
  pause, and `Pause::default()` blocks the calling thread for a random fraction of the bound the
  commit policy's `backoff` sets.
- `useCollaborativeAutosync` of `@clerkenwell/react` takes the `timers` it schedules each sync by.
- `PortableWorkspace` of `clerkenwell-portable` keeps one store in a working storage and in
  portable files (#232). `create` takes storage that holds no envelope of any entity, registers the working storage
  in a `CollaborationStores` and seals the files at the store's first state. `write_files` copies
  the working storage's changes into the files from the position the files reached, after checking
  that the files hold the seal last agreed and no mark of another writer, and that sealed files hold
  the state their seal names. `status` reports the files as `Sealed`, `Current`, `Behind` or
  `Changed`, and why the last write failed. `open` opens the store that sealed files hold (#233):
  it rebuilds an unused working storage from the files, replaces a working storage that holds
  nothing the files lack when the files hold later changes, and keeps a working storage that holds
  later changes when the files hold the seal it last agreed. It refuses, with a
  `PortableRefusal` that carries each document that differs, files without a seal, metadata in
  another format, files of another store, files that are not whole, a working storage that holds
  documents and no record or a document that is not whole with changes the files lack, changes on
  both sides, a working storage another writer changed during the open, and files under the mark
  of another working storage. A proposal the working storage holds and the files lack counts as a
  change. `take_over` opens files under such a mark and gives them the mark of the working
  storage it is given. `prepare_close` stops the store's writes, brings the files to what the
  working storage holds, verifies them and seals them (#234). Every clone of the store's service
  is refused a write as `collaboration_store_closing` from then, each write operation that began
  before ends first, and a refused operation writes nothing. It returns a `PreparedClose`, which
  `resume` turns back into the store and `release` gives up with both storages and the store's
  name, or a `PortableCloseFailure` with the store and the error. A clone of a released store's
  service is refused a write as `collaboration_store_released`. `WorkingStorage` of
  `clerkenwell-store` is the port of the working storage, which `SqliteCollaborationStorage`
  implements. `PortableFiles` names the storage the store's documents are copied into and the
  `SealStorage` of the seal and the mark, which are kept apart from every document: `FileSeals`
  keeps them as `workspace.seal` and `workspace.mark` in the root of the workspace's files (#189,
  #190). `FileCollaborationStorage::held_existing` holds a root that exists and refuses one that
  does not. `working_storage_conformance!` and `seal_storage_conformance!` run the rules an
  adapter of each port passes. A workspace carries its log documents and blobs with its store
  (#189, #190): `Working` is what a workspace is edited in, with the working storage of its
  documents, its log documents, its blobs and their leases, and `PortableFiles` names the log
  store, the blob store and the leases of the files. The seal's digest covers the documents,
  the log documents and the blobs. `write_files` copies all three, `open` compares the log
  documents with the store's documents and rebuilds both in one adoption, and `prepare_close`
  closes the working side's leases to writes. `SqliteWorking` of `clerkenwell-sqlite` is a
  `Working` whose documents and log documents are held in one database.
- A log store compares itself with a copy: `compare` reports each log document the two hold
  differently as a `DifferingLog`, with which of them changed it since a `LogCursor`.
  `LogCursor::reversed` gives the cursor of a copy the other way, and `stands_at` reports
  whether a store holds what a cursor names.
- `CollaborationStores::register_once` registers a store once a caller's preparation succeeds,
  and `unregistered` serves a copy of a store kept in another storage. `CollaborationService`
  gains `name`, `log_end` and `log_cursor`, `close_to_writes`, `reopen_to_writes` and `release`,
  which stop, resume and end the store's writes, and `unjournalled_ahead_of`, which reports
  whether the store holds a proposal, a decision or a proposal policy that a copy lacks.
- `clerkenwell-operations` holds Clerkenwell's document, history, proposal, reversal, recovery and
  generated operations without a dependency on Clapham, for a front end to offer. An `Operation`
  gives an operation's name, description, input and result schemas, scope and refusal codes.
  `catalogue` gives the operations of a running server as entries that take and give JSON, and
  `document_operations` and `recovery_operations` give a `Visit` each operation with its input and
  result types, which are public, and a `Visit` refuses an operation it cannot offer. A front end
  authenticates each call and passes its `Caller` in a `Call`, with the records a streaming
  operation sends, the call's cancellation and whether the call is a preview. Each of the crate's
  operations refuses a call no principal makes as `unauthenticated` before it runs.
  `Entry::documents` and `DocumentInput::documents` name the documents an input reaches, and
  `document_inputs` gives each document operation's name and input type. A `Refusal` carries the
  code, category, details, whether a retry may succeed and whether the operation ran. An entry
  refuses input that fails its input schema as `invalid_params` before the operation runs, and
  `catalogue` refuses a generated operation whose complete name another operation has.
- Another crate makes an operation of its own with `TypedOperation::new` and gives it to the same
  `Visit`. `Kind::Workspace` is an operation over a workspace of files, which `Call::unattributed`
  calls by no principal. An `Operation` says whether it previews and which input properties a
  command line takes by position.
- `clerkenwell_clapham::Contributor` is a `Visit` that contributes the operations it is given to
  Clapham under one namespace, each called as the caller a `GrantHost` maps the grant to, or by no
  principal.

### Fixed

- A change event's `time` is the time on its store's `WallClock`.

### Documentation

- `docs/getting-started.md` builds the notes example from its definition to a TypeScript client,
  and a test of the example refuses a code sample that is not a passage of the file it names.
- The README states the project's status, shows how the crates and packages layer, and names
  the crates each kind of application depends on. Its table of terms is in `docs/concepts.md`.
- `docs/concepts.md` follows an edit from a writer's replica through the store's checks, the
  commit and the delivery to subscribers, and names the code of each refusal.

## 0.28.0

### Breaking

- `EnvelopeWrite::Keep` carries the immutable history blocks its head needs. Adapters verify
  their digests and keep the blocks durably with or before the conditional publication of
  the envelopes and their log entries. A stale batch keeps none of its blocks.
- A host's `snapshot`, `mutate`, `command`, `history_store`, `proposal_store` and
  `reversal_store` take the `Caller` that makes the request in place of its principal: the
  principal, and the connection that carries the request. `run_mutation`, `run_command`,
  `ProjectionServer::mutate` and `ProjectionServer::command` take a `Caller`, and
  `ProjectionSubscriptions` holds the caller of its connection.
- `OperationsHost::caller` maps a grant to the caller its calls are made by, in place of
  `OperationsHost::principal`. Document and recovery operations declare `store_unavailable`.
- `CollaborationStoragePort::compare_and_write` writes several envelopes all or none, and an
  adapter implements it in place of `compare_and_swap` and `compare_and_remove`, which the trait
  provides through it.
- A file-backed store's change log holds a line for each write of several envelopes. An earlier
  release refuses a change log that holds one.
- `ChangeFeed::listen` and `ChangeFeed::announce` take the events of one change together: a
  listener hears each change once, with the events of every document it changed.
- `announce_store_changes` is removed. A host describes each of its stores' changes in
  `ProjectionHost::describe_stored`, and the server announces the descriptions with the change.
- The server sends the frames of one request or one publication to a connection as one message, a
  JSON-RPC batch when there are several. A client takes a batch's frames in order, together, as
  `@clerkenwell/client` does.
- `document.revert` reverses the changes of one store as one change of the store. When the
  reversal of one is refused, each other change of the store is refused as
  `collaboration_reversal_withheld`.
- `GeneratedCollaborationStorageKind` holds `Tree` and `TreeParent`, and `@clerkenwell/client`'s
  `CollaborationStorageKind` holds `"tree"` and `"treeParent"`. Code that matches every storage
  kind handles the two.
- `CollaborationService::revert` and `clerkenwell_session::reversals::revert` take a judgement of
  the deletion the reversal of a creation makes. `document.revert` judges such a reversal through
  `ProjectionHost::validate_deletion`, and `clerkenwell.document.revert` through
  `OperationsHost::validate_deletion`.
- `TextBinding` holds `group`. Code that implements the interface provides it.
- `TextBinding` holds `anchor` and `resolve`. Code that implements the interface provides them.
- `CollaborationReplicaError` holds `InvalidOffset` and `InvalidAnchor`. Code that matches every
  error handles them.
- `TextBinding` holds `holdsMarks` and `readMarks`, and `TextBindingChange` holds
  `marksChanged`. Code that implements the interface provides them.
- `GeneratedCollaborationValueCodec` holds `RichText`, `@clerkenwell/client`'s
  `CollaborationValueCodec` holds `"richText"`, and `GeneratedCollaborationFieldSpec` holds
  `rich_text`. Code that matches every codec handles it, and code that builds a field spec by hand
  sets `rich_text`.
- `CollaborationService::delete` returns a `CollaborationDeletion`, which holds the version the
  deletion removed and the change the store journalled for it.
- `CollaborationImportResult` and `CollaborationImportAcknowledgement` hold `change`. Code that
  builds either by hand sets the field, and generated bindings are regenerated. A generated
  import mutation's result holds `change`, and a definition declares no `$defs.ChangeCursor`.
- A deletion's tombstone keeps the checkpoint the deletion removed and the principal each of its
  peers is bound to. An earlier release refuses such a tombstone as corrupt: run one release
  against a root.
- `CommitPolicy` holds `proposals`, the proposal policy of each document its service creates.
  Code that builds a `CommitPolicy` sets the field: `ProposalPolicy::WhenHumanPresent` keeps the
  policy a document started with in earlier releases.
- A subscription to the authoring state of a document its store does not hold is accepted:
  `ProjectionSubscribeAccepted` holds `absent`, no snapshot follows, and the subscription sends
  the document's state once the store holds the document. An earlier release refuses the
  subscription as `not_found`. Code that builds a `ProjectionSubscribeAccepted` sets the field.
  `watchProjection` and `subscribeProjection` give `null` for the document, as after a removal.
- `resync_all` sends a subscription whose document its store holds no longer the document's
  removal.
- `GeneratedCollaborationValueCodec` holds `BlobRef`, and `@clerkenwell/client`'s
  `CollaborationValueCodec` holds `"blobRef"`. Code that matches every codec handles it.
- `clerkenwell_fs_logs::BlobRef` is `clerkenwell_schema::BlobRef`, whose `new` checks its kind
  and digest and returns `InvalidBlobRef` when either names no blob. A generated model re-exports
  `BlobRef`, so generated bindings are regenerated.
- `BlobHarness` holds `entity`, the entity of the documents the blob conformance suite keeps blobs
  under. Code that implements the trait provides it.
- An adapter of `BlobStore` implements `put_from`, `open`, `size` and `documents`. The trait
  provides `put`, `get` and `check` through `put_from` and `open`.
- `BlobBreaker::corrupt` replaces a blob's bytes with as many bytes that do not match its digest.
- `CollaborationDeletion` holds `duplicate`. Code that builds one by hand sets the field.
- `clerkenwell.document.delete` names a resource policy. A composition that registers its document
  policies by hand registers one for it; `document_policies` gives it.

### Added

- `CollaborationService::write_together` takes a declared write set and fences held
  versions in one conditional write. `read_documents` reads several documents in request
  order. A storage port can batch envelope and journal reads with `read_many` and
  `history_blocks`. SQLite commits the history, envelopes and change log together.
- `Definition::json_schema` gives a `$defs` entry as JSON Schema, with each entry it reaches, as
  the generated schema constants write a reference to the entry.
- An anchor names a place in a text field and resolves to the place's offset after edits before
  it, in either language and any replica of the document's history. An anchor holds to the
  character before its place or the character after it, and resolves to where the character was
  once it is deleted. `CollaborationReplica::text_anchor`, `CollaborationService::text_anchor`
  and `TextBinding.anchor` make an anchor; `resolve_text_anchor` and `TextBinding.resolve`
  resolve one, to no place when it was made in another incarnation of the document.
- `@clerkenwell/prosemirror`'s `placeOfSelection` gives the place of an editor's selection in the
  text field that holds it, as a `FieldPlace`: the field's key and the anchors of a point or of a
  run's start and end. `selectionOfPlace` gives back the selection of a place after edits before
  it, and whether a character the place holds to is deleted.
- Each session of a `ProjectionServer` is carried by a connection of its own, which its requests
  reach the host on. `ProjectionHost::disconnected` tells the host a session has ended, once every
  command the session started has run. `ProjectionServer::shut_down` resolves once the host has
  been told each session ended. `ConnectionId::allocate` gives an application's own
  connection an id no session has. A `ConnectionId` serialises as a number.
- `OperationsHost::ready_store` readies a store for the caller of an operation before the
  operation looks the store up. A store the application cannot ready refuses the operation as
  `store_unavailable`.
- `CollaborationService::together` commits what a closure commits as one change of the store: one
  write of every document the closure changes, kept all or none, whose events the store announces
  together.
- `CollaborationService::compare` reports each document whose state differs between a store and a
  copy of it in another storage: what each side holds of the document, and which holds changes
  the other lacks. The comparison writes to neither side.
- `CollaborationService::merge` takes into a store each change a copy of it holds that the store
  lacks, as a change of the store by the principal that made it. A change the store would refuse
  from a concurrent writer is taken and then reversed by the merging principal. A document the
  store deleted and the copy changed is restored first. The `MergeReport` names each document the
  merge wrote, and each it took nothing of with the reason.
- `CollaborationReplica::export_update_between_base64` exports the operations a replica holds
  between two frontiers.
- `collaboration_merge_conformance!` runs the rules of `clerkenwell_store::conformance::merge`, the
  comparison and merge of a store with a copy of it, over storages an adapter's harness builds.
  The memory, file and SQLite adapters run it.

- A collaborative field may be a tree: a keyed sequence whose items each name a parent in a
  `treeParent` member. A writer moves an item by writing that member, and the items beneath the
  item move with it. Concurrent moves converge on one tree in which no item is its own ancestor.
  A document's history reports a move as the edit of the parent member, then the item's place
  among the items of its parent, and the member's conflict policy judges the move.
  [`docs/schema-types.md`](docs/schema-types.md) describes the tree.
- `GeneratedCollaborationStorageKind::holds_keyed_items` tells a keyed sequence or a tree from
  the other storage kinds.
- `Conformance::tree_moves` requires Rust and TypeScript replicas to converge on one tree after
  each language moves its items.
- `clerkenwell-tauri`, a Tauri plugin that serves a `ProjectionServer`'s text-frame sessions to an
  application's webviews. `init` takes the server and the principal the application names for
  each webview. A webview's sessions end when the webview loads a page and when its window is
  destroyed. An application grants its webviews the plugin's commands with the permission
  `clerkenwell-tauri:default`.
- `@clerkenwell/tauri`, whose `tauriFrameTransport` is a `FrameTransport` over the plugin's
  commands. It takes the application's `@tauri-apps/api/core` module.
- `@clerkenwell/prosemirror`, whose `textFields` plugin shows text fields in a ProseMirror
  document. The application names the nodes that show a field, and each line of a field's text
  is a textblock in its node. The plugin sends the editor's edits to each field's `TextBinding`,
  makes the changes a binding reports and leaves the selection on its text, and holds the
  bindings' imports while the editor composes. One document shows any number of fields: an edit
  that reaches into several changes each and is one undo step. `undo` and `redo` revert the
  editor's steps through the bindings, and `arrangeFields` marks a transaction that adds, removes
  or moves field nodes. ProseMirror is a peer dependency.
- `TextBinding.group` names the undo group the binding's next edit joins by naming it, and is
  `null` once the group has ended.
- `CollaborationService::copy_as` copies a store into another storage port as a store of another
  name. Each change of a document's journal names that store as its source and is otherwise the
  change the first store holds. A service opened on the target under the name serves the accepted
  state, journal, attribution and proposals of each document, and journals its own changes after
  them. The copy stages a journal's blocks before its envelope, and refuses a document the target
  already holds as a conflict.
- `@clerkenwell/client`'s `openLiveDocument` keeps a collaborative document's session in an
  authoring runtime in step with its store over a projection session: it gives the runtime each
  authoring state its watch delivers, and sends what the session holds unsent as frontier-fenced
  imports. `LiveDocument.session` is the session's handle, an `AuthoringSessionHandle`,
  `onAccepted` reports the change the store journalled for each import, and `flush` resolves
  with whether the store holds everything the session holds.
  [`docs/architecture.md`](docs/architecture.md#typescript-packages) describes a live document.
- `CollaborationService::revert` reverses a journalled change as a new change by the principal
  who asks. The reversal of an edit takes back what the edit changed and keeps what the document
  has taken since, judged by the field policies as an edit by that principal. The reversal of a
  creation deletes the document, and the reversal of a deletion restores it. A deletion an
  earlier release wrote is refused with `collaboration_change_irreversible`.
  [`docs/architecture.md`](docs/architecture.md#reversal) describes reversal.
- `CollaborationReplica::prepare_reversal` gives the reversal of the change between two versions
  as operations that extend the replica's accepted state, and the members whose conflict policy
  refuses it.
- The result of an import, a creation, an edit and a deletion names the change the store
  journalled for it: `CollaborationImportResult::change`, `CollaborationDeletion::change`, and
  `change` in the results of `clerkenwell.document.create` and `clerkenwell.document.edit`.
- `clerkenwell_session::reversals` reverses the changes of one request, which may be of several
  documents in several stores, newest first, and reports what became of each. The Clapham
  operation `clerkenwell.document.revert` and the session request `document.revert` make the
  request. A session host grants the request through `ProjectionHost::reversal_store` and
  validates through `validate_reversal`.
- `ProjectionClient.documentRevert` makes the session's `document.revert` request.
- `@clerkenwell/prosemirror` gives each undo step its editor records to the `UndoOrder` in
  `TextFieldsOptions.order`, and keeps the steps in an order of its own when none is given. An
  `UndoStep` undoes and redoes its edits. `undo`, `redo` and the browser's undo and redo input
  ask the order.
- A text field may be a rich text, of the `richText` codec: ranges over its text, each a name
  and a string value, values of its lines and values embedded in it at U+FFFC characters, each of
  a name the field declares. Each stays with the text it is in as writers edit, and two writers'
  marks merge. The store, a document's JSON, history and blame carry them, and the field's
  conflict policy judges a change to them. `TextBinding.readMarks` reads them, and an edit's
  `marks` sets and clears them in the transaction of its text changes; undo and redo cover them.
  [`docs/schema-types.md`](docs/schema-types.md#collaborative-fields-and-imports) describes rich
  text.
- `@clerkenwell/prosemirror` shows a rich text field's ranges, line values and embedded values
  through the `TextMarksView` in `TextFieldsOptions.marks`, and sends the editor's changes of
  them to the field. A paste drops each U+FFFC of the text it inserts.
- `Conformance::rich_text` requires Rust and TypeScript replicas to read the marks of a rich text
  the other wrote, and to converge on a range one sets while the other edits its text.
- A collaborative field may name a blob: a scalar of the `blobRef` codec, whose schema is the
  `blobRef` type, holding a `BlobRef` written as `<kind>/<sha256>`. Both replicas refuse a value
  that names no blob. `@clerkenwell/client` exports `BlobRef` and `isBlobRef`.
  [`docs/schema-types.md`](docs/schema-types.md#collaborative-fields-and-imports) describes the
  field.
- `CollaborationService::named_blobs` reports, page by page, each blob the store's documents name,
  and whether a document's accepted state names it or only the document's history does.
  `clerkenwell_doc::named_blobs` gives the blobs a document names, and
  `CollaborationReplica::materialized_document_at` the document at a frontier of its history.
- Blobs are written and read as streams. `BlobStore::put_from` takes a blob's bytes from a reader,
  with their size, and names the blob once the reader ends; a source that fails or gives other
  than its size leaves no blob. `BlobStore::open` gives a `BlobReader` over a blob's bytes, checked
  against their digest before the first byte and again at their end. `FileBlobStore` holds no
  more than one chunk of a blob in memory as it puts, reads and checks the blob.
  `clerkenwell_fs_kernel::hashing::Sha256Stream` digests bytes given in parts.
- `BlobStore::size` gives the size of a blob's bytes without reading them, and `None` for an absent
  blob.
- `BlobStore::documents` pages the documents a store holds blobs for, so a caller finds the blobs
  of a document that does not exist.
- `CollaborationService::delete_document` deletes a document as the operation it names, with its
  intent, and answers a retry as a duplicate with the change the deletion journalled.
- `clerkenwell.document.delete` deletes a collaborative document as the caller, and answers with
  the change the store journalled, which `clerkenwell.document.revert` reverses.
  `OperationsHost::validate_deletion` judges each deletion first; a refusal is
  `validation_failed`.
- A session creates and deletes a collaborative document through `document.create` and
  `document.delete`, each answered with the change the store journalled. `ProjectionHost` routes
  them through `document_store`, and judges them through `validate_creation` and
  `validate_deletion`. `@clerkenwell/client`'s `ProjectionClient` sends them as `documentCreate`
  and `documentDelete`.
- The blob conformance suite runs over a collaborative document's blobs, which `FileBlobStore`
  keeps under a layout that registers the document's entity with no files.
  [`docs/filesystem-contract.md`](https://github.com/thirtytwobits/clerkenwell/blob/v0.28.0/docs/filesystem-contract.md#blobs) describes where.

### Fixed

- An edit that removes a keyed item changes none of the item's `immutable` fields, in
  `conflicting_field_paths` and `@clerkenwell/client`'s `conflictingFieldPaths`: the sequence's
  policy judges the removal. Each refused the removal of an item that holds an `immutable` field.
- A `LiveDocument` names no session the runtime has closed: a listener of the runtime reads the
  document's session while the store removes the document, replaces its history, and when the
  document closes. The read threw, and the removal it interrupted left the document's session
  closed.

## 0.27.0

### Breaking

- `CollaborationStoragePort` keeps the store's change log. `compare_and_swap` takes the
  `JournalPosition` of each change the write journals and, when the swap is kept, appends one entry
  for each in the same step as it changes the envelope, or one entry that names no position when
  the write journals none. `compare_and_remove` appends one entry that names the document and no
  position. `change_log` reads the entries after a sequence. Every adapter of the port implements
  the three.
- `FileCollaborationStorage` keeps the change log in `changes.ndjson`, among the store's records,
  and runs a store's writes one at a time under `changes.lock`, which it keeps there too. It
  keeps no lock file beside the envelopes. A process on an earlier release orders writers by a
  lock file for each document, so the two do not hold each other out: run one release against a
  root.
- `GeneratedCommandSpec` holds `changes_state`. Code that builds a spec by hand sets the field, and
  generated bindings are regenerated.

### Added

- A command in a definition may declare `"changesState": true`: it changes state the definition
  declares no entity for. `clerkenwell-ops` contributes a command that changes state, by that
  declaration or by an entity it touches, as a mutation under the namespace's write scope, and
  every other command as a query. `clerkenwell-codegen` refuses a command that touches an entity
  and declares `"changesState": false`.
- A store keeps a durable change log across its documents: one entry for each change event a
  document's journal takes and one for each other write to an envelope, numbered from 1 in the
  order the store accepted them and kept for the life of the store.
  `CollaborationService::change_log` reads the `StoreChange` entries after a
  `StoreCursor`, `watch_store` returns a `StoreWatch` that replays them and then follows the log,
  and `CollaborationService::change` reads the change event at a `ChangeCursor`. The memory, file
  and SQLite adapters keep the log, and the storage conformance suite holds an adapter to it.
- `CollaborationService::copy_to` copies a store into another storage port and keeps the copy by
  following the change log from the `StoreCursor` the copy last reported. The copy stages the
  journal blocks the target lacks before each envelope, a copy stopped at any write is run again
  from the cursor it was given, and a service opened on the target under the store's name serves
  what the store serves. Copies run between the memory, file and SQLite adapters. A copy refuses
  an envelope of the store that does not name its document, as `collaboration_state_corrupt`.
- `CollaborationService::digest` reports a `StoreDigest`: one value for the store's state and
  the change-log position that state is at. Two stores report the same digest exactly when they
  hold the same envelopes, so a store and its copy agree. The service keeps the digest by
  following the change log, and `digest_of_storage` computes it from every stored envelope. Each
  refuses an envelope that does not name its document, as `collaboration_state_corrupt`.
- `FileCollaborationStorage::held` takes the storage's root for one process: while the storage or
  a clone of it lives, a second hold on the root is refused with `workspace_held`. The hold adds
  no file to the root, and the operating system releases it when the process exits.
- `clerkenwell_store::conformance`, behind the `conformance` feature, is the test suite every
  adapter of `CollaborationStoragePort` passes. An adapter's tests implement its `Harness` and
  invoke `collaboration_storage_conformance!`, which runs each rule of the port's contract as a
  test, and a property test against a reference model. `CollaborationStoragePort` documents two
  rules the suite holds an adapter to: a version is given to no other bytes of its document, and
  a history block whose bytes are not its digest's is refused.
- `clerkenwell-sqlite` holds a store in one SQLite database. `SqliteCollaborationStorage` adapts
  `CollaborationStoragePort` and `SqliteLogStore` adapts `LogStore`, each over a `Database` opened
  at a path, and each passes its port's conformance suite. A database reopened after its process
  was stopped during a write holds the envelope the write replaced or the envelope it wrote.
- `LogImage::next_position` is public: the next position an image leaves, refused when the
  image's positions do not increase along the log.

### Fixed

- Writers that create an entity's first envelopes at once through `FileCollaborationStorage` each
  keep their envelope. On macOS, all but one failed with the entity's lock file reported missing.

## 0.26.0

### Breaking

- Clerkenwell builds on Clapham 0.11.0. A host that also depends on Clapham takes the `v0.11.0`
  tag; Cargo treats each Git tag as a separate `clapham` crate.

## 0.25.0

### Breaking

- A validator is given a `CollaborationCandidate`: the document a commit would leave and the
  document the store holds, which a creation and a migration lack. Every `CollaborationService`
  method that takes a validator gives it one, and so does every `CollaborativeDocuments` method
  that takes a check.
- A proposal's validator judges, when the proposal is made, the document that accepting it would
  leave: a draft written from an earlier frontier is merged with every change accepted since.
- `OperationsHost::validate` takes the `DocumentScope` of the document it judges, which names the
  document and the parameters that choose its store, and the candidate.
- `ProjectionHost::validate_proposal` takes the `ProposalTarget` of the proposal and the
  candidate.

## 0.24.0

### Breaking

- A replica names a keyed item's containers with the item's identity escaped: `%25`, `%2E`, `%2F`
  and `%00` stand for `%`, `.`, `/` and NUL. A stored document whose identity holds one of those
  characters keeps that item's fields under the unescaped name, where a replica no longer reads
  them. Where such a document holds both `a.b` and `a%2Eb`, a replica reads `a.b` from the name
  `a%2Eb` was stored under.
- The generator refuses a container name in which a placeholder is not a whole segment between
  dots, such as `column-{column_id}`.

### Added

- `clerkenwell.document.create` creates a collaborative document under the id its caller names,
  as the caller's principal. It needs `clerkenwell:documents.write`, names a resource policy that
  `document_policies` makes, and refuses an id its store holds as `collaboration_document_exists`.
- `CollaborationService::create` writes a principal's new document under a peer allocated to the
  principal and commits it as the document's first version. A retry of a creation the document
  retains is answered as a duplicate.
- `Conformance::identities` exchanges keyed items whose identities hold `.`, `%`, `/`, NUL and
  braces between Rust and TypeScript replicas.

### Fixed

- A retry of the import that created a document, carrying the update its operation was accepted
  with, is answered as a duplicate.
- Keyed items whose identities differ only by dots, such as card `b.card.c` of column `a` and card
  `c` of column `a.card.b`, have containers of their own.
- A Rust replica accepts an identity that holds `{` or `}`, and a TypeScript replica one that
  holds `/` or NUL.
- `clerkenwell-ops` takes `clerkenwell-axum` without its default features, so a consumer of
  `clerkenwell-ops` builds the WebSocket server only when the consumer asks `clerkenwell-axum`
  for `websocket`.

## 0.23.0

### Breaking

- `CollaborativeDocuments::import` in `clerkenwell-fs-workspace` takes a
  `clerkenwell_schema::CollaborationImportUpdate`, or anything that converts to one, in place of
  the removed `CollaborationUpdate`.

### Added

- Generated Rust converts the parameters of an import mutation the generator declares to a
  `clerkenwell_schema::CollaborationImportUpdate`, and builds the mutation's result from a
  store's acknowledgement with `acknowledging`. `CollaborationService::import_update` commits the
  update, so a host hands its store the decoded parameters. The store refuses, and audits, an
  incremental update without a base frontier and a schema version out of range.
- Generated Rust and TypeScript carry the definition's descriptions. A `description` documents
  the Rust type, field or union variant its schema generates, and the TypeScript type or member.
  The generator documents every item it writes of its own accord, so a Rust model whose
  definition describes every type, property, union variant and enum value compiles with
  `missing_docs` denied.
- The schemas the generator declares for authoring-state parameters and generated import
  mutations describe themselves and their members.

### Fixed

- An edit that adds an item to a keyed sequence sets the item's `immutable` fields, as creating a
  document sets the document's. A policy declared for the writer's kind judges the new item's
  field as it judges a created document's.

## 0.22.0

### Breaking

- Authoring bootstrap and resync deliver shallow snapshots. Use `CollaborationService::checkpoint`
  to copy a document’s complete history to another store. A subscription retains operations
  from its opening frontier for resync. A restored draft can request its earlier base.
  Concurrent branches can move the snapshot boundary back to their common history.
- `useWatchedProjection`'s error state carries the last value the watch delivered, when it
  delivered one. A fresh watch starts without a value.

## 0.21.0

### Breaking

- The filesystem crates are `clerkenwell-fs-kernel`, `clerkenwell-fs-workspace`,
  `clerkenwell-fs-logs`, `clerkenwell-fs-upgrades` and `clerkenwell-fs-ops`. Update Cargo
  dependencies and Rust imports together. The operations provider is `WorkspaceOps`. Its
  Clapham namespace is `filesystem` and its scopes are `filesystem:workspace:read`,
  `filesystem:workspace:admin` and `filesystem:journals:read`.
- Clerkenwell builds on Clapham 0.10.1. A host that also depends on Clapham takes the `v0.10.1`
  tag; Cargo treats each Git tag as a separate `clapham` crate.
- `clerkenwell-fs-ops` removes `EndpointRecord`, `Published` and the `endpoint` module. A daemon
  serves clients on its machine through Clapham's `LocalListener`, and a CLI attaches with
  `McpBackend::local`. `filesystem.journals.list` does not list a `daemon` journal.

- Field conflict policies have four variants. Rust writer overrides use `GeneratedWriterPolicy`
  and TypeScript overrides use `CollaborationWriterPolicy`. For a `Propose` override,
  `conflict_for` returns the field’s conflict policy and `writer_conflict` returns the override.
- Generated import mutations require the writer’s collaboration schema version and a frontier
  or etag fence. Results report the accepted operation ID, duplicate status and schema version.
- Creating a document through a bootstrap import requires a frontier fence.
- `useWatchedProjection` accepts optional `timers` and `initialSnapshotTimeoutMs`.
  Changing either starts a fresh watch.

### Added

- The notes example serves a resumable list of note titles and statuses and publishes list
  changes from the store’s change feed.

### Fixed

- A consumer that builds without Clerkenwell’s lockfile resolves the approved release of each
  Loro crate. `clerkenwell-doc` pins them all.
- The lockfile takes `serde_json` 1.0.157, which fixes RUSTSEC-2026-0649 and RUSTSEC-2026-0650.

## 0.20.0

### Breaking

- Document proposals retain the proposer, base frontier, edit and decision. Accepting a proposal
  records its generation and reviewer alongside the attributed commit. Session and Clapham
  clients can read and resolve proposals. Direct agent edits can receive `proposal_required`.

- The definition language accepts schema-derived collaboration fields and generated replica
  import mutations. Existing definitions retain their generated contracts.

- Document commits publish an incarnation-scoped change journal. Storage ports stage and read
  immutable history blocks. Deletions receive a terminal generation. Clapham contributes
  history, watch and blame, and authenticated sessions can follow document history.

- `@clerkenwell/react` exports `useWatchedProjection` and `WatchedProjection`
  for components that follow a materialised projection as their parameters change.

- `clerkenwell-session::announce_store_changes` turns saved changes to selected
  entities into numbered announcements for store-backed projections.

- `ProjectionServer::try_serve_frames` admits authenticated text-frame sessions alongside
  WebSockets. Disable the default `websocket` feature to build the server without axum.
  `@clerkenwell/client` exports `FrameSocket`, `FrameTransport` and `FrameSession` for hosts
  that supply the connection.

### Fixed

- After a failed reconnect, a projection watch delivers its held snapshot when the
  server confirms it is up to date.

- `cargo fmt` preserves the generated Rust model in edition 2024 crates, so
  `clerkenwell-codegen --check` passes after formatting.

## 0.19.1

### Fixed

- A browser application can start a collaboration replica under Vite's development server with its default configuration.

## 0.19.0

### Added

- The five filesystem and workspace crates from [Walthamstow v0.15.0](https://github.com/thirtytwobits/walthamstow/tree/50aaf93c94d008dce436e72ad82f7c425f8e3f57)
  join the Clerkenwell workspace. Take the `walthamstow-*` and `clerkenwell-*` crates
  from the same Clerkenwell tag. Their Rust package names and filesystem formats are preserved.

## 0.18.0

### Breaking

- Clerkenwell builds on Clapham 0.9.0. A host that also depends on Clapham takes the `v0.9.0` tag;
  Cargo treats each Git tag as a separate `clapham` crate.

## 0.17.0

### Breaking

- Clerkenwell builds on Clapham 0.8.0. A host that also depends on Clapham takes the `v0.8.0` tag;
  Cargo treats each Git tag as a separate `clapham` crate.

### Fixed

- Clerkenwell takes `jsonschema` 0.61.

## 0.16.0

### Breaking

- Clerkenwell builds on Clapham 0.7.0. A host that also depends on Clapham takes the `v0.7.0` tag;
  Cargo treats each Git tag as a separate `clapham` crate.

## 0.15.0

### Breaking

- Clerkenwell takes Loro from its upstream releases: `loro` 1.19.1 from crates.io and
  `loro-crdt` 1.19.1 from npm, which carry the undo metadata fix (#37). A workspace that builds
  Clerkenwell's crates needs no `[patch.crates-io]` override for `generic-btree`; remove it. A
  workspace that also depends on `loro` from crates.io takes 1.19.1.
- `schemaImports` imports the definitions a definition reaches, and only those. A definition
  that used an imported type without referencing it references it.
- A schema import converts what serde and `schemars` write: nullable values, string enums
  written as `oneOf` constants, externally tagged unions, objects that leave `additionalProperties`
  undeclared, and the 64-bit, pointer-sized and float formats. `docs/schema-types.md` lists the
  conversions and the refusals.
- An optional member whose values include `null`, `json` members among them, keeps an absent
  member apart from `null` in Rust through `clerkenwell_schema::present`.
- A variant of an internally tagged union may be open; Rust generates it as a struct named after
  its union and tag.

### Added

- The definition subset admits `null`: the `null` type, `null` in a type union, and `anyOf`
  pairing a schema with `{"type": "null"}`.
- Externally tagged unions: a `oneOf` map without `discriminator` or `type`, with `enum` listing
  its unit variants.
- `enumDescriptions` describes a string enum's values.
- A `$defs` entry may be a scalar, a nullable schema or an array, generated as an alias.
- `clerkenwell_schema::present`.

### Fixed

- A text field write that Loro refuses returns `CollaborationReplicaError::Update` with Loro's
  error.
- The lockfile takes `url` 2.5.9 for RUSTSEC-2026-0592, a stack overflow in `Url::origin()`.
- `clerkenwell-store` times change events with `jiff` in place of `chrono`, which is unmaintained
  (RUSTSEC-2026-0543).

### Documentation

- `docs/schema-types.md` lists the schema subset, each type's bindings and the import conversions.

## 0.14.0

### Breaking

- Clerkenwell builds on Loro 1.17.1: `loro-crdt` 1.17.1 with the undo metadata fix proposed as
  loro-dev/loro#1253, from `thirtytwobits/loro` at `704cfb2b`. A workspace that builds
  Clerkenwell's crates sets its `generic-btree` override to that revision.
- Clerkenwell builds on Clapham 0.6.0, on rmcp 3.9.0. A host that also depends on Clapham takes the
  `v0.6.0` tag; Cargo treats each Git tag as a separate `clapham` crate.

## 0.13.0

### Breaking

- The crates need Rust 1.95 or later.
- Clerkenwell builds on Clapham 0.4.0. A host that also depends on Clapham takes the `v0.4.0` tag;
  Cargo treats each Git tag as a separate `clapham` crate.

## 0.12.0

### Breaking

- Clerkenwell builds on Clapham 0.3.3. A host that also depends on Clapham takes the `v0.3.3` tag;
  Cargo treats each Git tag as a separate `clapham` crate.

## 0.11.1

### Added

- Every crate declares Rust 1.88 as its minimum supported version.

### Documentation

- `RELEASING.md` holds the release procedure the London Project shares among its pieces.

## 0.11.0

### Breaking

- `GeneratedMutationSpec` and `GeneratedCommandSpec` carry `params_schema` and `result_schema`,
  and `GeneratedProjectionSpec` carries `params_schema` and `snapshot_schema` (#100). Each is a
  JSON Schema document as JSON text: the definition's schema, with the `$defs` entries it
  reaches. A `"type": "json"` schema is written as a schema without `type`, and a tagged union
  as a `oneOf` array whose variants each require the discriminator as a `const` of their tag.
  The generated Rust model holds each document in a constant such as
  `NOTE_CREATE_MUTATION_PARAMS_SCHEMA`.
- `clerkenwell-codegen` refuses:
  - a projection, mutation or command whose name, after the definition's `namespace` and a `.`,
    is not 1 to 128 ASCII letters, digits, `_`, `-` and `.`;
  - a projection, mutation or command whose `params` references a schema that is not of type
    `"object"`.
- `ProjectionRegistry::new` takes the definition's `namespace` first, and
  `ProjectionRegistry::namespace` returns it (#43). The generated Rust model names it as the
  constant `NAMESPACE`.
- `CollaborationDocumentRead` carries `accepted_frontier_base64`, the frontier a text edit names
  as the state it read (#43).
- Each projection, mutation and command in a definition declares a `description`, what it does
  for a caller deciding whether to call it; `clerkenwell-codegen` refuses one that is missing or
  blank (#43). `GeneratedProjectionSpec`, `GeneratedMutationSpec` and `GeneratedCommandSpec`
  carry it as `description`.

### Added

- `CollaborationService::edit` and `edit_text` write a principal's edit under a peer allocated
  to it, and commit it through `import` (#43):
  - `edit` takes a `CollaborationDocumentEdit`, the whole document edited from the one read at
    an etag, and writes the operations between the accepted document and it, fenced on the etag.
    A document changed since is refused as a `collaboration_revision` conflict carrying the
    accepted document and its etag.
  - `edit_text` takes a `CollaborationTextEdit`, a replacement of the text one text field held
    at a frontier, fenced on the frontier, so edits made since merge with it. Text other than
    what the field held is refused as `collaboration_text_mismatch`.
  - A retry of an edit the document still retains, by the principal that made it under the same
    operation id, is answered as a duplicate with the result it was accepted with, whether it
    arrives after the edit was accepted or while the edit is being committed. An operation id
    another principal's retained operation holds is refused as
    `collaboration_operation_id_collision`.
  - An edit the store refuses is audited as a refused import, whether it is refused while its
    operations are prepared or when they are imported.
- `ProjectionServer::mutate` and `ProjectionServer::command` make a mutation, and run a command,
  as a principal, and publish its change to every connection (#43). Each returns the result as
  the caller's `encode` writes it, with the number of the modification it saved. A command takes
  one of the server's command permits, is refused as `rate_limit` beyond them and as
  `interrupted` once the server is shutting down, and runs on when its caller stops waiting for
  it.
- `clerkenwell_session::run_mutation` makes a mutation as a principal without a connection, as
  `run_command` runs a command.
- `AuthoringStates::entity` names a collaborative entity's plan, and `AuthoringStates::route` the
  store that keeps one of its documents (#43).
- `GeneratedTransportValue`, which the generated `ProjectionTransportSnapshot`,
  `ProjectionTransportMutationResult` and `ProjectionTransportCommandResult` implement: `value`
  is the snapshot or result without the tag that names its entry (#43).
- `clerkenwell-ops` contributes Clerkenwell's operations to Clapham 0.3.2 (#43):
  - `contribute(server, host)` contributes, for a running `ProjectionServer`, the `clerkenwell`
    namespace's document and recovery operations over its stores, and one operation per
    projection, mutation and command of its definition, under the definition's namespace. An
    entity's authoring state and import mutation carry encoded replica updates, so neither is an
    operation. `contribute_held(authoring, host)` contributes the recovery operations to a
    process that holds the workspace.
  - Each operation runs as the principal `OperationsHost::principal` maps the caller's verified
    grant to, and refuses a grant it maps to none as `unauthenticated`. Edits are judged by
    `OperationsHost::validate`.
  - Each document operation names a resource policy of its own name, which
    `document_policies(check)` makes from one check over a `DocumentScope`; a composition that
    does not register them is refused.
  - Refusals carry the store's or the server's code, under Clapham's categories.
  - `DOCUMENT_RESOURCE` offers `clerkenwell.document.get` as the MCP resource template
    `clerkenwell://{entity}/{id}{?store*}`.
  - `examples/operations` serves the operations over a store of tasks as Clapham's reference
    process protocol describes, and runs every one through Clapham's conformance harness from
    one stored seed.
- `Conformance::document_types` checks documents with the project's `tsc` program, so it runs in
  a project on TypeScript 7 as well as 5.

### Fixed

- `CollaborationService::import` answers a retry of an operation the document retains as a
  duplicate with what the operation left, whatever has been accepted since. The etag fence, the
  field conflict policy and the application's validator judge an operation when it is first
  accepted, and do not judge its retry.

## 0.10.0

### Breaking

- The generated Rust model writes each record field as `BTreeMap<String, T>` and each record
  `$defs` entry `Name` as `RecordMembers<NameConstraints, T>`, a map that dereferences to
  `BTreeMap<String, T>`, so a record serialises its keys in key order (#88). `NameConstraints`
  names the validation keywords and `default` of the record's values (#92). The model imports
  `BTreeMap`, and `clerkenwell-codegen` refuses a `$defs` entry that generates that name or a
  record's `NameConstraints`.
- The generated Rust model re-exports `clerkenwell-schema`'s `OtherMembers`, `DeclaredMembers`,
  `DeclaredMemberError`, `RecordMembers`, `RecordConstraints`, `SchemaConstraint` and
  `SchemaConstraintValue` (#89), and `clerkenwell-codegen` refuses a `$defs` entry that generates
  one of those names.
- `clerkenwell-codegen` refuses:
  - `required` on a record, and a tagged-union variant whose `additionalProperties` is a schema;
  - `properties`, `additionalProperties` and `required` on a schema that is not an object, and
    `items` on one that is not an array;
  - a keyed sequence whose items are not closed objects;
  - a `$defs` entry whose chain of references returns to itself;
  - a primitive union's `minimum`, `maximum`, `minLength` or `const` that none of its types
    admits;
  - a `const` that does not meet its schema's bounds, and a numeric `const` an `i64` does not hold
    where only an integer type holds it;
  - a string enum two of whose values generate one Rust variant, or none of whose values meets
    its bounds;
  - an object two of whose members generate one Rust field, and a tagged union two of whose
    tags generate one Rust variant (#78);
  - a collaboration field holding an object whose codec is not `structuredJson`, or
    `propertyText` for a closed object;
  - a collaboration field whose `value.schema` does not resolve to the `$defs` entry the entity
    schema declares at its path, or, for a `structuredList`, to the `$defs` entry of one item of
    the array there (#80).
- Envelope format 5 records each document's incarnation (#96). `clerkenwell-store` refuses an
  envelope in format 4 as corrupt.
- `CollaborationService::authoring_state` takes what the peer holds as a `CollaborationHeld`: an
  accepted frontier, or a version (#96). A version is answered with the operations it lacks, and
  a version of another incarnation with every operation and `replaces_held`.
- `CollaborationService::bootstrap_update` takes the incarnation of the history it is given, as
  read from another store that holds it; `None` gives the document a new one (#96).
- `CollaborationService::delete` returns the version it removed (#96).
- `CollaborationReplicaError` gains `InvalidVersion`, for a version naming a counter no operation
  reaches (#96).

### Added

- `CollaborationVersion`: a document's incarnation, and for each peer the counter after its last
  accepted operation (#96). `covers` says whether one version holds every operation another
  holds, and is never true across incarnations. A document gets a new incarnation when it is
  created and when a migration rewrites it. `CollaborationDocumentSummary`,
  `CollaborationImportResult` and `CollaborationAuthoringState` carry the version.
- `CollaborationReplica::version_of_update` reads the version an update reaches, and
  `export_update_since_version_base64` exports the operations a peer holding a version lacks,
  whatever peers the version names (#96).

- An object schema may declare `properties` beside a typed `additionalProperties`: an open
  object (#89). Each declared member must be a value of the `additionalProperties` schema. The
  generated Rust struct holds the other members in a flattened `other_members:
  OtherMembers<Self, T>`, which refuses a declared member's name and carries the other members'
  validation keywords and `default` into the derived `schemars` schema, and the generated TypeScript
  type declares the others with an index signature, whose values may be `undefined` as an optional
  member's may. Schema imports carry the shape. A collaboration field stores an open object whole, and a collaborative
  entity's schema is a closed object.

### Fixed

- Generated fixtures keep each value's `const`, meet its `minimum`, `maximum` and `minLength`,
  and take an enum value, and a union member, that meets them; an integer fixture is one an `i64`
  holds. Generation refuses a string schema whose `minLength` exceeds the 1048576 characters a
  fixture string holds.
- The schema derived for a `$defs` string enum or primitive union carries its validation keywords
  and `default`.
- The schema derived for a record, a `$defs` entry or a record-valued property, carries the
  validation keywords and `default` of its values, within array items and nested records at any
  depth (#92).
- The generated Rust model boxes a field whose type holds its own struct again without an
  indirection, through an alias or another struct, and writes a numeric bound at the edge of `i64`
  as the integer it is.
- The generated Rust model writes its strings as Rust string literals, control characters
  included, and each number as a literal of a type that holds it.
- A `default` beside a reference is checked against the schema its chain of references ends at.
- The generated Rust model declares the helper enum of an inline string enum within a property's
  or record's array items and record values, at any depth, and each helper enum carries its
  schema's validation keywords and `default`.

## 0.9.0

### Breaking

- `ProjectionErrorCode` gains `cancelled`, for work stopped on purpose before it finished, and
  `interrupted`, for work the server program stopped, as when it shuts down (#86). Only
  `interrupted` is retryable. `clerkenwell-axum` answers them with JSON-RPC errors `-32002` and
  `-32003`, and `@clerkenwell/client`'s `ProjectionErrorCode` names both.
- `ProjectionServer::shut_down` stops a `clerkenwell-axum` server in order. It refuses every
  command from then on as `interrupted` and every upgrade with `503 Service Unavailable`, waits
  for each running command to be answered on its connection, then sends every connection a
  Close frame, and resolves once the last connection has ended. The shutdown goes on when its
  future is dropped.

### Fixed

- A request whose host panics is refused as `internal_error`, addressed to its operation, and
  its connection keeps serving, as a command's already did.

## 0.8.0

### Breaking

- A definition may declare `commands` (#81). Each names its `params` and `result` in `$defs`
  and may list the entities it `touches`. Projection, mutation and command names share one
  namespace. `clerkenwell-codegen` refuses a command that touches an unknown or read-only
  entity, and a `$defs` entry that generates a name the command bindings use. The normalised
  definition always carries `commands`.
- The generated Rust model emits `CommandName`, `COMMAND_NAMES`, a `<NAME>_COMMAND` constant
  for each command, `ProjectionTransportCommandResult`, tagged by `command`, and
  `GENERATED_COMMAND_SPECS`. `clerkenwell-schema` exports `GeneratedCommandSpec`.
- The generated TypeScript module emits `CommandName`, `COMMAND_NAMES`, a `<NAME>_COMMAND`
  constant for each command, `CommandParamsByName`, `CommandResultByName`,
  `ProjectionTransportCommandResult` and `COMMAND_EFFECT_PLANS`. `GeneratedProjectionModel`
  gains `commands`.
- The session protocol's requests are named as requests, in Rust, in `@clerkenwell/client` and
  in the wire record's schema titles. `ProjectionCommand` is `ProjectionRequest`, and
  `ProjectionSubscribeCommand`, `ProjectionResyncCommand`, `ProjectionUnsubscribeCommand` and
  `ProjectionMutationCommand` are `ProjectionSubscribeRequest`, `ProjectionResyncRequest`,
  `ProjectionUnsubscribeRequest` and `ProjectionMutationRequest`. No field on the wire changes.
- The session protocol serves `projection.command`. Its params are `ProjectionCommandRequest`:
  `command`, `params` and an optional `operation_id`. Its result is `ProjectionCommandAccepted`:
  the `operation_id`, the `revision` the command's effects reach on its connection, and the
  host's `result`. A refusal is addressed to the operation `command`. `ProjectionErrorCode`
  gains `unknown_command` and `unsupported_command`, which `clerkenwell-axum` answers with
  JSON-RPC error `-32602`.
- `ProjectionHost` requires `CommandResult`, `command` and `command_patch`. After a command,
  every subscription to a projection that reads an entity the command touches, on every
  connection, takes the patch `command_patch` returns. `ProjectionRegistry::new` takes the
  commands after the mutations. `Accepted` replaces `AcceptedMutation`, so
  `ProjectionReply::accepted`, `publish` and `clerkenwell-axum`'s publications carry a mutation
  or a command. `ProjectionSubscriptions::mutation_revision` is `change_revision`.
- `ProjectionClient.projectionCommand(command, params, { operationId })` runs a command and
  resolves with its result, typed by the model. `ProjectionModel` requires `commands`.
  `@clerkenwell/client` exports `PROJECTION_COMMAND_METHOD`, `ProjectionCommandRequest`,
  `ProjectionCommandAccepted`, `CommandContract`, `CommandName`, `CommandParams`,
  `CommandResult` and `ProjectionTransportCommandResult`. `ProjectionErrorCode` and
  `ProjectionErrorEnvelope.operation` take the command refusals and operation.
- `clerkenwell-axum` runs each command while its connection serves the connection's other
  requests and updates; every other request is served in the order it arrives. Every
  connection takes the same publications in the same order: each mutation's and command's
  change, and each change the application announces or its stores make. A connection answers a
  command by its id at the command's place among them, once its host has returned, followed by
  the updates the command sends its own connection. A command still running when its connection
  closes runs on, and its change reaches every other connection. A command whose run ends
  without a result is refused with `internal_error`.
- `ProjectionServer::new` takes `command_limit`: the most commands that run at once, across
  every connection. A command beyond them is refused with `rate_limit`. Its `publication_window`
  counts every publication.
- `clerkenwell-session` exports `decode_request`, `run_command`, `publish_command`,
  `command_reply` and `RanCommand`, for a transport that runs a connection's commands alongside
  its other requests. `run_command` reads and changes no subscription.
- An application announces a change it makes outside any request, such as a command's progress
  while it runs, on an `AnnouncementFeed` it owns, naming the entities the change touches.
  `ProjectionHost` requires `Announcement` and `announcement_patch`, and names its feed through
  `announcements`. Every subscription to a projection that reads a touched entity, on every
  connection, takes the patch `announcement_patch` returns. `clerkenwell-session` exports
  `AnnouncementFeed`, `Announced`, `deliver_announcement` and
  `ProjectionRegistry::entities_affect_projection`.
- A command's caller takes every change the command announced, and every change its stores
  made, before the command's response.
- A host numbers each modification behind its projections from the `ModificationCounter` it
  names through `ProjectionHost::modifications`, taking the number while holding whatever keeps
  a snapshot from reading the data it saves (#84). `snapshot` returns a `NumberedSnapshot`: the
  snapshot and the number of the last modification it holds. `mutate` and `command` return
  `Modified`: the result and the number of the modification its updates describe, or `None`.
  `AnnouncementFeed::announce` takes the announced modification's number. `Accepted`,
  `RanCommand` and `Announced` carry the number, and `ProjectionSubscription` carries `through`,
  the number of the last modification its snapshot holds. `ProjectionSubscriptions::insert`,
  `accept_subscription` and `resync` take it.

### Fixed

- A subscription to a projection its host serves is sent each modification once: none its
  snapshot already holds (#84). A mutation, command or announcement could reach a subscription
  whose snapshot was read after the modification was saved, and apply it twice.
- A `clerkenwell-axum` connection that falls behind skips every publication it missed once it
  has been resent its snapshots. It delivered the publications still queued after the
  snapshots, which could regress a projection or apply a patch twice.

## 0.7.0

### Breaking

- A TypeScript replica reads and writes a collaborative document as the application's schema
  spells it, at every depth and in both directions (#77). `@clerkenwell/client` respelled each
  member name a field path declares, and each key of a structured list's entries, from
  snake_case to camelCase when it materialised a document, and back when it wrote one. The
  documents a replica materialises, takes, validates and judges against conflict policy, and
  the paths its errors name, are in the schema's spelling.
- The generated TypeScript module declares `CollaborationDocument<TEntity>` in place of
  `Client<Name>` and `CollaborationClientDocument<TEntity>` (#74). It names each collaborative
  entity's document as a replica holds it: the entity's generated document type, through
  `CollaborationReplicaDocument<TDocument, TPath>`, which `@clerkenwell/client` exports and
  which makes the member at each dotted path of `TPath` optional. The paths are those at which
  a replica may leave out a member the schema requires: a `derivedIdentity` member outside
  keyed items, every `derivedRevision` member, an object member no field beneath which is in
  every document, and an object member no field lies beneath at all.
- `clerkenwell-codegen` drops its refusals of an ambiguous client spelling. It refuses a
  `$defs` entry that generates `CollaborationDocument` or any name the generated bindings
  import: each name the TypeScript module binds from `@clerkenwell/client`, each
  `clerkenwell_schema` item the Rust model re-exports, and `Deserialize`, `Serialize`,
  `JsonValue` and `HashMap`. The collaboration fixtures drop `clientDocument`; both replicas
  take `wireDocument`.
- `clerkenwell-conformance` removes `check_client_naming`. `Conformance::client_document_types`
  is `Conformance::document_types`, which checks each document TypeScript materialises against
  its entity's `CollaborationDocument`. `Conformance::seeding` and
  `Conformance::fixture_operations` require each replica to materialise the fixture document,
  and the document after each fixture edit, as the wire document a replica holds of it: less
  each optional member whose value is empty, unless it stores a structured map or document,
  and with each member a present object requires restored to its codec's empty form.

### Fixed

- A structured-list entry key spelled with an upper-case letter, such as `fileName`, is written
  back as spelled. `@clerkenwell/client` wrote it back as `file_name`.
- `@clerkenwell/client` holds a member named `__proto__` as a document member, whether a field
  path names it or a structured document or keyed item holds it as data. It reads only a
  document's own members and defines each member it writes, so no name reaches what an object
  inherits.

## 0.6.0

### Breaking

- `clerkenwell-schema` owns the authoring state's wire types: `AuthoringState`,
  `AuthoringStatePatch`, `AuthoringStatePatchKind`, `AuthoringPeerBlock` and
  `CollaborationExchangeMode` (#73). It depends on serde and schemars. Generated Rust
  re-exports these types, where it declared `AuthoringState`, `AuthoringStatePatch`,
  `AuthoringPeerBlock`, `AuthoringStateExchangeModes` and `AuthoringStatePatchKind` of its own:
  `schema_version` and `index_bits` are `u32`, and `exchange_modes` holds
  `CollaborationExchangeMode` values.
- `clerkenwell_session::AuthoringState` and `clerkenwell_session::AuthoringPeerBlock` are
  removed; the session delivers `clerkenwell_schema`'s types. Its wire record adds the
  authoring-state patch, and the authoring state and its peer block refuse members they do not
  declare. A patch's `state` is absent or an authoring state, never `null`.
- `clerkenwell_store::CollaborationExchangeMode` is removed; `CollaborationImportRequest` takes
  `clerkenwell_schema`'s. `CollaborationAuthoringState::into_authoring_state` gives a read as an
  authoring state delivers it to the writer of a `PeerBlock`.
- The generator declares `CollaborationExchangeMode` beside the authoring state, and a
  definition may reference it but not declare it. The authoring state's `schema_version` and
  `index_bits` carry the bounds of `u32`.
- `@clerkenwell/client` exports `AuthoringState`, `AuthoringStatePatch`, `AuthoringPeerBlock` and
  `CollaborationExchangeMode`, and generated TypeScript re-exports them where it declared its
  own. Replicas take an `AuthoringPeerBlock`, and `@clerkenwell/client/replica`'s
  `CollaborationPeerBlock` is removed. `AuthoringExchangeMode` is a `CollaborationExchangeMode`
  or `optimisticDocument`.
- `clerkenwell-codegen` refuses a definition whose client spelling is ambiguous: an object two
  of whose members client documents spell alike, or a member one field holds in wire spelling
  while another respells it differently. It refuses a `$defs` entry named as a client document
  type.
- `clerkenwell-conformance` adds `Conformance::client_document_types`: TypeScript materialises
  each fixture document, and the document after each fixture edit, and the TypeScript compiler
  checks each against its entity's client document type. It needs `typescript` installed in the
  project it runs in.

### Added

- The generated TypeScript module declares `Client<Name>` for each `$defs` entry a
  collaborative document holds in client spelling, and `CollaborationClientDocument<TEntity>`
  for each collaborative entity's document (#74). A member stored whole as a structured map, a
  structured document or property text has its wire type. A `derivedIdentity` member at the
  document root, and every `derivedRevision` member, is optional: a replica does not always
  materialise them. So is an object member no field beneath which is in every document, since a
  replica writes an object only beneath a field it writes.

### Fixed

- `@clerkenwell/client` respells the keys of a structured list's entries at every depth. An
  object in an array nested in an array kept its wire spelling.
- The collaboration fixtures' `clientDocument` keeps the wire spelling of structured maps,
  structured documents and property text, as a replica does, and `clerkenwell-conformance`
  respells a structured list's entries at every depth.
- The collaboration fixtures keep the enum values and union tags inside structured values, and
  the fixture scalar edit writes a value of its field's type.

## 0.5.0

### Breaking

- `@clerkenwell/client` exports `Timers` and `PLATFORM_TIMERS`. `RpcSocket`,
  `subscribeProjection` and `watchProjection` take `timers`, the `Timers` they wait by: when a
  socket reopens, and when a wait for a first snapshot gives up. `PLATFORM_TIMERS`, the
  platform's timers and clock, is the default.

## 0.4.1

### Fixed

- Generated Rust schema bounds use a numeric suffix when an integer exceeds `i32`.
  Unsigned 32-bit contracts compile with their full range.

## 0.4.0

### Breaking

- `clerkenwell-codegen::Config` adds `schema_imports`. `Definition::load_with_schemas`
  composes JSON Schema bundles from explicit paths before validating the definition.

### Added

- Generator configuration accepts `schemaImports`, resolved beside the configuration file.
  Imported definitions have one owner; duplicate names and unsupported constraints are refused.
- Named string enums, reference annotations, numeric bounds and tagged object unions from
  JSON Schema are represented in the generated contract.

## 0.3.1

### Fixed

- `clerkenwell-codegen` emits the Rust enum of a string-enum property, or of an array of one,
  inside a tagged-union variant (#64). It named the enum and never declared it, so the generated
  crate did not compile. A variant's enum is named after its union, its tag and its property, so
  two variants' properties of one name stay distinct.

## 0.3.0

### Breaking

- `clerkenwell-store` reads and writes envelope format `ENVELOPE_VERSION` alone and refuses an
  envelope in any other format as corrupt. `CollaborationService::upgrade_envelope`,
  `upgrade_envelope_bytes`, `RetiredEnvelopeFields` and
  `CollaborationDocumentSummary::envelope_version` are removed.
- `clerkenwell-store` keeps envelopes only through the `CollaborationStoragePort` the application
  implements, and depends on no file system. `LocalFileCollaborationStorage` is removed, and
  `CollaborationService::new` takes the port and a change source in place of a directory; it
  replaces `CollaborationService::with_storage`.
- Every change names its principal. `clerkenwell-events` adds `Principal`; a `ChangeEvent`'s
  `actorid` and `actorkind` are required, and `ChangeEvent::new` takes the actor. A
  `CollaborationImportRequest` carries its `actor`, its `peer_nonces` and an optional `intent`;
  `CollaborationService::delete` and every recovery request take the principal that made it.
  The store's own writes are made by a `System` principal named after the store.
- A writer writes a document's operations under a block of peers the store set allocates it.
  `CollaborationStores::new` and `CollaborationService::new` take a `PeerKey`, and
  `CollaborationService::allocate_peers` allocates a `PeerBlock`. An import holding operations
  under a peer no nonce of its request names for its actor is refused as
  `collaboration_peer_not_allocated`, and a commit adding operations under a peer bound to
  another principal as `collaboration_peer_bound`. `CollaborationReplica::from_document` and the
  text preparations take the peer they write under.
- Envelope format 4 records the principal and intent of each retained operation and the
  principal each peer is bound to. An envelope whose checkpoint holds operations of an unbound
  peer is corrupt. `CollaborationService::attribution` reads who made a document's operations.
- One audit stream replaces the recovery audit. `CollaborationAuditRecord` names its actor and
  holds a recovery request or a refused import; the storage port's `append_audit`, `audit` and
  `discard_audit_before` replace `append_recovery_audit` and `recovery_audit`, and
  `CollaborationService::audit` answers a `CollaborationAuditQuery`.
- A collaborative field may judge a kind of writer by another policy than its own: the
  definition's `writers` maps a kind to a policy, `GeneratedCollaborationFieldSpec::writers`
  carries it, and creating a document judges the creator's kind. `conflicting_field_paths` and
  the replica's policy checks take the writer's kind; `creation_conflicting_field_paths` judges a
  creation.
- `ProjectionSubscriptions::new` takes the connection's principal, `ProjectionHost::mutate` is
  given it, and every `AuthoringState` carries a `peer_block`. `ProjectionServer::router` takes
  the function that authenticates each connection, and refuses one it names no principal for.
- `@clerkenwell/client`: `CollaborationReplica.from` and `CollaborationDrafts`' constructors take
  a `CollaborationPeerBlock`; forks, text bindings and views write under its later peers, and
  `peerNonces()` names the blocks an import carries. A `CollaborationTextView` takes its view's
  `peer`. Persisted draft operations record `peer_nonces`. `conflictingFieldPaths` takes the
  writer's kind, and `creationConflictingFieldPaths` judges a creation.
- An import never adds a root to a document's history. `CollaborationReplica` refuses an update
  holding a root it lacks with `CollaborationReplicaError::UnrelatedHistory`, and the store refuses
  such an import with its resynchronisation refusal. That refusal carries `code: "conflict"` and
  `conflict_kind: "collaboration_resync_required"`, so it reaches a client through the session
  protocol.
- An authoring state carries `replaces_held`: the store answered a frontier that is not of the
  document's history with every accepted operation, which replace what the client holds.
- `@clerkenwell/client`: a `CollaborationReplica` refuses an update holding a history built apart
  from its own with `CollaborationUnrelatedHistoryError`. `AuthoringRuntime.replaceHistory`
  replaces a session's replica with one of the store's history, and a rejection whose category
  is `collaboration_resync_required` holds the session as `resyncRequired` until it does.

### Fixed

- A client whose document was re-seeded no longer doubles every text field or sends its earlier
  history to the store (#49). The store refuses that history, tells the client its state
  replaces what it holds, and the client replaces its replica: it takes the store's document,
  keeps unsent edits made from that document, and holds any others for recovery.
- `AuthoringRuntime.ensureController` no longer drops a session's pending work when the controller
  it attaches holds a draft or records operations but takes no documents, and its replica cannot
  take the work: the replica lacks the history the recorded operations extend, or there are none.
  The session is held as `recoveryRequired` with its draft and recorded operations as they were,
  so a replica holding that history restores them; discarding releases it.
- `disconnectAuthoringSession` leaves a blocked session blocked. It made one readable, which
  dropped it from persistence when nothing was queued and unblocked it on reconnect.
- `Cargo.lock` resolves `yoke-derive` 0.8.4. Crates.io yanked 0.8.3, the version 0.2.0 resolves,
  and `cargo install --locked` warned of it on every install of the generator (#33).

## 0.2.0

### Breaking

- The session protocol's wire types in `clerkenwell-session`, and `CollaborationExchangeMode` in
  `clerkenwell-store`, derive schemars' `JsonSchema`.
- `clerkenwell-session` and `clerkenwell-axum` record the protocol's wire form in
  `wire-protocol.json`, a contract a patch release may not change. Their `testing` features
  build the records.

### Changed

- `clerkenwell-axum` writes its JSON-RPC frames from typed values. The frames carry the same
  members and values; `jsonrpc` and `id` now come before `result` or `error`.

## 0.1.0

The first release.

- Crates, taken from this repository at the tag: `clerkenwell-schema`, `clerkenwell-doc`,
  `clerkenwell-session`, `clerkenwell-axum`, `clerkenwell-events`, `clerkenwell-store`,
  `clerkenwell-codegen` and `clerkenwell-conformance`.
- npm packages, attached to the release: `@clerkenwell/client` and `@clerkenwell/react`.
- Loro: the `loro` crate and the `loro-crdt` package from the release pair `loro-release.json`
  records.
