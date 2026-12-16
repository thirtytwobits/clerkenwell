# Concepts

## The life of an edit

An edit to a collaborative document starts in one writer's replica and ends in the replica of
every writer that follows the document. A server holds the accepted document in a store, and a
writer changes the accepted document only through an import. [Terms](#terms) defines each term
this section uses, and [Getting started](getting-started.md) runs each step against an example
application.

### The writer reads the document

The application authenticates each connection and names its principal: an identity and its
kind, which is `human`, `agent`, `service` or `system`. Every later step judges and records the
edit under that principal.

The writer subscribes to the document's authoring state. The snapshot carries:

| Member | Holds |
|---|---|
| `update_base64` | the accepted document as operations a replica takes |
| `accepted_frontier_base64` | the frontier of the accepted document |
| `etag` | the etag of the accepted document |
| `schema_version` | the version of the plan the operations are written in |
| `peer_block` | a new block of peers allocated to the principal for the document |

The writer builds a replica from the operations and the entity's generated plan. A subscription
that stays open receives, after each accepted import, the operations its replica does not hold.

The base of a peer block is a keyed hash of the principal, the document and the block's nonce,
so the store names a principal's block without writing anything. The writer chooses the low bits
of each peer in the block, one value for each replica it writes from.

### The writer edits its replica

The writer changes the document in its replica. The replica executes the plan to write each
changed field into the field's container, and records the change as operations under a peer of
the writer's block. A change to a text field is recorded as the insertions and deletions between
the two texts, so a concurrent change to the same text merges with it.

### The writer sends an import

The writer calls the entity's import mutation with the operations the edit recorded:

| Parameter | Holds |
|---|---|
| `operation_id` | an identity the writer chooses for the import and sends again on a retry |
| `collaboration_schema_version` | the schema version the replica wrote the operations in |
| `exchange_mode` | `bootstrap` to create the document, `incremental` to edit it |
| `fence` | `{"kind":"etag","expected_etag":"…"}` or `{"kind":"frontier"}` |
| `base_frontier_base64` | the frontier the operations were recorded from |
| `update_base64` | the operations |
| `peer_nonces` | the nonce of each peer block the operations are written under |

An import fenced on an etag is accepted only while the accepted document still has that etag. An
import fenced on its base frontier is accepted while its changes satisfy the conflict policy of
each field they touch.

### The store judges the import

The store judges an incremental import in this order and refuses it at the first check it
fails. Each refusal carries a `code` in its data.

1. **Schema version.** The schema version is the plan's. Otherwise the code is
   `unsupported_collaboration_schema_version`.
2. **Retry.** When the envelope still keeps an operation with the import's `operation_id` and
   the same operations, the store answers with the accepted document and `duplicate` set, and
   judges nothing further. An `operation_id` kept with other operations is refused as
   `collaboration_operation_id_collision`.
3. **History.** The operations descend from the document's history. Otherwise the code is
   `conflict` with the `conflict_kind` `collaboration_resync_required`, and the writer reads the
   authoring state again.
4. **Peers.** Each peer with new operations lies in a block that one of `peer_nonces` names
   for the principal. Otherwise the code is `collaboration_peer_not_allocated`.
5. **Etag fence.** An etag fence names the etag of the accepted document. Otherwise the code is
   `conflict` with the `conflict_kind` `collaboration_revision`, and the data holds the accepted
   document and its etag.
6. **Base frontier.** The accepted document holds the base frontier. Otherwise the refusal is
   the one of step 3.
7. **Field policies.** The store compares the document at the base frontier, the document the
   import makes of it and the accepted document. An import whose operations depend on operations
   the accepted document does not hold is refused as `collaboration_dependency_blocked`. Each
   field the import changes is judged by its conflict policy for the principal's kind:

   | Policy | Judgement |
   |---|---|
   | `merge` | accepted; both changes are kept |
   | `lastWriterWins` | accepted; the later change is kept |
   | `explicit` | refused when the accepted document changed the field after the base frontier to a value other than the import's |
   | `immutable` | refused when the import changes the value the field was created with |

   A refusal has the code `conflict` and the `conflict_kind` `collaboration_policy`. Its data
   names the fields in `conflict_paths`, and holds the accepted frontier in
   `accepted_frontier_base64` and the operations the writer lacks in `missing_update_base64`.
   A field whose `writers` policy requires `propose` of the principal's kind refuses a direct
   import with the code `proposal_required`.
8. **Validation.** The store merges the operations into a copy of the accepted replica and
   gives the application's validator the document that results and the accepted document. The
   validator accepts the document or returns the application's own refusal.
9. **Peer binding.** The envelope binds each peer to the principal whose import first wrote
   operations under it. An import with new operations under a peer bound to another principal is
   refused as `collaboration_peer_bound`.
10. **Proposal policy.** The document's proposal policy says when an agent's direct import
    requires review: always, never, or while a human subscribes to the document. A direct import
    that requires review is refused with the code `proposal_required`.

The store records every refused import in its audit with the principal that made it. The
writer's replica keeps the refused edit.

### The store commits the import

The store builds the next envelope: the merged document as a new checkpoint, the import's
operations kept with its principal, each new peer bound to that principal, and the generation
raised by one. The store appends an event to the document's journal that names the principal,
the `operation_id`, the etag and frontier before and after, and the fields that changed.

The storage port replaces the stored envelope only if it is still the envelope the store read.
When another import was committed first, the store reads the envelope again and judges the
import from step 2. After the attempts its commit policy allows, the store refuses the import as
`collaboration_commit_contended`.

The result of an accepted import carries the `operation_id`, `duplicate` and the schema version.

### Subscribers receive the edit

The store announces the committed change. The session sends each subscription to the document's
authoring state the operations that subscription's replica does not hold, with the new accepted
frontier and etag. Each replica imports the operations, and replicas that hold the same
operations read the same document.

### A refused writer rebases

A writer refused by a field policy imports `missing_update_base64` into its replica, which then
holds both its own edit and the accepted changes. The writer sets each refused field to the
value it intends and sends a new import whose base frontier is `accepted_frontier_base64`,
under a new `operation_id`.

### An edit that requires review

A writer whose direct import is refused with `proposal_required` opens a proposal. The store
records the proposed operations under a peer allocated to the proposer, apart from the accepted
document. A principal other than the proposer accepts the proposal. A principal rejects the
proposal with a reason, and the proposer withdraws it. Accepting the proposal merges the
operations into the accepted document through steps 7 and 8 and commits the result and the
decision in one write, and the journal event names the proposer as the actor and the reviewer
in `data.accepted_by`. [Document proposals](architecture.md#document-proposals) describes the
proposal operations.

## Terms

| Term | Meaning |
|---|---|
| definition | the JSON file declaring an application's entities, projections, mutations, commands and, for each collaborative field, its storage and conflict policy |
| plan | what the generator emits from a definition for each collaborative entity; replicas execute it to read and write fields |
| replica | one writer's copy of a document, which records its edits as operations |
| projection | a named view of application state that clients subscribe to |
| modification number | the place of a modification behind a projection among all those the server saves; a subscription is sent each modification numbered after its snapshot, once |
| authoring state | the projection each collaborative entity declares: the accepted document as operations a replica takes |
| frontier | the version of a document a replica has seen, named by its latest operations |
| incarnation | one history of a document, named when the document is given it: on creation, and when a migration rewrites it |
| version | what a store has accepted of a document: its incarnation, and for each peer the counter after its last accepted operation; one version covers another of the same incarnation when it holds every operation the other holds |
| etag | a digest of a document's accepted state |
| fence | what an import names of the document its writer read: an etag, or the base frontier of its operations; the store refuses an import whose etag is not the accepted document's, and judges an import fenced on its base frontier against the operations accepted after that frontier |
| conflict policy | how concurrent changes to one field are judged: `merge` keeps both, `lastWriterWins` keeps the later, `explicit` refuses the second and names the field, `immutable` refuses any change to the value its document or keyed item is created with; a field may judge one kind of writer by another policy |
| principal | who makes a change: an identity the application authenticated, and its kind (`human`, `agent`, `service` or `system`) |
| peer block | the peers a principal's replicas write operations under, allocated by the server; an import names the blocks its operations are written under |
| envelope | the stored record of one document: a checkpoint, the operations kept since it with the principal that made each, the principal each peer is bound to, the document's incarnation and its generation |
| audit | every recovery request and refused import a store received, with the principal that made it |
| residency | the documents a store holds in memory, served while the storage confirms the stored bytes are unchanged |
| exchange mode | whether a write creates a document (`bootstrap`) or edits one (`incremental`) |
