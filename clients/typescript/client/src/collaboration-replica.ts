/**
 * Copyright (c) 2026 Scott A Dixon
 *
 * Plan-driven Loro replicas and text bindings. This module is the package's
 * only importer of `loro-crdt`, published as the `/replica` entry point so the
 * main entry never loads the CRDT runtime.
 */
import {
  Cursor as RuntimeCursor,
  decodeFrontiers,
  decodeImportBlobMeta,
  encodeFrontiers,
  LoroDoc as RuntimeDoc,
  LoroList,
  LoroMap,
  LoroMovableList,
  LoroText,
  UndoManager
} from "#replica-runtime";
import type { Cursor, ImportStatus, LoroDoc, LoroEventBatch } from "loro-crdt";
import { base64ToBytes, bytesToBase64 } from "./binary.js";
import {
  holdsKeyedItems,
  isBlobRef,
  resolveCollaborationContainer,
  type CollaborationEntityPlan,
  type CollaborationFieldPlan,
  type CollaborationPlanTextFieldPath,
  type CollaborationStorageKind
} from "./plans.js";
import { areJsonValuesEqual } from "./json-value-equality.js";
import { readTreePlaces, writeTreePlaces, type TreePlace } from "./collaboration-tree.js";
import { defineMember, ownMember } from "./members.js";
import { AuthoringResyncRequired, type AuthoringPeerBlock } from "./authoring-state.js";
import type { AuthoringSessionController, AuthoringTextStageController } from "./authoring-session.js";
import {
  validateTextEdits,
  type TextBinding,
  type TextBindingChange,
  type TextEdit,
  type TextMarks,
  type TextPlace,
  type TextSelection
} from "./text-binding.js";
import {
  applyMarkEdits,
  copyMarks,
  EMBED,
  firstLineValuesId,
  isFirstLineValueOf,
  readMarks,
  readRichText,
  richTextCharacters,
  validateMarkEdits,
  validateRichText,
  writeRichText
} from "./rich-text.js";

const STRUCTURED_MAP_PRESENCE_CONTAINER = "collaboration.structured_map_presence";
const KEYED_SEQUENCE_PRESENCE_CONTAINER = "collaboration.keyed_sequence_presence";

type DocumentObject = object;
type DocumentRecord = Record<string, unknown>;
/** Where a replica's initial state comes from. */
export type CollaborationReplicaSource<TDocument extends DocumentObject> =
  | { kind: "document"; document: TDocument }
  | { kind: "update"; updateBase64: string }
  /** A view's snapshot of a replica held elsewhere: see {@link CollaborationReplica.attachView}. */
  | { kind: "snapshot"; snapshot: Uint8Array };

/**
 * The peers a replica and everything forked from it write under: each takes
 * the next untaken peer of the newest block the replica adopted, so no two
 * write under one peer, however often a block is adopted.
 */
class PeerAllocator {
  #block: AuthoringPeerBlock;
  /** The next untaken index of each block adopted, by nonce. */
  readonly #next = new Map<string, bigint>();
  readonly #nonces = new Set<string>();

  constructor(block: AuthoringPeerBlock) {
    this.#block = block;
  }

  adopt(block: AuthoringPeerBlock): void {
    this.#block = block;
  }

  take(): bigint {
    const block = this.#block;
    const next = this.#next.get(block.nonce) ?? 0n;
    if (next >= 1n << BigInt(block.index_bits)) {
      throw new Error("Every peer of the replica's block is taken; adopt a new block.");
    }
    this.#next.set(block.nonce, next + 1n);
    this.#nonces.add(block.nonce);
    return BigInt(block.base) + next;
  }

  include(nonces: readonly string[]): void {
    for (const nonce of nonces) this.#nonces.add(nonce);
  }

  nonces(): readonly string[] {
    return [...this.#nonces];
  }
}

/**
 * An update holding a history built apart from a replica's own, such as the
 * history a re-seed leaves a client. The replica takes none of it; its owner
 * builds a new replica from the accepted state instead.
 */
export class CollaborationUnrelatedHistoryError extends Error {
  constructor(entityName: string) {
    super(`The ${entityName} update holds a history built apart from this replica's.`);
    this.name = "CollaborationUnrelatedHistoryError";
  }
}

/**
 * Refuses an update holding a root `doc` lacks: a change that depends on
 * nothing, so a history built apart from `doc`'s own.
 */
function requireRelatedHistory(entityName: string, doc: LoroDoc, incoming: LoroDoc): void {
  const held = doc.oplogVersion();
  const peers = [...incoming.oplogVersion().toJSON().keys()];
  const trimmed = incoming.shallowSinceVV();
  if (incoming.isShallow() && !peers.some(peer => (held.get(peer) ?? 0) > 0)) {
    throw new CollaborationUnrelatedHistoryError(entityName);
  }
  for (const peer of peers) {
    if ((held.get(peer) ?? 0) > 0 || (trimmed.get(peer) ?? 0) > 0) continue;
    if (incoming.getChangeAt({ peer, counter: 0 }).deps.length === 0) {
      throw new CollaborationUnrelatedHistoryError(entityName);
    }
  }
}

/** Restore the accepted history together with every operation held locally. */
function mergeSnapshot(entity: string, local: LoroDoc, snapshot: Uint8Array): LoroDoc {
  const incoming = new RuntimeDoc();
  let retained = false;
  try {
    requireImportedDependencies(entity, incoming.import(snapshot));
    requireRelatedHistory(entity, local, incoming);
    const here = local.oplogVersion();
    const accepted = incoming.oplogVersion();
    if ((here.compare(accepted) ?? -1) >= 0) return local;

    const delta = incoming.export({ mode: "update", from: here });
    const trial = local.fork();
    let compatible = false;
    try {
      const status = trial.import(delta);
      compatible = (status.pending?.size ?? 0) === 0 && (trial.oplogVersion().compare(accepted) ?? -1) >= 0;
    } catch {
      // A late writer may depend on operations below the local shallow root.
    } finally {
      trial.free();
    }
    if (compatible) {
      requireImportedDependencies(entity, local.import(delta));
      return local;
    }

    try {
      requireImportedDependencies(entity, incoming.import(local.export({ mode: "update", from: accepted })));
      if ((incoming.oplogVersion().compare(here) ?? -1) < 0) {
        throw new Error(`The ${entity} snapshot cannot replay the edits this replica holds.`);
      }
    } catch (error) {
      const root = local.shallowSinceFrontiers();
      if (root.length === 0) {
        // A full-history replica can ask from a common root operation.
        const peer = [...accepted.toJSON().keys()].find(peer =>
          (here.get(peer) ?? 0) > 0 && local.getChangeAt({ peer, counter: 0 }).deps.length === 0);
        if (peer === undefined) throw error;
        root.push({ peer, counter: 0 });
      }
      throw new AuthoringResyncRequired(bytesToBase64(encodeFrontiers(root)), error);
    }
    incoming.setPeerId(local.peerIdStr);
    retained = true;
    return incoming;
  } finally {
    if (!retained) incoming.free();
  }
}

/** An accepted update seeds the replica; otherwise the caller's initial content must. */
export function collaborationReplicaSource<TDocument extends DocumentObject>(
  entityName: string,
  document: TDocument | undefined,
  updateBase64: string | undefined
): CollaborationReplicaSource<TDocument> {
  if (updateBase64 !== undefined) {
    return { kind: "update", updateBase64 };
  }
  if (document === undefined) {
    throw new Error(`A new ${entityName} collaboration document requires initial content.`);
  }
  return { kind: "document", document };
}

export function requireCollaborationSchemaVersion(
  entityName: string,
  plan: CollaborationEntityPlan,
  actual: number
): void {
  if (actual !== plan.schemaVersion) {
    throw new Error(
      `Unsupported ${entityName} collaboration schema version ${actual}; expected ${plan.schemaVersion}.`
    );
  }
}

/**
 * A replica seeded from an update that depends on operations it lacks would
 * materialise a partial document, so the update is refused.
 */
function requireImportedDependencies(entityName: string, status: ImportStatus): void {
  if (status.pending !== null && status.pending.size > 0) {
    throw new Error(`The ${entityName} update depends on operations this replica does not hold.`);
  }
}

function sameFrontiers(
  left: readonly { peer: string; counter: number }[],
  right: readonly { peer: string; counter: number }[]
): boolean {
  const key = ({ peer, counter }: { peer: string; counter: number }) => `${peer}:${counter}`;
  const rightKeys = new Set(right.map(key));
  return left.length === right.length && left.every((id) => rightKeys.has(key(id)));
}

/** A declared text field's container, and whether its enclosing records exist. */
interface TextTarget {
  readonly available: (doc: LoroDoc) => boolean;
  readonly container: string;
  readonly field: CollaborationFieldPlan;
}

function resolveTextTarget(
  entityName: string,
  plan: CollaborationEntityPlan,
  fieldPath: string,
  identities: Readonly<Record<string, string>>
): TextTarget {
  const field = plan.fields[fieldPath];
  const template = field?.storage.container ?? field?.storage.containerTemplate;
  if (!field || field.storage.kind !== "text" || !template) {
    throw new Error(`${entityName}.${fieldPath} is not a declared collaborative text field.`);
  }
  const context = { ...identities };
  const ancestors = collaborationPlanIndex(plan).fields.filter((candidate) =>
    holdsKeyedItems(candidate.storage.kind) && fieldPath.startsWith(`${candidate.path}.*.`));
  return {
    available: (doc) => ancestors.every((sequence) => {
      const variable = sequence.storage.identityVariable ?? requiredSequenceMetadata(sequence, "identityPath");
      const identity = context[variable];
      return identity !== undefined
        && heldItemPlaces(doc, sequence, context).some((place) => place.identity === identity);
    }),
    container: resolveCollaborationContainer(template, context),
    field
  };
}

/**
 * A view of a replica held elsewhere, such as on another thread, attached with
 * {@link CollaborationReplica.attachView}.
 */
export interface CollaborationReplicaView {
  /** Every operation the replica held when the view attached. */
  readonly snapshot: Uint8Array;
  /** The peer the view writes under. */
  readonly peer: `${number}`;
  /** Takes operations the view authored. Returns whether the replica lacked any of them. */
  receive(update: Uint8Array): boolean;
  detach(): void;
}

interface AttachedView {
  readonly send: (update: Uint8Array) => void;
}

/**
 * A browser-side collaboration replica whose layout is entirely supplied by a
 * generated entity plan. {@link CollaborationDrafts} reads and writes it as an
 * application's draft.
 */
export class CollaborationReplica<TDocument extends DocumentObject> {
  private documentDirty = false;
  private readonly textBindings = new Map<string, LoroFieldTextBinding>();
  private readonly views = new Set<AttachedView>();

  /**
   * @param document The document `doc` holds. Never mutated in place: every
   * write or import replaces it, so a fork may share the reference.
   */
  private constructor(
    private readonly entityName: string,
    private readonly plan: CollaborationEntityPlan,
    private doc: LoroDoc,
    private document: TDocument,
    private readonly peers: PeerAllocator,
    private shallowSeed?: Uint8Array
  ) {}

  /**
   * A replica of an `entityName` document laid out by `plan`, seeded from
   * `source`, writing under peers of `peers`.
   */
  static from<TDocument extends DocumentObject>(
    entityName: string,
    plan: CollaborationEntityPlan,
    source: CollaborationReplicaSource<TDocument>,
    peers: AuthoringPeerBlock
  ): CollaborationReplica<TDocument> {
    const allocator = new PeerAllocator(peers);
    const doc = new RuntimeDoc();
    doc.setPeerId(allocator.take());
    if (source.kind === "document") {
      const document = validatedCollaborationDocument(plan, source.document);
      writeCollaborationDocumentChangesToLoroDoc(doc, plan, {}, document);
      return new CollaborationReplica(entityName, plan, doc, document, allocator);
    }
    const seed = source.kind === "update" ? base64ToBytes(source.updateBase64) : source.snapshot;
    requireImportedDependencies(entityName, doc.import(seed));
    return new CollaborationReplica(
      entityName,
      plan,
      doc,
      materializeCollaborationDocumentFromLoroDoc<TDocument>(doc, plan, null),
      allocator,
      doc.isShallow() ? seed.slice() : undefined
    );
  }

  /** Later forks, bindings and views write under peers of `block`. */
  adoptPeerBlock(block: AuthoringPeerBlock): void {
    this.peers.adopt(block);
  }

  /**
   * Records that this replica holds operations written under the blocks
   * `nonces` name, such as a restored draft's.
   */
  includePeerNonces(nonces: readonly string[]): void {
    this.peers.include(nonces);
  }

  /** The nonce of every block this replica's operations may be written under. */
  peerNonces(): readonly string[] {
    return this.peers.nonces();
  }

  currentDocument(): TDocument {
    this.refreshDocument();
    return structuredClone(this.document);
  }

  private refreshDocument(): void {
    this.flushTextBindings();
    if (this.documentDirty) {
      this.document = materializeCollaborationDocumentFromLoroDoc<TDocument>(this.doc, this.plan, null);
      this.documentDirty = false;
    }
  }

  private flushTextBindings(): void {
    for (const binding of this.textBindings.values()) binding.flush();
  }

  /** A stable handle to a declared text container, shared by views of this replica. */
  bindText(fieldPath: string, identities: Readonly<Record<string, string>> = {}): TextBinding {
    this.flushTextBindings();
    const target = resolveTextTarget(this.entityName, this.plan, fieldPath, identities);
    const { container } = target;
    const existing = this.textBindings.get(container);
    if (existing) return existing;
    if (!target.available(this.doc)) throw new Error(`Text field ${fieldPath} belongs to a missing record.`);
    this.doc.commit({ origin: "document" });
    const origin = `text-field:${this.textBindings.size}:`;
    // A field owns its editing/history replica. Composition can hold this view
    // at its base without delaying the resource or another field.
    const fieldDoc = this.doc.fork();
    fieldDoc.setPeerId(this.peers.take());
    const binding = new LoroFieldTextBinding(fieldDoc, fieldDoc.getText(container), {
      origin,
      field: target.field,
      container,
      available: (doc) => target.available(doc),
      publish: (update) => {
        this.doc.import(update);
        this.documentDirty = true;
        this.distribute(update, binding);
      },
      beforeEdit: () => {
        for (const other of this.textBindings.values()) {
          if (other !== binding) other.endHistoryGroup();
        }
      }
    });
    this.textBindings.set(container, binding);
    return binding;
  }

  /**
   * Fork a declared text target for explicit Save/Cancel editing.
   *
   * The branch shares the target's causal history but publishes nothing until
   * confirmation. Concurrent accepted edits merge when its incremental update
   * is imported. A deleted keyed record blocks confirmation and leaves the
   * branch open for recovery or copying.
   */
  stageText(
    fieldPath: string,
    identities: Readonly<Record<string, string>> = {}
  ): AuthoringTextStageController {
    this.refreshDocument();
    const target = resolveTextTarget(this.entityName, this.plan, fieldPath, identities);
    if (!target.available(this.doc)) {
      throw new Error(`Text field ${fieldPath} belongs to a missing record.`);
    }
    const branch = this.fork();
    const capturedFrontier = branch.acceptedFrontierBase64();
    const binding = branch.bindText(fieldPath, identities);
    let disposed = false;

    return {
      binding,
      confirm: () => {
        if (disposed) {
          throw new Error("This staged text branch is already closed.");
        }
        if (!target.available(this.doc)) {
          return {
            kind: "blocked",
            message: "The text target was deleted while this draft was open.",
            reason: "targetDeleted"
          };
        }
        this.importUpdateBase64(
          branch.exportIncrementalUpdateBase64(capturedFrontier)
        );
        return { kind: "committed" };
      },
      dispose: () => {
        if (disposed) return;
        branch.disposeTextBindings();
        disposed = true;
      }
    };
  }

  /**
   * Attach a view held elsewhere, such as a {@link CollaborationTextView} on
   * another thread. The view starts from the snapshot and edits under the
   * peer this replica gives it. `send` carries every operation this replica
   * takes from anywhere but the view: its bindings, its other views, and
   * imports.
   */
  attachView(send: (update: Uint8Array) => void): CollaborationReplicaView {
    this.flushTextBindings();
    const peer = this.peers.take().toString() as `${number}`;
    const view: AttachedView = { send };
    this.views.add(view);
    return {
      snapshot: this.doc.export({ mode: "snapshot" }),
      peer,
      receive: (update) => {
        this.flushTextBindings();
        const before = this.doc.version();
        if (this.doc.import(update).success.size === 0) {
          return false;
        }
        this.documentDirty = true;
        this.distribute(this.doc.export({ mode: "update", from: before }), view);
        return true;
      },
      detach: () => {
        this.views.delete(view);
      }
    };
  }

  /** Hands operations this replica has just taken to its bindings and views, except their source. */
  private distribute(update: Uint8Array, source?: LoroFieldTextBinding | AttachedView): void {
    for (const binding of this.textBindings.values()) {
      if (binding !== source) binding.importUpdate(update);
    }
    for (const view of this.views) {
      if (view !== source) view.send(update);
    }
  }

  /** Release editor subscriptions and views when the owning resource is closed. */
  disposeTextBindings(): void {
    if ([...this.textBindings.values()].some((binding) => binding.composing)) {
      throw new Error("Finish text composition before closing the resource.");
    }
    this.flushTextBindings();
    for (const binding of this.textBindings.values()) binding.dispose();
    this.textBindings.clear();
    this.views.clear();
  }

  /**
   * An independent replica holding the same ops and document. The fork edits
   * under the next peer of this replica's block, so nothing written to it
   * reaches this replica until the update is imported.
   */
  fork(): CollaborationReplica<TDocument> {
    this.refreshDocument();
    const doc = this.doc.fork();
    doc.setPeerId(this.peers.take());
    return new CollaborationReplica<TDocument>(
      this.entityName,
      this.plan,
      doc,
      this.document,
      this.peers,
      this.shallowSeed
    );
  }

  /** Whether every op up to `frontierBase64` is already in this replica. */
  coversFrontierBase64(frontierBase64: string): boolean {
    this.flushTextBindings();
    const version = this.doc.oplogVersion();
    return decodeFrontiers(base64ToBytes(frontierBase64)).every(
      ({ peer, counter }) => (version.get(peer) ?? 0) > counter
    );
  }

  /** Refuses an invalid document before writing anything, leaving the replica as it was. */
  replaceDocument(document: TDocument): void {
    const next = validatedCollaborationDocument(this.plan, document);
    const before = this.doc.version();
    this.refreshDocument();
    for (const binding of this.textBindings.values()) binding.endHistoryGroup();
    writeCollaborationDocumentChangesToLoroDoc(this.doc, this.plan, this.document, next);
    this.doc.commit({ origin: "document" });
    this.document = next;
    this.distribute(this.doc.export({ mode: "update", from: before }));
    this.documentDirty = false;
  }

  adoptDocument(document: TDocument): void {
    this.document = structuredClone(document);
    this.documentDirty = false;
  }

  /**
   * Imports an update and re-materialises only when it carried ops this
   * replica did not already hold. Returns whether the document changed.
   * Refuses an update holding a history built apart from this replica's with
   * {@link CollaborationUnrelatedHistoryError}, and takes none of it.
   */
  importUpdateBase64(updateBase64: string): boolean {
    return this.importOperations(updateBase64, this.doc.isShallow());
  }

  private importOperations(updateBase64: string, requireComplete: boolean): boolean {
    this.flushTextBindings();
    const update = base64ToBytes(updateBase64);
    if (decodeImportBlobMeta(update, false).mode === "shallow-snapshot") {
      const before = this.doc.oplogVersion();
      const previous = this.doc;
      const merged = mergeSnapshot(this.entityName, previous, update);
      if (before.compare(merged.oplogVersion()) === 0) return false;
      this.documentDirty = true;
      if (previous === merged) {
        this.distribute(merged.export({ mode: "update", from: before }));
      } else {
        const floor = merged.shallowSinceFrontiers();
        const floorVersion = merged.frontiersToVV(floor);
        const seed = new RuntimeDoc();
        try {
          if (this.shallowSeed) seed.import(this.shallowSeed);
          const seedToFloor = seed.oplogVersion().compare(floorVersion);
          // Keep a joined seed above the new floor: local captures descend from
          // it even when the accepted snapshot and those captures are concurrent.
          if (seedToFloor !== 0 && seedToFloor !== 1) {
            const canExportFloor = seedToFloor === -1 && (before.compare(floorVersion) ?? -1) >= 0;
            this.shallowSeed = canExportFloor
              ? base64ToBytes(this.exportUpdateBase64(bytesToBase64(encodeFrontiers(floor))))
              : update;
          }
        } finally {
          seed.free();
        }
        this.doc = merged;
        this.distribute(merged.export({ mode: "snapshot" }));
        previous.free();
      }
      return true;
    }
    const scratch = new RuntimeDoc();
    try {
      scratch.import(update);
      requireRelatedHistory(this.entityName, this.doc, scratch);
    } finally {
      scratch.free();
    }
    const before = this.textBindings.size > 0 || this.views.size > 0 ? this.doc.version() : undefined;
    const status = this.doc.import(update);
    if (status.success.size === 0) {
      if (requireComplete) requireImportedDependencies(this.entityName, status);
      return false;
    }
    this.documentDirty = true;
    // A transport message may include already-known history. Distribute only
    // the newly accepted operations and decode the wire encoding once.
    if (before) {
      this.distribute(this.doc.export({ mode: "update", from: before }));
    }
    if (requireComplete) requireImportedDependencies(this.entityName, status);
    return true;
  }

  importVersionedUpdateBase64(schemaVersion: number, updateBase64: string): void {
    requireCollaborationSchemaVersion(this.entityName, this.plan, schemaVersion);
    this.importOperations(updateBase64, true);
  }

  /** A self-contained export at the tip or at a frontier observed since this replica was seeded. */
  exportUpdateBase64(frontierBase64?: string): string {
    this.flushTextBindings();
    if (frontierBase64 === undefined) {
      return bytesToBase64(this.doc.export({ mode: this.doc.isShallow() ? "snapshot" : "update" }));
    }
    if (!this.coversFrontierBase64(frontierBase64)) {
      throw new Error(`The ${this.entityName} replica does not hold that frontier.`);
    }
    const frontiers = decodeFrontiers(base64ToBytes(frontierBase64));
    if (sameFrontiers(frontiers, this.doc.oplogFrontiers())) {
      return bytesToBase64(this.doc.export({ mode: this.doc.isShallow() ? "snapshot" : "update" }));
    }
    // The JS runtime can check out a shallow document, but cannot fork it
    // at a historical version. Replay the requested range over its seed.
    if (this.shallowSeed) {
      const branch = new RuntimeDoc();
      try {
        branch.import(this.shallowSeed);
        const range = this.doc.findIdSpansBetween(branch.oplogFrontiers(), frontiers);
        if (range.retreat.length > 0) {
          throw new Error(`The requested frontier precedes the ${this.entityName} replica's snapshot.`);
        }
        if (range.forward.length > 0) {
          const spans = range.forward.map(({ peer, counter, length }) => ({ id: { peer, counter }, len: length }));
          requireImportedDependencies(this.entityName, branch.import(this.doc.export({ mode: "updates-in-range", spans })));
        }
        return bytesToBase64(branch.export({ mode: "snapshot" }));
      } finally {
        branch.free();
      }
    }
    const fork = this.doc.forkAt(frontiers);
    try {
      return bytesToBase64(fork.export({ mode: "update" }));
    } finally {
      fork.free();
    }
  }

  exportIncrementalUpdateBase64(acceptedFrontierBase64: string): string {
    this.flushTextBindings();
    const frontiers = decodeFrontiers(base64ToBytes(acceptedFrontierBase64));
    return bytesToBase64(
      this.doc.export({
        mode: "update",
        from: this.doc.frontiersToVV(frontiers)
      })
    );
  }

  acceptedFrontierBase64(): string {
    this.flushTextBindings();
    return bytesToBase64(encodeFrontiers(this.doc.oplogFrontiers()));
  }

  /** The document as it stood at a frontier this replica holds. */
  documentAt(frontierBase64: string, revision: string | null = null): TDocument {
    if (!this.coversFrontierBase64(frontierBase64)) {
      throw new Error(`The ${this.entityName} replica does not hold that frontier.`);
    }
    const frontiers = decodeFrontiers(base64ToBytes(frontierBase64));
    if (sameFrontiers(frontiers, this.doc.oplogFrontiers())) {
      return materializeCollaborationDocumentFromLoroDoc<TDocument>(this.doc, this.plan, revision);
    }
    const shallow = this.doc.isShallow();
    const fork = shallow ? this.doc.fork() : this.doc.forkAt(frontiers);
    try {
      if (shallow) fork.checkout(frontiers);
      return materializeCollaborationDocumentFromLoroDoc<TDocument>(fork, this.plan, revision);
    } finally {
      fork.free();
    }
  }

  materializedDocument(revision = "replica:materialized"): TDocument {
    this.flushTextBindings();
    return materializeCollaborationDocumentFromLoroDoc<TDocument>(
      this.doc,
      this.plan,
      revision
    );
  }
}

/**
 * How an application's draft of a collaborative document is read from and
 * written to the document a replica holds.
 */
export interface CollaborationDraftMapping<TDocument, TDraft> {
  /** The draft `document` holds. */
  readonly toDraft: (document: TDocument) => TDraft;
  /** `current` holding `draft` in place of its own. */
  readonly toDocument: (draft: TDraft, current: TDocument) => TDocument;
}

/** A mapping for applications that draft the document itself. */
export function documentDraftMapping<TDocument>(): CollaborationDraftMapping<TDocument, TDocument> {
  return { toDraft: (document) => document, toDocument: (draft) => draft };
}

/**
 * A replica of one collaborative document, read and written as an
 * application's draft of it.
 */
export class CollaborationDraftReplica<
  TDocument extends DocumentObject,
  TDraft,
  TTextFieldPath extends string = string
> {
  constructor(
    private readonly replica: CollaborationReplica<TDocument>,
    private readonly mapping: CollaborationDraftMapping<TDocument, TDraft>
  ) {}

  currentDraft(): TDraft {
    return this.mapping.toDraft(this.replica.currentDocument());
  }

  /** Refuses a draft whose document is invalid, leaving the replica as it was. */
  replaceDraft(draft: TDraft): void {
    this.replica.replaceDocument(this.mapping.toDocument(draft, this.replica.currentDocument()));
  }

  adoptDraft(draft: TDraft): void {
    this.replica.adoptDocument(this.mapping.toDocument(draft, this.replica.currentDocument()));
  }

  bindText(
    fieldPath: TTextFieldPath,
    identities: Readonly<Record<string, string>> = {}
  ): TextBinding {
    return this.replica.bindText(fieldPath, identities);
  }

  stageText(
    fieldPath: TTextFieldPath,
    identities: Readonly<Record<string, string>> = {}
  ): AuthoringTextStageController {
    return this.replica.stageText(fieldPath, identities);
  }

  /** Attach a view held elsewhere: see {@link CollaborationReplica.attachView}. */
  attachView(send: (update: Uint8Array) => void): CollaborationReplicaView {
    return this.replica.attachView(send);
  }

  /** An independent replica with the same operations, editing under the next peer of this one's block. */
  fork(): CollaborationDraftReplica<TDocument, TDraft, TTextFieldPath> {
    return new CollaborationDraftReplica(this.replica.fork(), this.mapping);
  }

  /** Later forks, bindings and views write under peers of `block`. */
  adoptPeerBlock(block: AuthoringPeerBlock): void {
    this.replica.adoptPeerBlock(block);
  }

  /** Records that this replica holds operations written under the blocks `nonces` name. */
  includePeerNonces(nonces: readonly string[]): void {
    this.replica.includePeerNonces(nonces);
  }

  /** The nonce of every block this replica's operations may be written under. */
  peerNonces(): readonly string[] {
    return this.replica.peerNonces();
  }

  /** Imports an update; returns whether it carried operations this replica lacked. */
  importUpdateBase64(updateBase64: string): boolean {
    return this.replica.importUpdateBase64(updateBase64);
  }

  importVersionedUpdateBase64(schemaVersion: number, updateBase64: string): void {
    this.replica.importVersionedUpdateBase64(schemaVersion, updateBase64);
  }

  exportUpdateBase64(): string {
    return this.replica.exportUpdateBase64();
  }

  exportIncrementalUpdateBase64(acceptedFrontierBase64: string): string {
    return this.replica.exportIncrementalUpdateBase64(acceptedFrontierBase64);
  }

  acceptedFrontierBase64(): string {
    return this.replica.acceptedFrontierBase64();
  }

  /** Whether every operation up to `frontierBase64` is already in this replica. */
  coversFrontierBase64(frontierBase64: string): boolean {
    return this.replica.coversFrontierBase64(frontierBase64);
  }

  /** The draft as it stood at a frontier the replica holds. */
  draftAt(frontierBase64: string, revision: string | null = null): TDraft {
    return this.mapping.toDraft(this.replica.documentAt(frontierBase64, revision));
  }

  dispose(): void {
    this.replica.disposeTextBindings();
  }

  /** This replica as the controller an authoring runtime drives. */
  controller(): AuthoringSessionController<TDraft, TTextFieldPath> {
    return {
      currentDraft: () => this.currentDraft(),
      replaceDraft: (draft) => this.replaceDraft(draft),
      adoptDocument: (draft) => this.adoptDraft(draft),
      bindText: (fieldPath, identities) => this.bindText(fieldPath, identities),
      stageText: (fieldPath, identities) => this.stageText(fieldPath, identities),
      importUpdateBase64: (updateBase64) => {
        this.importUpdateBase64(updateBase64);
      },
      importVersionedUpdateBase64: (schemaVersion, updateBase64) =>
        this.importVersionedUpdateBase64(schemaVersion, updateBase64),
      exportUpdateBase64: () => this.exportUpdateBase64(),
      exportIncrementalUpdateBase64: (acceptedFrontierBase64) =>
        this.exportIncrementalUpdateBase64(acceptedFrontierBase64),
      acceptedFrontierBase64: () => this.acceptedFrontierBase64(),
      coversFrontierBase64: (frontierBase64) => this.coversFrontierBase64(frontierBase64),
      draftAt: (frontierBase64) => this.draftAt(frontierBase64),
      peerNonces: () => this.peerNonces(),
      includePeerNonces: (nonces) => this.includePeerNonces(nonces),
      dispose: () => this.dispose()
    };
  }
}

/** One collaborative entity's replicas, read and written as an application's drafts. */
export class CollaborationDrafts<
  TPlan extends CollaborationEntityPlan,
  TDocument extends DocumentObject,
  TDraft
> {
  constructor(
    readonly entity: string,
    readonly plan: TPlan,
    private readonly mapping: CollaborationDraftMapping<TDocument, TDraft>
  ) {}

  /** Refuses accepted state written under another schema version. */
  requireSchemaVersion(actual: number): void {
    requireCollaborationSchemaVersion(this.entity, this.plan, actual);
  }

  /** These drafts read and written as a further draft of their own. */
  map<TNext>(
    mapping: CollaborationDraftMapping<TDraft, TNext>
  ): CollaborationDrafts<TPlan, TDocument, TNext> {
    const inner = this.mapping;
    return new CollaborationDrafts(this.entity, this.plan, {
      toDraft: (document) => mapping.toDraft(inner.toDraft(document)),
      toDocument: (draft, current) =>
        inner.toDocument(mapping.toDocument(draft, inner.toDraft(current)), current)
    });
  }

  /** A new replica holding `document`, written under peers of `peers`. */
  fromDocument(
    document: TDocument,
    peers: AuthoringPeerBlock
  ): CollaborationDraftReplica<TDocument, TDraft, CollaborationPlanTextFieldPath<TPlan>> {
    return this.replica({ kind: "document", document }, peers);
  }

  /** A replica holding what a view's snapshot of another replica holds, writing under peers of `peers`. */
  fromSnapshot(
    snapshot: Uint8Array,
    peers: AuthoringPeerBlock
  ): CollaborationDraftReplica<TDocument, TDraft, CollaborationPlanTextFieldPath<TPlan>> {
    return this.replica({ kind: "snapshot", snapshot }, peers);
  }

  /** A replica holding the history an update carries, writing under peers of `peers`. */
  fromUpdate(
    updateBase64: string,
    peers: AuthoringPeerBlock
  ): CollaborationDraftReplica<TDocument, TDraft, CollaborationPlanTextFieldPath<TPlan>> {
    return this.replica({ kind: "update", updateBase64 }, peers);
  }

  private replica(
    source: CollaborationReplicaSource<TDocument>,
    peers: AuthoringPeerBlock
  ): CollaborationDraftReplica<TDocument, TDraft, CollaborationPlanTextFieldPath<TPlan>> {
    return new CollaborationDraftReplica(
      CollaborationReplica.from<TDocument>(this.entity, this.plan, source, peers),
      this.mapping
    );
  }
}

/**
 * One text field of a replica held elsewhere, edited here under the peer that
 * replica gave the view, and with its own undo. It starts from the snapshot
 * of a view attached with {@link CollaborationReplica.attachView}: `publish`
 * carries this view's edits to that view's `receive`, and {@link receive}
 * takes the operations its `send` delivers.
 */
export class CollaborationTextView {
  readonly binding: TextBinding;
  private readonly field: LoroFieldTextBinding;

  constructor(input: {
    entityName: string;
    plan: CollaborationEntityPlan;
    fieldPath: string;
    identities?: Readonly<Record<string, string>>;
    snapshot: Uint8Array;
    /** The peer the attached view writes under. */
    peer: `${number}`;
    publish: (update: Uint8Array) => void;
  }) {
    const target = resolveTextTarget(input.entityName, input.plan, input.fieldPath, input.identities ?? {});
    const doc = new RuntimeDoc();
    doc.setPeerId(input.peer);
    requireImportedDependencies(input.entityName, doc.import(input.snapshot));
    if (!target.available(doc)) {
      throw new Error(`Text field ${input.fieldPath} belongs to a missing record.`);
    }
    this.field = new LoroFieldTextBinding(doc, doc.getText(target.container), {
      origin: "text-view:",
      field: target.field,
      container: target.container,
      available: (current) => target.available(current),
      publish: input.publish,
      beforeEdit: () => undefined
    });
    this.binding = this.field;
  }

  /** Takes operations the replica sent. A composing view takes them once its composition ends. */
  receive(update: Uint8Array): void {
    this.field.importUpdate(update);
  }

  /** The frontier of every operation this view holds, once its pending edits are published. */
  frontierBase64(): string {
    this.field.flush();
    return this.field.frontierBase64();
  }

  dispose(): void {
    this.field.dispose();
  }
}

/** `text` with `changes`, ordered ranges of it, made. */
function editedText(text: string, changes: readonly TextEdit[]): string {
  let edited = "";
  let at = 0;
  for (const change of changes) {
    edited += text.slice(at, change.from) + change.insert;
    at = change.to;
  }
  return edited + text.slice(at);
}

/** The offset, in the text `changes` leave, of each U+FFFC they insert. */
function insertedEmbeds(changes: readonly TextEdit[]): number[] {
  const offsets: number[] = [];
  let shift = 0;
  for (const change of changes) {
    for (let index = change.insert.indexOf(EMBED); index >= 0; index = change.insert.indexOf(EMBED, index + 1)) {
      offsets.push(change.from + shift + index);
    }
    shift += change.insert.length - (change.to - change.from);
  }
  return offsets;
}

/** The form of an anchor that resolves through the position it holds. */
const ANCHOR_HELD = 0;
/** The form of an anchor at the start of its text. */
const ANCHOR_START = 1;

const isHighSurrogate = (code: number) => code >= 0xd800 && code <= 0xdbff;
const isLowSurrogate = (code: number) => code >= 0xdc00 && code <= 0xdfff;

/** Whether `offset` falls between the two code units of one character of `text`. */
function splitsCharacter(text: string, offset: number): boolean {
  return isHighSurrogate(text.charCodeAt(offset - 1)) && isLowSurrogate(text.charCodeAt(offset));
}

/** The UTF-16 width of the character of `text` that starts at `offset`. */
function characterWidthAt(text: string, offset: number): number {
  return isHighSurrogate(text.charCodeAt(offset)) ? 2 : 1;
}

/** The UTF-16 width of the character of `text` that ends at `offset`. */
function characterWidthBefore(text: string, offset: number): number {
  return isLowSurrogate(text.charCodeAt(offset - 1)) && offset >= 2 ? 2 : 1;
}

function applyTextRanges(text: LoroText, changes: readonly TextEdit[]): void {
  for (const change of [...changes].reverse()) {
    if (change.to > change.from) text.delete(change.from, change.to - change.from);
    if (change.insert) text.insert(change.from, change.insert);
  }
}

function eventTextRanges(text: LoroText, event: LoroEventBatch): TextEdit[] {
  const changes: TextEdit[] = [];
  for (const item of event.events) {
    if (item.target !== text.id || item.diff.type !== "text") continue;
    let offset = 0;
    for (const part of item.diff.diff) {
      if (part.retain !== undefined) offset += part.retain;
      else if (part.delete !== undefined) {
        changes.push({ from: offset, to: offset + part.delete, insert: "" });
        offset += part.delete;
      } else if (part.insert !== undefined) {
        changes.push({ from: offset, to: offset, insert: part.insert });
      }
    }
  }
  return changes;
}

/** Find changed ranges across two snapshots by the identities of surviving characters. */
function snapshotTextRanges(before: LoroText, after: LoroText): TextEdit[] {
  const characterId = (text: LoroText, offset: number): string => {
    const cursor = text.getCursor(offset, 0)!;
    try {
      const id = cursor.pos()!;
      return `${id.peer}:${id.counter}`;
    } finally {
      cursor.free();
    }
  };
  const original = new Map<string, number>();
  let offset = 0;
  for (const character of before.toString()) {
    original.set(characterId(before, offset), offset);
    offset += character.length;
  }
  const changes: TextEdit[] = [];
  const next = after.toString();
  let from = 0;
  let insertedFrom = 0;
  let at = 0;
  const changed = (to: number): void => {
    if (from !== to || insertedFrom !== at) changes.push({ from, to, insert: next.slice(insertedFrom, at) });
  };
  for (const character of next) {
    const retained = original.get(characterId(after, at));
    if (retained !== undefined) {
      changed(retained);
      from = retained + character.length;
      insertedFrom = at + character.length;
    }
    at += character.length;
  }
  changed(before.length);
  return changes;
}

/** Raw text and history objects stay inside this module. */
class LoroFieldTextBinding implements TextBinding {
  revision = 0;
  available: boolean;
  readonly origin: string;
  private readonly listeners = new Set<(change: TextBindingChange) => void>();
  // Undo items and selection cursors belong to the document that recorded them.
  // After a resync replaces the editing replica, keep this document in step
  // with the field's text ranges. Its operations never leave the binding.
  private readonly historyDoc: LoroDoc;
  private readonly historyText: LoroText;
  private readonly undoManager: UndoManager;
  private unsubscribe: () => void;
  private selectionCursors: Cursor[] = [];
  private restoredCursors: Cursor[] | null = null;
  private selectionAffinity: -1 | 1 = 1;
  private historyGroup: string | null = null;
  private disposed = false;
  private compositionDepth = 0;
  private pendingImports: Uint8Array[] = [];
  private pendingPublish = false;
  private publishedVersion: ReturnType<LoroDoc["version"]>;

  constructor(private doc: LoroDoc, private text: LoroText, private readonly options: {
    origin: string;
    /** The field the text is the value of. */
    field: CollaborationFieldPlan;
    /** The name of the text's container. */
    container: string;
    available: (doc: LoroDoc) => boolean;
    publish: (update: Uint8Array) => void;
    beforeEdit: () => void;
  }) {
    this.publishedVersion = doc.version();
    this.origin = options.origin;
    this.available = options.available(doc);
    this.historyDoc = doc;
    this.historyText = text;
    this.undoManager = this.createUndoManager();
    this.unsubscribe = doc.subscribe((event) => this.receive(event));
  }

  frontierBase64(): string {
    return bytesToBase64(encodeFrontiers(this.doc.oplogFrontiers()));
  }

  private createUndoManager(): UndoManager {
    return new UndoManager(this.historyDoc, {
      mergeInterval: 0,
      excludeOriginPrefixes: ["document", "undo", "redo", "remote"],
      onPush: () => ({ value: this.selectionAffinity, cursors: this.selectionCursors }),
      onPop: (_undo, value) => {
        this.restoredCursors = value.cursors;
        this.selectionAffinity = value.value === -1 ? -1 : 1;
      }
    });
  }

  get composing(): boolean { return this.compositionDepth !== 0; }
  get group(): string | null { return this.historyGroup; }
  read(): string { return this.text.toString(); }
  readMarks(): TextMarks {
    return this.rich
      ? readMarks(this.doc, this.text, this.options.container, this.options.field)
      : { ranges: [], lines: [], embeds: [] };
  }
  get holdsMarks(): boolean { return this.rich; }
  anchor(offset: number, affinity: -1 | 1): string {
    this.requireAvailable();
    const text = this.text.toString();
    if (!Number.isInteger(offset) || offset < 0 || offset > text.length || splitsCharacter(text, offset)) {
      throw new Error(`Offset ${offset} is not a place in a text of ${text.length} UTF-16 code units.`);
    }
    const [form, cursor] = affinity === -1
      ? offset === 0
        ? [ANCHOR_START, this.text.getCursor(0, -1)]
        : [ANCHOR_HELD, this.text.getCursor(offset - characterWidthBefore(text, offset), 1)]
      : [ANCHOR_HELD, this.text.getCursor(offset, offset === text.length ? 1 : -1)];
    if (cursor === undefined) throw new Error("The bound text belongs to no document.");
    const position = cursor.encode();
    const encoded = new Uint8Array(position.length + 1);
    encoded[0] = form;
    encoded.set(position, 1);
    return bytesToBase64(encoded);
  }
  resolve(anchor: string): TextPlace | null {
    this.requireAvailable();
    const invalid = (reason: string) => new Error(`Invalid text anchor: ${reason}.`);
    let bytes: Uint8Array;
    try {
      bytes = base64ToBytes(anchor);
    } catch {
      throw invalid("an anchor is base64");
    }
    if (bytes.length === 0) throw invalid("an anchor names its form");
    let cursor: Cursor;
    try {
      cursor = RuntimeCursor.decode(bytes.subarray(1));
    } catch {
      throw invalid("an anchor holds a position");
    }
    if (cursor.containerId() !== this.text.id) throw invalid("the anchor names a place in another text");
    if (bytes[0] === ANCHOR_START) return { offset: 0, deleted: false };
    if (bytes[0] !== ANCHOR_HELD) throw invalid("an anchor's form is one this release reads");
    const found = this.doc.getCursorPos(cursor);
    if (found === undefined) return null;
    const deleted = found.update !== undefined;
    const after = cursor.pos() !== undefined && !deleted && found.side === 1;
    const offset = after ? found.offset + characterWidthAt(this.text.toString(), found.offset) : found.offset;
    return { offset, deleted };
  }
  private get rich(): boolean { return this.options.field.value.codec === "richText"; }
  subscribe(listener: (change: TextBindingChange) => void): () => void {
    this.requireAvailable();
    this.listeners.add(listener);
    return () => { this.listeners.delete(listener); };
  }
  endHistoryGroup(): void {
    if (this.historyGroup !== null) this.undoManager.groupEnd();
    this.historyGroup = null;
  }
  beginComposition(): () => void {
    this.requireAvailable();
    this.endHistoryGroup();
    this.compositionDepth++;
    let released = false;
    return () => {
      if (released) return;
      released = true;
      if (--this.compositionDepth !== 0) return;
      const pending = this.pendingImports;
      this.pendingImports = [];
      for (const update of pending) this.importUpdate(update);
    };
  }
  /** Replica exchange runs after the input transaction, or at an explicit capture boundary. */
  flush(): void {
    if (!this.pendingPublish) return;
    this.pendingPublish = false;
    const update = this.doc.export({ mode: "update", from: this.publishedVersion });
    this.publishedVersion = this.doc.version();
    this.options.publish(update);
  }
  private publishSoon(): void {
    if (this.pendingPublish) return;
    this.pendingPublish = true;
    queueMicrotask(() => this.flush());
  }
  importUpdate(update: Uint8Array): void {
    this.flush();
    if (this.compositionDepth !== 0) {
      this.pendingImports.push(update);
      return;
    }
    if (decodeImportBlobMeta(update, false).mode === "shallow-snapshot") {
      const previous = this.doc;
      const merged = mergeSnapshot("text", previous, update);
      if (merged !== previous) {
        const next = merged.getText(this.text.id);
        const changes = snapshotTextRanges(this.text, next);
        this.unsubscribe();
        this.doc = merged;
        this.text = next;
        this.unsubscribe = merged.subscribe(event => this.receive(event));
        this.changed(changes, "remote", this.rich);
        if (previous !== this.historyDoc) previous.free();
      }
    } else {
      this.doc.import(update);
    }
    this.publishedVersion = this.doc.version();
  }
  edit(input: Parameters<TextBinding["edit"]>[0]): void {
    this.requireAvailable();
    if (input.baseRevision !== this.revision) throw new Error("Text edit has a stale base revision.");
    validateTextEdits(this.text.length, input.changes, input.selectionBefore, input.selectionAfter);
    // Reject ranges splitting a surrogate pair before applying any operation.
    for (const change of input.changes) {
      for (const offset of [change.from, change.to]) {
        if (offset > 0 && offset < this.text.length) {
          const unicode = this.text.convertPos(offset, "utf16", "unicode");
          if (unicode === undefined || this.text.convertPos(unicode, "unicode", "utf16") !== offset) {
            throw new Error("Text range splits a Unicode character.");
          }
        }
      }
    }
    const marks = input.marks ?? [];
    if (marks.length > 0 || this.rich) {
      if (!this.rich) throw new Error("A plain text field holds no marks.");
      validateMarkEdits(
        this.options.field,
        editedText(this.text.toString(), input.changes),
        marks,
        insertedEmbeds(input.changes)
      );
    }
    if (input.changes.length === 0 && marks.length === 0) return;
    this.options.beforeEdit();
    if (this.historyGroup !== input.group) {
      this.endHistoryGroup();
      this.undoManager.groupStart();
      this.historyGroup = input.group;
    }
    this.captureSelection(input.selectionBefore);
    applyTextRanges(this.text, input.changes);
    if (marks.length > 0) {
      applyMarkEdits(this.doc, this.text, this.options.container, this.options.field, marks);
    }
    this.doc.commit({ origin: this.origin });
    this.publishSoon();
  }
  undo(selection: TextSelection): TextSelection | null { return this.history(false, selection); }
  redo(selection: TextSelection): TextSelection | null { return this.history(true, selection); }
  dispose(): void {
    if (this.compositionDepth !== 0) throw new Error("Finish text composition before closing the resource.");
    this.flush();
    this.endHistoryGroup();
    this.unsubscribe();
    this.undoManager.free();
    if (this.doc !== this.historyDoc) this.historyDoc.free();
    this.listeners.clear();
    this.disposed = true;
  }
  private requireAvailable(): void {
    if (this.disposed || !this.available) throw new Error("The bound text field is no longer available.");
  }
  private captureSelection(selection: TextSelection): void {
    this.selectionAffinity = selection.affinity ?? 1;
    this.selectionCursors = [selection.anchor, selection.head].map((offset) => {
      const cursor = this.historyText.getCursor(offset, this.selectionAffinity);
      if (!cursor) throw new Error(`Cannot anchor text selection at ${offset} of ${this.text.length}.`);
      return cursor;
    });
  }
  private history(redo: boolean, selection: TextSelection): TextSelection | null {
    this.requireAvailable();
    validateTextEdits(this.text.length, [], selection, selection);
    this.options.beforeEdit();
    this.endHistoryGroup();
    this.captureSelection(selection);
    this.restoredCursors = null;
    const ranges: TextEdit[] = [];
    let marksChanged = false;
    const stop = this.doc !== this.historyDoc
      ? this.historyDoc.subscribe(event => {
        ranges.push(...eventTextRanges(this.historyText, event));
        marksChanged ||= this.eventChangesMarks(this.historyDoc, this.historyText, event);
      })
      : undefined;
    try {
      if (!(redo ? this.undoManager.redo() : this.undoManager.undo())) return null;
    } finally {
      stop?.();
    }
    if (ranges.length > 0 || marksChanged) {
      applyTextRanges(this.text, ranges);
      if (marksChanged) copyMarks(this.historyDoc, this.doc, this.options.container, this.options.field);
      this.doc.commit({ origin: redo ? "redo" : "undo" });
    }
    this.publishSoon();
    return this.resolveHistorySelection();
  }
  private resolveHistorySelection(): TextSelection {
    const cursors = this.restoredCursors;
    if (!cursors || cursors.length !== 2) throw new Error("Text history did not retain its selection.");
    const positions = cursors.map((cursor) => this.historyDoc.getCursorPos(cursor));
    if (!positions[0] || !positions[1]) throw new Error("Text history selection could not be resolved.");
    return { anchor: positions[0].offset, head: positions[1].offset, affinity: this.selectionAffinity };
  }
  private receive(event: LoroEventBatch): void {
    const origin = event.by === "import" ? "remote"
      : event.origin === "undo" || event.origin === "redo" ? "history" : "local";
    this.changed(eventTextRanges(this.text, event), origin, this.eventChangesMarks(this.doc, this.text, event));
  }

  /**
   * Whether `event` may change the marks of a rich text `text`, in `doc`: it
   * changes the marks of characters, inserts marked characters, or changes a
   * first line value of the text.
   */
  private eventChangesMarks(doc: LoroDoc, text: LoroText, event: LoroEventBatch): boolean {
    if (!this.rich) return false;
    const firstLineValues = firstLineValuesId(doc);
    return event.events.some((item) => {
      if (item.target === text.id && item.diff.type === "text") {
        return item.diff.diff.some((part) => part.attributes !== undefined);
      }
      return item.target === firstLineValues && item.diff.type === "map"
        && Object.keys(item.diff.updated).some((key) => isFirstLineValueOf(key, this.options.container));
    });
  }

  private changed(changes: TextEdit[], origin: TextBindingChange["origin"], marksChanged: boolean): void {
    const available = this.options.available(this.doc);
    if (changes.length === 0 && !marksChanged && available === this.available) return;
    if (origin === "remote") this.endHistoryGroup();
    if (this.doc !== this.historyDoc && origin !== "history") {
      applyTextRanges(this.historyText, changes);
      if (marksChanged) copyMarks(this.doc, this.historyDoc, this.options.container, this.options.field);
      this.historyDoc.commit({ origin });
    }
    this.available = available;
    this.revision++;
    const change = { revision: this.revision, available, changes, origin, marksChanged };
    for (const listener of this.listeners) listener(change);
  }
}

export function collaborationDocumentToLoroDoc<TDocument extends DocumentObject>(
  plan: CollaborationEntityPlan,
  document: TDocument
): LoroDoc {
  const validated = validatedCollaborationDocument(plan, document);
  const doc = new RuntimeDoc();
  writeCollaborationDocumentChangesToLoroDoc(doc, plan, {}, validated);
  return doc;
}

export function materializeCollaborationDocumentFromLoroDoc<
  TDocument extends DocumentObject
>(
  doc: LoroDoc,
  plan: CollaborationEntityPlan,
  revision: string | null = "replica:materialized"
): TDocument {
  const index = collaborationPlanIndex(plan);
  const document: DocumentRecord = {};
  for (const field of index.rootFields) {
    if (field.storage.kind === "derivedIdentity") {
      continue;
    }
    if (field.storage.kind === "derivedRevision") {
      if (revision !== null) {
        setValueAtPath(document, field.path, revision);
      }
      continue;
    }
    const value = readCollaborationField(doc, field, {});
    if (
      value !== undefined
      && !(
        isEmptyOptionalValue(value)
        && !field.required
        && !isObjectStorageKind(field.storage.kind)
      )
    ) {
      setValueAtPath(document, field.path, value);
    }
  }

  for (const sequence of index.rootSequences) {
    const items = materializeCollaborationSequence(doc, index, sequence, {});
    if (sequence.required || items.length > 0 || isSequenceExplicitlyPresent(doc, sequence, {})) {
      setValueAtPath(document, sequence.path, items);
    }
  }
  completeRequiredMembers(
    index.fields.filter((field) => !field.path.includes("*")),
    "",
    document
  );
  validateCollaborationDocument(plan, document);
  return document as TDocument;
}

/**
 * Gives each member of `node` that its present parent requires, but that was
 * read as absent, the empty form its codec allows. An empty optional value
 * reads as absent, so a member the parent requires is restored here; any other
 * optional member stays absent. `prefix` is the path of `node` within the plan.
 */
function completeRequiredMembers(
  members: readonly CollaborationFieldPlan[],
  prefix: string,
  node: DocumentRecord
): void {
  for (const field of members) {
    if (field.required || !field.requiredInParent) {
      continue;
    }
    const path = field.path.slice(prefix.length);
    if (valueAtPath(node, path) !== undefined) {
      continue;
    }
    const separator = path.lastIndexOf(".");
    if (separator >= 0 && valueAtPath(node, path.slice(0, separator)) === undefined) {
      continue;
    }
    const empty = emptyMemberValue(field);
    if (empty !== undefined) {
      setValueAtPath(node, path, empty);
    }
  }
}

/** The empty form of a member's codec, when it has one. */
function emptyMemberValue(field: CollaborationFieldPlan): unknown {
  switch (field.value.codec) {
    case "string":
    case "optionalString":
      return "";
    case "richText":
      return { text: "" };
    case "stringList":
    case "keyedSequence":
      return [];
    case "structuredJson":
      return isObjectStorageKind(field.storage.kind) ? undefined : [];
    default:
      return undefined;
  }
}

function isEmptyOptionalValue(value: unknown): boolean {
  return value === null
    || value === ""
    || (Array.isArray(value) && value.length === 0)
    || (isRecord(value) && Object.keys(value).length === 0);
}

/** Writes the changes from `previous` to `next`, which the caller has validated. */
function writeCollaborationDocumentChangesToLoroDoc<
  TDocument extends DocumentObject
>(
  doc: LoroDoc,
  plan: CollaborationEntityPlan,
  previous: DocumentObject,
  next: TDocument
): void {
  const index = collaborationPlanIndex(plan);
  for (const field of index.rootFields) {
    if (isDerivedField(field)) {
      continue;
    }
    const previousValue = valueAtPath(previous, field.path);
    const nextValue = valueAtPath(next, field.path);
    if (!areWireValuesEqual(previousValue, nextValue)) {
      writeCollaborationField(doc, field, previousValue, nextValue, {});
    }
  }

  for (const sequence of index.rootSequences) {
    writeCollaborationSequence(doc, index, sequence, previous, next, {});
  }
}

function materializeCollaborationSequence(
  doc: LoroDoc,
  index: CollaborationPlanIndex,
  sequence: CollaborationFieldPlan,
  parentContext: Readonly<Record<string, string>>
): DocumentRecord[] {
  const identityPath = requiredSequenceMetadata(sequence, "identityPath");
  const identityVariable = sequence.storage.identityVariable ?? identityPath;
  const itemFields = index.itemFields(sequence);
  const childSequences = index.childSequences(sequence);
  return heldItemPlaces(doc, sequence, parentContext).map(({ identity, parent }) => {
    const item: DocumentRecord = {};
    const context = { ...parentContext, [identityVariable]: identity };
    for (const field of itemFields) {
      const itemPath = field.path.slice(`${sequence.path}.*.`.length);
      if (field.storage.kind === "derivedIdentity") {
        const variable = field.storage.identityVariable ?? field.storage.identityPath ?? identityVariable;
        const derivedIdentity = context[variable];
        if (derivedIdentity === undefined) {
          throw new Error(`Collaboration identity ${variable} is missing for ${field.path}.`);
        }
        setValueAtPath(item, itemPath, derivedIdentity);
        continue;
      }
      if (field.storage.kind === "derivedRevision") {
        continue;
      }
      if (field.storage.kind === "treeParent") {
        if (parent !== undefined) {
          setValueAtPath(item, itemPath, parent);
        }
        continue;
      }
      const value = readCollaborationField(doc, field, context);
      if (
        value !== undefined
        && !(
          isEmptyOptionalValue(value)
          && !field.required
          && !isObjectStorageKind(field.storage.kind)
        )
      ) {
        setValueAtPath(item, itemPath, value);
      }
    }
    for (const child of childSequences) {
      const childPath = child.path.slice(`${sequence.path}.*.`.length);
      const childItems = materializeCollaborationSequence(doc, index, child, context);
      if (child.required || childItems.length > 0 || isSequenceExplicitlyPresent(doc, child, context)) {
        setValueAtPath(item, childPath, childItems);
      }
    }
    completeRequiredMembers([...itemFields, ...childSequences], `${sequence.path}.*.`, item);
    return item;
  });
}

function writeCollaborationSequence(
  doc: LoroDoc,
  index: CollaborationPlanIndex,
  sequence: CollaborationFieldPlan,
  previousParent: unknown,
  nextParent: unknown,
  parentContext: Readonly<Record<string, string>>
): void {
  const relativePath = index.relativeSequencePath(sequence);
  const nextValue = valueAtPath(nextParent, relativePath);
  const nextItems = isAbsent(nextValue) ? [] : nextValue;
  if (!Array.isArray(nextItems)) {
    throw new Error(`Collaboration field ${sequence.path} must be an array.`);
  }
  const previousValue = valueAtPath(previousParent, relativePath);
  const previousItems = Array.isArray(previousValue) ? previousValue : [];
  const identityPath = requiredSequenceMetadata(sequence, "identityPath");
  const identityVariable = sequence.storage.identityVariable ?? identityPath;
  const identities = nextItems.map((item) => requiredIdentity(item, identityPath));
  const previousIdentities = previousItems.map((item) => requiredIdentity(item, identityPath));
  const orderContainer = resolveCollaborationContainer(
    requiredSequenceMetadata(sequence, "orderContainer"),
    parentContext
  );
  const presence = doc.getMap(KEYED_SEQUENCE_PRESENCE_CONTAINER);
  if (!isAbsent(nextValue) || sequence.required) {
    presence.set(orderContainer, true);
  } else if (presence.get(orderContainer) !== undefined) {
    presence.delete(orderContainer);
  }
  if (sequence.storage.kind === "tree") {
    const places = treePlaces(index, sequence, nextItems);
    if (!areWireValuesEqual(treePlaces(index, sequence, previousItems), places)) {
      writeTreePlaces(doc.getTree(orderContainer), places);
    }
  } else if (!areWireValuesEqual(previousIdentities, identities)) {
    setStringList(doc.getList(orderContainer), identities);
  }
  const previousByIdentity = new Map(
    previousItems.map((item) => [requiredIdentity(item, identityPath), item])
  );
  const itemFields = index.itemFields(sequence);
  const childSequences = index.childSequences(sequence);
  nextItems.forEach((item, position) => {
    const identity = identities[position]!;
    const previousItem = previousByIdentity.get(identity);
    // An item equal to what the containers already hold has no field or
    // child-sequence change to write; the cost of a save is then bounded by
    // the edit, not the document.
    if (previousItem !== undefined && areWireValuesEqual(previousItem, item)) {
      return;
    }
    const context = { ...parentContext, [identityVariable]: identity };
    for (const field of itemFields) {
      if (isDerivedField(field) || field.storage.kind === "treeParent") {
        continue;
      }
      const itemPath = field.path.slice(`${sequence.path}.*.`.length);
      const previousFieldValue = valueAtPath(previousItem, itemPath);
      const nextFieldValue = valueAtPath(item, itemPath);
      if (!areWireValuesEqual(previousFieldValue, nextFieldValue)) {
        writeCollaborationField(
          doc,
          field,
          previousFieldValue,
          nextFieldValue,
          context
        );
      }
    }
    for (const child of childSequences) {
      writeCollaborationSequence(doc, index, child, previousItem, item, context);
    }
  });
}

/**
 * The identity of each item the document holds of `sequence`, in order, and
 * of the item's parent where `sequence` is a tree.
 */
function heldItemPlaces(
  doc: LoroDoc,
  sequence: CollaborationFieldPlan,
  context: Readonly<Record<string, string>>
): TreePlace[] {
  const orderContainer = resolveCollaborationContainer(
    requiredSequenceMetadata(sequence, "orderContainer"),
    context
  );
  if (sequence.storage.kind === "tree") {
    return readTreePlaces(doc.getTree(orderContainer));
  }
  return uniqueStableIdentities(stringArray(sequence, doc.getList(orderContainer).toArray()))
    .map((identity) => ({ identity, parent: undefined }));
}

/**
 * The identity of each of a tree's `items` and of the parent the item names,
 * in the order of `items`.
 */
function treePlaces(
  index: CollaborationPlanIndex,
  tree: CollaborationFieldPlan,
  items: readonly unknown[]
): TreePlace[] {
  const identityPath = requiredSequenceMetadata(tree, "identityPath");
  const parentPath = index.parentPath(tree);
  if (parentPath === undefined) {
    throw new Error(`Collaboration tree ${tree.path} declares no member that names an item's parent.`);
  }
  return items.map((item) => {
    const parent = valueAtPath(item, parentPath);
    if (!isAbsent(parent) && typeof parent !== "string") {
      throw new Error(`Collaboration field ${tree.path}.*.${parentPath} must be a string.`);
    }
    return { identity: requiredIdentity(item, identityPath), parent: parent ?? undefined };
  });
}

/**
 * Each parent the items of a tree name is an item of the tree, and no item is
 * its own ancestor.
 */
function validateTree(tree: CollaborationFieldPlan, places: readonly TreePlace[]): void {
  const parents = new Map(places.map(({ identity, parent }) => [identity, parent]));
  for (const { identity } of places) {
    const above = new Set([identity]);
    for (let parent = parents.get(identity); parent !== undefined; parent = parents.get(parent)) {
      if (!parents.has(parent)) {
        throw new Error(`Collaboration tree ${tree.path} holds an item whose parent ${parent} it does not hold.`);
      }
      if (above.has(parent)) {
        throw new Error(`Collaboration tree ${tree.path} holds an item, ${parent}, that is its own ancestor.`);
      }
      above.add(parent);
    }
  }
}

function isSequenceExplicitlyPresent(
  doc: LoroDoc,
  sequence: CollaborationFieldPlan,
  context: Readonly<Record<string, string>>
): boolean {
  const orderContainer = resolveCollaborationContainer(
    requiredSequenceMetadata(sequence, "orderContainer"),
    context
  );
  return doc.getMap(KEYED_SEQUENCE_PRESENCE_CONTAINER).get(orderContainer) !== undefined;
}

/**
 * The plan's structure, resolved once per plan. Every sequence write and read
 * used to re-filter the whole field list per item, which made a one-field edit
 * cost as much as the document is large.
 */
interface CollaborationPlanIndex {
  readonly fields: readonly CollaborationFieldPlan[];
  /** Non-sequence fields outside any sequence. */
  readonly rootFields: readonly CollaborationFieldPlan[];
  readonly rootSequences: readonly CollaborationFieldPlan[];
  /** Non-sequence fields directly inside one item of `sequence`. */
  itemFields(sequence: CollaborationFieldPlan): readonly CollaborationFieldPlan[];
  /** Sequences directly inside one item of `sequence`. */
  childSequences(sequence: CollaborationFieldPlan): readonly CollaborationFieldPlan[];
  /** The sequence's path relative to its parent item, or its full path at the root. */
  relativeSequencePath(sequence: CollaborationFieldPlan): string;
  /**
   * The path, within an item of `sequence`, of the member that names the
   * item's parent. A keyed sequence has none.
   */
  parentPath(sequence: CollaborationFieldPlan): string | undefined;
}

const PLAN_INDEXES = new WeakMap<CollaborationEntityPlan, CollaborationPlanIndex>();

function collaborationPlanIndex(plan: CollaborationEntityPlan): CollaborationPlanIndex {
  const cached = PLAN_INDEXES.get(plan);
  if (cached !== undefined) {
    return cached;
  }
  const fields = collaborationFields(plan);
  const sequences = fields.filter((field) => holdsKeyedItems(field.storage.kind));
  const isDirectlyUnder = (field: CollaborationFieldPlan, parentPath: string | null): boolean => {
    if (parentPath === null) {
      return !field.path.includes(".*.");
    }
    const prefix = `${parentPath}.*.`;
    return field.path.startsWith(prefix) && !field.path.slice(prefix.length).includes(".*.");
  };
  const itemFields = new Map<string, readonly CollaborationFieldPlan[]>();
  const childSequences = new Map<string, readonly CollaborationFieldPlan[]>();
  const relativePaths = new Map<string, string>();
  for (const sequence of sequences) {
    itemFields.set(
      sequence.path,
      fields.filter((field) =>
        !holdsKeyedItems(field.storage.kind) && isDirectlyUnder(field, sequence.path)
      )
    );
    childSequences.set(
      sequence.path,
      sequences.filter((field) => isDirectlyUnder(field, sequence.path))
    );
    const parent = sequences
      .filter((candidate) => sequence.path.startsWith(`${candidate.path}.*.`))
      .sort((left, right) => right.path.length - left.path.length)[0];
    relativePaths.set(
      sequence.path,
      parent === undefined ? sequence.path : sequence.path.slice(`${parent.path}.*.`.length)
    );
  }
  const requireEntry = <T>(map: ReadonlyMap<string, T>, sequence: CollaborationFieldPlan): T => {
    const entry = map.get(sequence.path);
    if (entry === undefined) {
      throw new Error(`Collaboration field ${sequence.path} is not a keyed sequence of this plan.`);
    }
    return entry;
  };
  const index: CollaborationPlanIndex = {
    fields,
    rootFields: fields.filter((field) =>
      !holdsKeyedItems(field.storage.kind) && !field.path.includes("*")
    ),
    rootSequences: sequences.filter((field) => isDirectlyUnder(field, null)),
    itemFields: (sequence) => requireEntry(itemFields, sequence),
    childSequences: (sequence) => requireEntry(childSequences, sequence),
    relativeSequencePath: (sequence) => requireEntry(relativePaths, sequence),
    parentPath: (sequence) => requireEntry(itemFields, sequence)
      .find((field) => field.storage.kind === "treeParent")
      ?.path.slice(`${sequence.path}.*.`.length)
  };
  PLAN_INDEXES.set(plan, index);
  return index;
}

function requiredSequenceMetadata(
  sequence: CollaborationFieldPlan,
  key: "identityPath" | "orderContainer"
): string {
  const value = sequence.storage[key];
  if (value === undefined) {
    throw new Error(`Keyed collaboration sequence ${sequence.path} is missing ${key}.`);
  }
  return value;
}

function collaborationFields(plan: CollaborationEntityPlan): readonly CollaborationFieldPlan[] {
  return Object.values(plan.fields);
}

function readCollaborationField(
  doc: LoroDoc,
  field: CollaborationFieldPlan,
  identities: Readonly<Record<string, string>>
): unknown {
  const containerTemplate = field.storage.container ?? field.storage.containerTemplate;
  if (containerTemplate === undefined) {
    throw new Error(`Collaboration field ${field.path} has no container.`);
  }
  const container = resolveCollaborationContainer(containerTemplate, identities);
  switch (field.storage.kind) {
    case "scalar": {
      const key = field.storage.key;
      if (key === undefined) {
        throw new Error(`Scalar collaboration field ${field.path} has no key.`);
      }
      return doc.getMap(container).get(key);
    }
    case "text": {
      if (field.value.codec === "richText") {
        return readRichText(doc, doc.getText(container), container, field);
      }
      const value = doc.getText(container).toString();
      if (field.value.codec === "propertyText") {
        const metadataContainerTemplate =
          field.storage.metadataContainer ?? field.storage.metadataContainerTemplate;
        const metadataKey = field.storage.metadataKey;
        if (metadataContainerTemplate === undefined || metadataKey === undefined) {
          throw new Error(`Property text collaboration field ${field.path} has no MIME storage.`);
        }
        const metadataContainer = resolveCollaborationContainer(
          metadataContainerTemplate,
          identities
        );
        const mime = doc.getMap(metadataContainer).get(metadataKey);
        if (mime === undefined && !field.required) {
          return undefined;
        }
        if (typeof mime !== "string") {
          throw new Error(`Property text collaboration field ${field.path} has no MIME value.`);
        }
        return { "$mime": mime, value };
      }
      return value.length === 0 && field.value.codec === "optionalString"
        ? undefined
        : value;
    }
    case "orderedList":
      return doc.getList(container).toArray();
    case "structuredList":
      return doc.getList(container).toArray();
    case "structuredMap": {
      const value = doc.getMap(container).toJSON();
      const explicitlyPresent = doc.getMap(STRUCTURED_MAP_PRESENCE_CONTAINER).get(container) !== undefined;
      return field.required || explicitlyPresent || Object.keys(value).length > 0
        ? value
        : undefined;
    }
    case "structuredDocument": {
      const value = readStructuredDocument(doc.getMap(container));
      const explicitlyPresent = doc.getMap(STRUCTURED_MAP_PRESENCE_CONTAINER).get(container) !== undefined;
      return field.required || explicitlyPresent || Object.keys(value).length > 0
        ? value
        : undefined;
    }
    case "derivedIdentity":
    case "derivedRevision":
    case "keyedSequence":
    case "tree":
    case "treeParent":
      return undefined;
  }
}

function writeCollaborationField(
  doc: LoroDoc,
  field: CollaborationFieldPlan,
  previousValue: unknown,
  value: unknown,
  identities: Readonly<Record<string, string>>
): void {
  const containerTemplate = field.storage.container ?? field.storage.containerTemplate;
  if (containerTemplate === undefined) {
    throw new Error(`Collaboration field ${field.path} has no container.`);
  }
  const container = resolveCollaborationContainer(containerTemplate, identities);
  switch (field.storage.kind) {
    case "scalar": {
      const key = field.storage.key;
      if (key === undefined) {
        throw new Error(`Scalar collaboration field ${field.path} has no key.`);
      }
      const map = doc.getMap(container);
      if (isAbsent(value) || (field.value.codec === "optionalString" && value === "")) {
        deletePresentKey(map, key);
      } else {
        map.set(key, scalarValue(field, value));
      }
      return;
    }
    case "text":
      if (field.value.codec === "richText") {
        writeRichText(doc, doc.getText(container), container, field, value);
        return;
      }
      setText(doc.getText(container), isAbsent(value) ? "" : textValue(field, value));
      if (field.value.codec === "propertyText") {
        const metadataContainerTemplate =
          field.storage.metadataContainer ?? field.storage.metadataContainerTemplate;
        const metadataKey = field.storage.metadataKey;
        if (metadataContainerTemplate === undefined || metadataKey === undefined) {
          throw new Error(`Property text collaboration field ${field.path} has no MIME storage.`);
        }
        const metadata = doc.getMap(resolveCollaborationContainer(metadataContainerTemplate, identities));
        if (isAbsent(value)) {
          deletePresentKey(metadata, metadataKey);
        } else {
          metadata.set(metadataKey, propertyTextValue(field, value)["$mime"]);
        }
      }
      return;
    case "orderedList":
      setStringList(doc.getList(container), isAbsent(value) ? [] : stringArray(field, value));
      return;
    case "structuredList":
      setStructuredList(doc.getList(container), isAbsent(value) ? [] : structuredArray(field, value));
      return;
    case "structuredMap":
      if (isAbsent(value)) {
        setStructuredMap(
          doc.getMap(container),
          isRecord(previousValue) ? previousValue : {},
          {}
        );
        deleteStructuredPresence(doc, container);
      } else {
        setStructuredMap(
          doc.getMap(container),
          isRecord(previousValue) ? previousValue : {},
          structuredRecord(field, value)
        );
        doc.getMap(STRUCTURED_MAP_PRESENCE_CONTAINER).set(container, true);
      }
      return;
    case "structuredDocument":
      if (isAbsent(value)) {
        setStructuredDocument(
          doc.getMap(container),
          isRecord(previousValue) ? previousValue : {},
          {}
        );
        deleteStructuredPresence(doc, container);
      } else {
        setStructuredDocument(
          doc.getMap(container),
          isRecord(previousValue) ? previousValue : {},
          structuredRecord(field, value)
        );
        doc.getMap(STRUCTURED_MAP_PRESENCE_CONTAINER).set(container, true);
      }
      return;
    case "derivedIdentity":
    case "derivedRevision":
    case "keyedSequence":
    case "tree":
    case "treeParent":
      return;
  }
}

function deleteStructuredPresence(doc: LoroDoc, container: string): void {
  deletePresentKey(doc.getMap(STRUCTURED_MAP_PRESENCE_CONTAINER), container);
}

/** Deleting an absent key still records an op, so only delete what is present. */
function deletePresentKey(map: LoroMap, key: string): void {
  if (map.get(key) !== undefined) {
    map.delete(key);
  }
}

/** Absent and `null` are the same thing: no value. */
function isAbsent(value: unknown): value is undefined | null {
  return value === undefined || value === null;
}

function isDerivedField(field: CollaborationFieldPlan): boolean {
  return field.storage.kind === "derivedIdentity" || field.storage.kind === "derivedRevision";
}

function scalarValue(
  field: CollaborationFieldPlan,
  value: unknown
): string | number | boolean {
  if (field.value.codec === "integer") {
    if (!Number.isInteger(value)) {
      throw new Error(`Collaboration field ${field.path} must be an integer.`);
    }
    return value as number;
  }
  if (field.value.codec === "number" || field.value.codec === "optionalNumber") {
    if (typeof value !== "number" || !Number.isFinite(value)) {
      throw new Error(`Collaboration field ${field.path} must be a finite number.`);
    }
    return value;
  }
  if (field.value.codec === "boolean") {
    if (typeof value !== "boolean") {
      throw new Error(`Collaboration field ${field.path} must be a boolean.`);
    }
    return value;
  }
  if (typeof value !== "string") {
    throw new Error(`Collaboration field ${field.path} must be a string.`);
  }
  if (field.value.codec === "blobRef" && !isBlobRef(value)) {
    throw new Error(`Collaboration field ${field.path} must be a blob reference.`);
  }
  return value;
}

function textValue(field: CollaborationFieldPlan, value: unknown): string {
  if (field.value.codec === "propertyText") {
    return propertyTextValue(field, value).value;
  }
  if (field.value.codec === "richText") {
    return richTextCharacters(field, value);
  }
  if (typeof value !== "string") {
    throw new Error(`Collaboration field ${field.path} must be a string.`);
  }
  return value;
}

/** A `propertyText` value: text tagged with a `text/*` MIME type. */
interface PropertyTextValue {
  readonly "$mime": string;
  readonly value: string;
}

function propertyTextValue(field: CollaborationFieldPlan, value: unknown): PropertyTextValue {
  if (
    typeof value !== "object"
    || value === null
    || !("$mime" in value)
    || !("value" in value)
  ) {
    throw new Error(`Collaboration field ${field.path} must be a property value.`);
  }
  const propertyValue = value as { readonly "$mime": unknown; readonly value: unknown };
  if (
    typeof propertyValue["$mime"] !== "string"
    || !propertyValue["$mime"].startsWith("text/")
    || typeof propertyValue.value !== "string"
  ) {
    throw new Error(`Collaboration field ${field.path} must be a text property value.`);
  }
  return { "$mime": propertyValue["$mime"], value: propertyValue.value };
}

function stringArray(field: CollaborationFieldPlan, value: unknown): string[] {
  if (!Array.isArray(value) || !value.every((entry) => typeof entry === "string")) {
    throw new Error(`Collaboration field ${field.path} must be a string array.`);
  }
  return value;
}

function structuredArray(
  field: CollaborationFieldPlan,
  value: unknown
): ReadonlyArray<DocumentRecord> {
  if (!Array.isArray(value) || !value.every(isRecord)) {
    throw new Error(`Collaboration field ${field.path} must be an object array.`);
  }
  return value;
}

function setStructuredList(list: LoroList, values: ReadonlyArray<DocumentRecord>): void {
  writeList(list, values);
}

function structuredRecord(
  field: CollaborationFieldPlan,
  value: unknown
): DocumentRecord {
  if (!isRecord(value)) {
    throw new Error(`Collaboration field ${field.path} must be an object.`);
  }
  return value;
}

function setStructuredMap(
  map: LoroMap,
  previous: DocumentRecord,
  next: DocumentRecord
): void {
  const nextKeys = new Set(Object.keys(next));
  for (const key of Object.keys(previous)) {
    if (!nextKeys.has(key)) {
      map.delete(key);
    }
  }
  for (const [key, nextEntry] of Object.entries(next)) {
    const previousEntry = previous[key];
    if (areWireValuesEqual(previousEntry, nextEntry)) {
      continue;
    }
    if (isRecord(nextEntry)) {
      const child = ensureStructuredMapChild(map, key);
      setStructuredMap(child, isRecord(previousEntry) ? previousEntry : {}, nextEntry);
    } else {
      map.set(key, structuredClone(nextEntry));
    }
  }
}

/**
 * Reserved keys describing an identity-keyed list inside a structured
 * document. A plain object carrying `$keyedBy` is stored as an opaque value
 * instead, so the reader can never mistake authored data for this shape.
 */
const KEYED_LIST_MARKER = "$keyedBy";
const KEYED_LIST_ORDER = "$order";
const KEYED_LIST_ITEMS = "$items";
const KEYED_LIST_IDENTITIES = ["id", "uid"] as const;

function isObjectStorageKind(kind: CollaborationStorageKind): boolean {
  return kind === "structuredMap" || kind === "structuredDocument";
}

/** The identity key a list of objects can be keyed by. */
function keyedListIdentity(values: readonly unknown[]): string | undefined {
  if (values.length === 0) {
    return undefined;
  }
  return KEYED_LIST_IDENTITIES.find((identity) => {
    const seen = new Set<string>();
    return values.every((value) => {
      if (!isRecord(value) || KEYED_LIST_MARKER in value) {
        return false;
      }
      const key = value[identity];
      return typeof key === "string" && key.length > 0 && !seen.has(key) && seen.add(key) !== undefined;
    });
  });
}

/**
 * Writes one structured document level.
 *
 * Strings become text containers so concurrent typing merges by character;
 * lists whose elements carry a stable identity become keyed so two writers
 * adding entries both keep theirs. Everything else stays a plain value, which
 * is last-writer-wins.
 */
function setStructuredDocument(
  map: LoroMap,
  previous: DocumentRecord,
  next: DocumentRecord
): void {
  const nextKeys = new Set(Object.keys(next));
  for (const key of Object.keys(previous)) {
    if (!nextKeys.has(key)) {
      map.delete(key);
    }
  }
  for (const [key, nextEntry] of Object.entries(next)) {
    const previousEntry = previous[key];
    if (areWireValuesEqual(previousEntry, nextEntry)) {
      continue;
    }
    if (typeof nextEntry === "string") {
      // A diff-based update, so a concurrent edit to the same prose merges
      // instead of replacing the other writer's text.
      ensureStructuredDocumentText(map, key).update(nextEntry);
      continue;
    }
    if (Array.isArray(nextEntry)) {
      const identity = keyedListIdentity(nextEntry);
      if (identity !== undefined) {
        setKeyedList(
          ensureStructuredMapChild(map, key),
          identity,
          Array.isArray(previousEntry) ? previousEntry : [],
          nextEntry
        );
      } else {
        map.set(key, structuredClone(nextEntry));
      }
      continue;
    }
    if (isRecord(nextEntry) && !(KEYED_LIST_MARKER in nextEntry)) {
      setStructuredDocument(
        ensureStructuredMapChild(map, key),
        isRecord(previousEntry) ? previousEntry : {},
        nextEntry
      );
      continue;
    }
    map.set(key, structuredClone(nextEntry));
  }
}

function setKeyedList(
  map: LoroMap,
  identity: string,
  previous: readonly unknown[],
  next: readonly unknown[]
): void {
  map.set(KEYED_LIST_MARKER, identity);
  const items = ensureStructuredMapChild(map, KEYED_LIST_ITEMS);
  const previousByIdentity = listByIdentity(previous, identity);
  const nextByIdentity = listByIdentity(next, identity);

  for (const key of previousByIdentity.keys()) {
    if (!nextByIdentity.has(key)) {
      items.delete(key);
    }
  }
  for (const [key, value] of nextByIdentity) {
    setStructuredDocument(
      ensureStructuredMapChild(items, key),
      previousByIdentity.get(key) ?? {},
      value
    );
  }

  setStringList(
    map.ensureMergeableList(KEYED_LIST_ORDER) as LoroList,
    next
      .map((value) => (isRecord(value) ? ownMember(value, identity) : undefined))
      .filter((key): key is string => typeof key === "string")
  );
}

function listByIdentity(
  values: readonly unknown[],
  identity: string
): Map<string, DocumentRecord> {
  const byIdentity = new Map<string, DocumentRecord>();
  for (const value of values) {
    if (!isRecord(value)) {
      continue;
    }
    const key = ownMember(value, identity);
    if (typeof key === "string" && key.length > 0) {
      byIdentity.set(key, value);
    }
  }
  return byIdentity;
}

function ensureStructuredDocumentText(map: LoroMap, key: string): LoroText {
  const existing = map.entries().find(([entryKey]) => entryKey === key)?.[1];
  if (existing !== undefined && !(existing instanceof LoroText)) {
    map.delete(key);
  }
  return map.ensureMergeableText(key);
}

/** Rebuilds one structured document level from its containers. */
function readStructuredDocument(map: LoroMap): DocumentRecord {
  const values: DocumentRecord = {};
  for (const [key, entry] of map.entries()) {
    if (entry instanceof LoroText) {
      defineMember(values, key, entry.toString());
    } else if (entry instanceof LoroMap) {
      defineMember(
        values,
        key,
        entry.get(KEYED_LIST_MARKER) !== undefined ? readKeyedList(entry) : readStructuredDocument(entry)
      );
    } else if (entry instanceof LoroList || entry instanceof LoroMovableList) {
      defineMember(values, key, entry.toJSON());
    } else {
      defineMember(values, key, entry);
    }
  }
  return values;
}

function readKeyedList(map: LoroMap): unknown[] {
  const identity = map.get(KEYED_LIST_MARKER);
  if (typeof identity !== "string") {
    return [];
  }
  const items = map.get(KEYED_LIST_ITEMS);
  if (!(items instanceof LoroMap)) {
    return [];
  }
  const order = map.get(KEYED_LIST_ORDER);
  const declaredOrder = order instanceof LoroList
    ? order.toArray().filter((value): value is string => typeof value === "string")
    : [];

  // Order first, then anything an order rewrite lost: a concurrently added
  // item keeps its place in the document even when the two order lists
  // disagreed.
  const itemKeys = items.keys().slice().sort();
  const seen = new Set<string>();
  const ordered: unknown[] = [];
  for (const key of [...declaredOrder, ...itemKeys]) {
    if (seen.has(key)) {
      continue;
    }
    seen.add(key);
    const child = items.get(key);
    if (!(child instanceof LoroMap)) {
      continue;
    }
    ordered.push({ ...readStructuredDocument(child), [identity]: key });
  }
  return ordered;
}

function ensureStructuredMapChild(map: LoroMap, key: string): LoroMap {
  const existing = map.entries().find(([entryKey]) => entryKey === key)?.[1];
  if (existing !== undefined && !(existing instanceof LoroMap)) {
    map.delete(key);
  }
  return map.ensureMergeableMap(key);
}

/** Plan paths are a small fixed set, so each is split into its segments once. */
const PATH_SEGMENTS = new Map<string, readonly string[]>();

function pathSegments(path: string): readonly string[] {
  let segments = PATH_SEGMENTS.get(path);
  if (segments === undefined) {
    segments = path.split(".");
    PATH_SEGMENTS.set(path, segments);
  }
  return segments;
}

function valueAtPath(value: unknown, path: string): unknown {
  let current = value;
  for (const segment of pathSegments(path)) {
    if (!isRecord(current)) {
      return undefined;
    }
    current = ownMember(current, segment);
  }
  return current;
}

function setValueAtPath(root: DocumentRecord, path: string, value: unknown): void {
  const segments = [...pathSegments(path)];
  const last = segments.pop();
  if (last === undefined) {
    throw new Error("Collaboration field path must not be empty.");
  }
  let current = root;
  for (const segment of segments) {
    let child = ownMember(current, segment);
    if (!isRecord(child)) {
      child = {};
      defineMember(current, segment, child);
    }
    current = child as DocumentRecord;
  }
  defineMember(current, last, value);
}

/**
 * A copy of `document` checked whole against its plan, so a write never starts
 * on a document it would have to refuse part-way through. Optional fields set
 * to null are dropped: the write removes them. A tree's items are put in the
 * order they read back in.
 */
function validatedCollaborationDocument<TDocument extends DocumentObject>(
  plan: CollaborationEntityPlan,
  document: TDocument
): TDocument {
  const copy = structuredClone(document);
  validateCollaborationDocument(plan, copy);
  const index = collaborationPlanIndex(plan);
  for (const field of index.rootFields) {
    deleteNullAtPath(copy, field.path);
  }
  for (const sequence of index.rootSequences) {
    normalizeSequence(index, sequence, copy);
  }
  return copy;
}

/**
 * Drops the optional fields of the items of `sequence` that are set to null,
 * and puts a tree's items in the order they read back in.
 */
function normalizeSequence(
  index: CollaborationPlanIndex,
  sequence: CollaborationFieldPlan,
  parent: unknown
): void {
  const relativePath = index.relativeSequencePath(sequence);
  const items = valueAtPath(parent, relativePath);
  if (!Array.isArray(items)) {
    deleteNullAtPath(parent, relativePath);
    return;
  }
  for (const item of items) {
    for (const field of index.itemFields(sequence)) {
      deleteNullAtPath(item, field.path.slice(`${sequence.path}.*.`.length));
    }
    for (const child of index.childSequences(sequence)) {
      normalizeSequence(index, child, item);
    }
  }
  if (sequence.storage.kind === "tree") {
    items.splice(0, items.length, ...inReadOrder(treePlaces(index, sequence, items), items));
  }
}

/**
 * The `items` of a valid tree, which `places` are the places of, as the tree
 * reads back: each item before the items beneath it, and the items of one
 * parent in the order `items` lists them.
 */
function inReadOrder(places: readonly TreePlace[], items: readonly unknown[]): unknown[] {
  const children = new Map<string | undefined, number[]>();
  places.forEach(({ parent }, at) => {
    const held = children.get(parent);
    if (held === undefined) {
      children.set(parent, [at]);
    } else {
      held.push(at);
    }
  });
  const beneath = (parent: string | undefined): number[] => [...children.get(parent) ?? []].reverse();
  const ordered: unknown[] = [];
  const pending = beneath(undefined);
  for (let at = pending.pop(); at !== undefined; at = pending.pop()) {
    ordered.push(items[at]);
    pending.push(...beneath(places[at]!.identity));
  }
  return ordered;
}

function deleteNullAtPath(root: unknown, path: string): void {
  const segments = pathSegments(path);
  let parent = root;
  for (const segment of segments.slice(0, -1)) {
    if (!isRecord(parent)) {
      return;
    }
    parent = ownMember(parent, segment);
  }
  const last = segments[segments.length - 1];
  if (isRecord(parent) && last !== undefined && ownMember(parent, last) === null) {
    delete parent[last];
  }
}

function validateCollaborationDocument(
  plan: CollaborationEntityPlan,
  value: unknown
): void {
  if (!isRecord(value)) {
    throw new Error("A collaboration document must be an object.");
  }
  const index = collaborationPlanIndex(plan);
  for (const field of index.rootFields) {
    if (!isDerivedField(field)) {
      validateFieldValue(field, valueAtPath(value, field.path));
    }
  }
  for (const sequence of index.rootSequences) {
    validateSequence(index, sequence, value, {});
  }
}

function validateSequence(
  index: CollaborationPlanIndex,
  sequence: CollaborationFieldPlan,
  parent: unknown,
  context: Readonly<Record<string, string>>
): void {
  const relativePath = index.relativeSequencePath(sequence);
  const items = valueAtPath(parent, relativePath);
  if (isAbsent(items)) {
    if (sequence.required) {
      throw new Error(`Collaboration field ${sequence.path} is required.`);
    }
    return;
  }
  if (!Array.isArray(items)) {
    throw new Error(`Collaboration field ${sequence.path} must be an array.`);
  }
  const identityPath = requiredSequenceMetadata(sequence, "identityPath");
  const identityVariable = sequence.storage.identityVariable ?? identityPath;
  const identities = new Set<string>();
  const itemFields = index.itemFields(sequence)
    .filter((itemField) => !isDerivedField(itemField))
    .map((itemField) => ({
      field: itemField,
      itemPath: itemField.path.slice(`${sequence.path}.*.`.length)
    }));
  const childSequences = index.childSequences(sequence);
  for (const item of items) {
    const identity = requiredIdentity(item, identityPath);
    if (identities.has(identity)) {
      throw new Error(`Collaboration field ${sequence.path} contains duplicate identity ${identity}.`);
    }
    identities.add(identity);
    const itemContext = { ...context, [identityVariable]: identity };
    for (const { field: itemField, itemPath } of itemFields) {
      validateFieldValue(itemField, valueAtPath(item, itemPath));
    }
    for (const child of childSequences) {
      validateSequence(index, child, item, itemContext);
    }
  }
  if (sequence.storage.kind === "tree") {
    validateTree(sequence, treePlaces(index, sequence, items));
  }
}

/**
 * A required field must be present and satisfy its codec. An optional field
 * may be absent or null, which removes it; a present value must satisfy its
 * codec.
 */
function validateFieldValue(field: CollaborationFieldPlan, value: unknown): void {
  if (isAbsent(value)) {
    if (field.required) {
      throw new Error(`Collaboration field ${field.path} is required.`);
    }
    return;
  }
  switch (field.storage.kind) {
    case "scalar":
      scalarValue(field, value);
      return;
    case "text":
      if (field.value.codec === "richText") {
        validateRichText(field, value);
      } else {
        textValue(field, value);
      }
      return;
    case "orderedList":
      stringArray(field, value);
      return;
    case "structuredList":
      structuredArray(field, value);
      return;
    case "structuredMap":
    case "structuredDocument":
      structuredRecord(field, value);
      return;
    case "derivedIdentity":
    case "derivedRevision":
    case "keyedSequence":
    case "tree":
      return;
    case "treeParent":
      if (typeof value !== "string") {
        throw new Error(`Collaboration field ${field.path} must be a string.`);
      }
      return;
  }
}

function requiredIdentity(value: unknown, identityPath: string): string {
  const identity = valueAtPath(value, identityPath);
  if (typeof identity !== "string" || identity.length === 0) {
    throw new Error(`Collaboration identity ${identityPath} must be a non-empty string.`);
  }
  return identity;
}

function uniqueStableIdentities(identities: readonly string[]): string[] {
  const seen = new Set<string>();
  return identities.filter((identity) => {
    if (identity.length === 0 || seen.has(identity)) {
      return false;
    }
    seen.add(identity);
    return true;
  });
}

function setText(text: LoroText, value: string): void {
  text.update(value);
}

function setStringList(list: LoroList, values: readonly string[]): void {
  writeList(list, values);
}

/**
 * Rewrites a list to `desired` as the deletions and insertions of a longest
 * common subsequence, so an entry both versions hold keeps its identity and an
 * entry another writer inserts concurrently survives the merge.
 */
function writeList(list: LoroList, desired: readonly unknown[]): void {
  const current = list.toJSON() as unknown[];
  let start = 0;
  while (
    start < current.length
    && start < desired.length
    && areWireValuesEqual(current[start], desired[start])
  ) {
    start += 1;
  }
  let currentEnd = current.length;
  let desiredEnd = desired.length;
  while (
    currentEnd > start
    && desiredEnd > start
    && areWireValuesEqual(current[currentEnd - 1], desired[desiredEnd - 1])
  ) {
    currentEnd -= 1;
    desiredEnd -= 1;
  }
  const rows = currentEnd - start;
  const columns = desiredEnd - start;
  const width = columns + 1;
  const same = (row: number, column: number): boolean =>
    areWireValuesEqual(current[start + row], desired[start + column]);
  // common[row * width + column] is the longest common subsequence of the
  // current entries from `row` and the desired entries from `column`.
  const common = new Uint32Array((rows + 1) * width);
  for (let row = rows - 1; row >= 0; row -= 1) {
    for (let column = columns - 1; column >= 0; column -= 1) {
      common[row * width + column] = same(row, column)
        ? common[(row + 1) * width + column + 1]! + 1
        : Math.max(common[(row + 1) * width + column]!, common[row * width + column + 1]!);
    }
  }
  let position = start;
  let row = 0;
  let column = 0;
  while (row < rows || column < columns) {
    if (row < rows && column < columns && same(row, column)) {
      position += 1;
      row += 1;
      column += 1;
    } else if (
      column < columns
      && (row === rows || common[row * width + column + 1]! >= common[(row + 1) * width + column]!)
    ) {
      list.insert(position, desired[start + column]);
      position += 1;
      column += 1;
    } else {
      list.delete(position, 1);
      row += 1;
    }
  }
}

/**
 * Two values are the same wire value when they serialise to the same JSON,
 * whatever order their properties were built in: a materialised item and the
 * editor's copy of it must compare equal, or every save re-walks the document.
 */
function areWireValuesEqual(left: unknown, right: unknown): boolean {
  return areJsonValuesEqual(left, right);
}

function isRecord(value: unknown): value is DocumentRecord {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}
