/**
 * Copyright (c) 2026 Scott A Dixon
 *
 * A live document: one collaborative document's session in an authoring
 * runtime, kept in step with its store over a projection session. It watches
 * the document's authoring state, gives the runtime each accepted state, and
 * sends what the session holds unsent as imports.
 */
import type { AuthoringRuntime, AuthoringSessionHandle } from "./authoring-runtime.js";
import type {
  AuthoringResourceIdentity,
  AuthoringSession,
  AuthoringSessionController,
  QueuedAuthoringOperation
} from "./authoring-session.js";
import { createAuthoringOperationId } from "./authoring-state-machine.js";
import type { AuthoringPeerBlock, AuthoringState } from "./authoring-state.js";
import type { ChangeCursor } from "./document-history.js";
import type { CollaborationEntityPlan, ProjectionCompositionPlans } from "./plans.js";
import type {
  MutationName,
  MutationParams,
  MutationResult,
  ProjectionModel,
  ProjectionName,
  ProjectionParams
} from "./projection-model.js";
import {
  watchProjection,
  type ProjectionTransport,
  type ProjectionWatch
} from "./projection-subscription.js";
import { RpcError } from "./rpc-socket.js";
import { PLATFORM_TIMERS, type Timers } from "./timers.js";

/** The category of the refusal that requires a session's replica to be replaced. */
const RESYNC_REQUIRED = "collaboration_resync_required";

/** The category of an import whose request was lost with its connection. */
const CONNECTION_LOST = "connection_lost";

/**
 * The replicas of one collaborative entity, as a live document makes them:
 * `CollaborationDrafts` of `@clerkenwell/client/replica`.
 */
export interface LiveDocumentReplicas<TDraft, TTextFieldPath extends string = string> {
  readonly entity: string;
  readonly plan: CollaborationEntityPlan;
  /** Refuses accepted state written under another schema version. */
  requireSchemaVersion(actual: number): void;
  /** A replica holding the history an update carries, writing under peers of `peers`. */
  fromUpdate(updateBase64: string, peers: AuthoringPeerBlock): {
    controller(): AuthoringSessionController<TDraft, TTextFieldPath>;
  };
}

/** The session a live document watches its authoring state on and sends its imports on. */
export interface LiveDocumentTransport<M extends ProjectionModel = ProjectionModel>
  extends ProjectionTransport<M> {
  projectionMutate<K extends MutationName<M>>(
    mutation: K,
    params: MutationParams<M, K>
  ): Promise<MutationResult<M, K>>;
}

export interface LiveDocumentOptions<
  M extends ProjectionModel,
  TDraft,
  TTextFieldPath extends string = string
> {
  readonly client: LiveDocumentTransport<M>;
  /** The runtime that holds the document's session. */
  readonly runtime: AuthoringRuntime;
  readonly plans: ProjectionCompositionPlans<ProjectionName<M>>;
  readonly replicas: LiveDocumentReplicas<TDraft, TTextFieldPath>;
  /**
   * The parameters that name the document to its authoring state and to its
   * import mutation: its id, unless the entity has one document, and the
   * parameters that choose its store.
   */
  readonly params: Readonly<Record<string, string>>;
  /** The key of the document's session in the runtime. */
  readonly resourceKey: string;
  /** The id of each import the document sends; a random UUID when absent. */
  readonly operationId?: () => string;
  /** Why the document's imports are made, as its history records it. */
  readonly intent?: string;
  /** The timers the wait before an import runs by; the platform's when absent. */
  readonly timers?: Timers;
  /** How long after an edit the document sends what it holds unsent; 0 when absent. */
  readonly delayMs?: number;
  /** Called when {@link LiveDocument.session} or {@link LiveDocument.problem} changes. */
  readonly onChange?: () => void;
  /** Called with the change the store journalled for each import the document sent. */
  readonly onAccepted?: (change: ChangeCursor) => void;
}

/** One collaborative document kept in step with its store. */
export interface LiveDocument<TDraft, TTextFieldPath extends string = string> {
  readonly resource: AuthoringResourceIdentity;
  /**
   * The document's session in the runtime. `undefined` until the store's
   * state arrives and while the store holds no such document. The session of
   * a document whose history the store replaced is a new one. The document
   * names no session the runtime has closed, so a listener of the runtime
   * reads this session whenever the runtime tells of a change.
   */
  readonly session: AuthoringSessionHandle<TDraft, TTextFieldPath> | undefined;
  /**
   * Why the document is not in step with its store: the error of its watch,
   * or of the last import it sent. `undefined` while it is in step.
   */
  readonly problem: unknown;
  /** Resolves when the store's state has arrived, and rejects when the store refuses the watch. */
  readonly opened: Promise<void>;
  /**
   * Sends what the session holds unsent without waiting for the delay.
   * Resolves with true once the store holds everything the session holds,
   * and with false once the store has refused some of it or the connection
   * that carried it is lost.
   */
  flush(): Promise<boolean>;
  /**
   * Sends what the session holds unsent, ends the watch and releases the
   * replica. A session the store has not accepted everything of stays in the
   * runtime, without a replica.
   */
  close(): Promise<void>;
}

/** What a generated import mutation answers with. */
interface ImportAcknowledgement {
  accepted_frontier_base64: string;
  missing_update_base64: string;
  change?: ChangeCursor;
}

/** Opens a live document. Its session is in `options.runtime` once {@link LiveDocument.opened} resolves. */
export function openLiveDocument<
  M extends ProjectionModel,
  TDraft,
  TTextFieldPath extends string = string
>(options: LiveDocumentOptions<M, TDraft, TTextFieldPath>): LiveDocument<TDraft, TTextFieldPath> {
  return new SessionLiveDocument(options);
}

class SessionLiveDocument<M extends ProjectionModel, TDraft, TTextFieldPath extends string>
implements LiveDocument<TDraft, TTextFieldPath> {
  readonly resource: AuthoringResourceIdentity;
  readonly opened: Promise<void>;
  session: AuthoringSessionHandle<TDraft, TTextFieldPath> | undefined;

  readonly #options: LiveDocumentOptions<M, TDraft, TTextFieldPath>;
  readonly #timers: Timers;
  readonly #stopRuntime: () => void;
  readonly #stopConnection: () => void;
  /** The peer blocks each import this document queued is written under, by operation id. */
  readonly #nonces = new Map<string, readonly string[]>();
  #watch: ProjectionWatch | undefined;
  #timer: { readonly handle: unknown } | null = null;
  #sending: Promise<void> | null = null;
  /** The operations of the import the store last refused, which are not sent again as they are. */
  #refused: string | null = null;
  /** Whether an import waits for the session's connection to return. */
  #awaitsConnection = false;
  /** Why the watch delivers no state, and why the last import was not accepted. */
  #unwatched: unknown;
  #unaccepted: unknown;
  #closed = false;

  constructor(options: LiveDocumentOptions<M, TDraft, TTextFieldPath>) {
    this.#options = options;
    this.#timers = options.timers ?? PLATFORM_TIMERS;
    this.resource = { entity: options.replicas.entity, resourceKey: options.resourceKey };
    this.#stopRuntime = options.runtime.subscribe(() => this.#consider());
    this.#stopConnection = options.client.addConnectionStateListener(({ status }) => {
      if (status === "connected" && this.#awaitsConnection) {
        this.#awaitsConnection = false;
        this.#consider();
      }
    });
    const projection = options.replicas.plan.authoringState.projection as ProjectionName<M>;
    this.opened = watchProjection<M, ProjectionName<M>>({
      client: options.client,
      plans: options.plans,
      projection,
      params: options.params as ProjectionParams<M, ProjectionName<M>>,
      ...(options.timers === undefined ? {} : { timers: options.timers }),
      onValue: (state) => this.#adopt(state as AuthoringState | null),
      onError: (error) => this.#report({ unwatched: error })
    }).then(
      async (watch) => {
        if (this.#closed) {
          await watch.unsubscribe();
          return;
        }
        this.#watch = watch;
      },
      (error: unknown) => {
        this.#report({ unwatched: error });
        throw error;
      }
    );
    // The document reports a refused watch as its problem; a caller that does
    // not await `opened` leaves no rejection unhandled.
    this.opened.catch(() => undefined);
  }

  get problem(): unknown {
    return this.#unaccepted ?? this.#unwatched;
  }

  async flush(): Promise<boolean> {
    // A bound text edit reaches the session's draft in a microtask of its own.
    await Promise.resolve();
    for (;;) {
      this.#cancelTimer();
      if (this.#sending === null) {
        if (this.#unsent() === undefined) {
          return this.#unaccepted === undefined;
        }
        this.#begin();
      }
      await this.#sending;
      if (this.#awaitsConnection) {
        return false;
      }
    }
  }

  async close(): Promise<void> {
    if (this.#closed) {
      return;
    }
    await this.flush();
    this.#closed = true;
    this.#cancelTimer();
    this.#stopRuntime();
    this.#stopConnection();
    const watch = this.#watch;
    this.#watch = undefined;
    const { runtime } = this.#options;
    this.session = undefined;
    runtime.detachController(this.resource);
    if (runtime.session(this.resource)?.status === "clean") {
      runtime.remove(this.resource);
    }
    await watch?.unsubscribe();
  }

  /** Gives the runtime one delivery of the document's authoring state, or its removal. */
  #adopt(state: AuthoringState | null): void {
    if (this.#closed) {
      return;
    }
    const { runtime, replicas } = this.#options;
    const before = this.session;
    if (state === null) {
      this.session = undefined;
      runtime.remove(this.resource);
      this.#refused = null;
      this.#unaccepted = undefined;
    } else {
      replicas.requireSchemaVersion(state.schema_version);
      const controller = () => replicas.fromUpdate(state.update_base64, state.peer_block).controller();
      const accepted = {
        updateBase64: state.update_base64,
        acceptedFrontierBase64: state.accepted_frontier_base64,
        schemaVersion: state.schema_version,
        acceptedRevision: state.accepted_frontier_base64
      };
      const live = runtime.authoringSession<TDraft, TTextFieldPath>(this.resource);
      if (live === undefined) {
        const created = controller();
        if (runtime.session(this.resource) === undefined) {
          const document = created.currentDraft?.();
          if (document === undefined) {
            created.dispose?.();
            throw new Error(`${this.resource.entity} authoring cannot read the store's document.`);
          }
          runtime.open<TDraft>({
            resource: this.resource,
            policy: "collaborative",
            schemaVersion: state.schema_version,
            acceptedRevision: state.accepted_frontier_base64,
            supportedExchangeModes: [...state.exchange_modes],
            baseline: document,
            draft: document
          });
          this.session = runtime.ensureController(this.resource, () => created);
        } else {
          // The runtime holds pending work of the document from before it was opened.
          this.session = runtime.ensureController(this.resource, () => created);
          this.session.adoptAccepted(accepted);
        }
      } else if (state.replaces_held) {
        // The runtime closes the session of the history it replaces before it holds the new one.
        this.session = undefined;
        this.session = runtime.replaceHistory(this.resource, {
          create: controller,
          acceptedRevision: state.accepted_frontier_base64
        });
      } else {
        this.session = live;
        live.adoptAccepted(accepted);
      }
    }
    const problem = this.problem;
    this.#unwatched = undefined;
    if (before !== this.session || problem !== this.problem) {
      this.#options.onChange?.();
    }
    this.#consider();
  }

  /** Records why the watch delivers no state, or why the last import was not accepted. */
  #report(reported: { unwatched: unknown } | { unaccepted: unknown }): void {
    if (this.#closed) {
      return;
    }
    const problem = this.problem;
    if ("unwatched" in reported) {
      this.#unwatched = reported.unwatched;
    } else {
      this.#unaccepted = reported.unaccepted;
    }
    if (problem !== this.problem) {
      this.#options.onChange?.();
    }
  }

  #cancelTimer(): void {
    if (this.#timer !== null) {
      this.#timers.cancel(this.#timer.handle);
      this.#timer = null;
    }
  }

  /** Schedules an import when the session holds something unsent and none is on its way. */
  #consider(): void {
    if (this.#closed || this.#sending !== null || this.#timer !== null || this.#awaitsConnection) {
      return;
    }
    if (this.#unsent() === undefined) {
      return;
    }
    const timer = {
      handle: this.#timers.schedule(() => {
        if (this.#timer === timer) {
          this.#timer = null;
          this.#begin();
        }
      }, this.#options.delayMs ?? 0)
    };
    this.#timer = timer;
  }

  /**
   * What the session holds for the store to take: an import queued again
   * after its connection was lost, or the operations its replica made since
   * the newest accepted state. Operations the store refused wait until the
   * draft changes.
   */
  #unsent(): "queued" | "draft" | undefined {
    const session = this.#options.runtime.session<TDraft>(this.resource);
    if (session === undefined || this.session === undefined) {
      return undefined;
    }
    if (session.queuedOperations.some(({ state }) => state === "sending")) {
      return undefined;
    }
    if (session.queuedOperations.some(({ state }) => state === "queued")) {
      return "queued";
    }
    const operations = session.draftOperations;
    if (operations === undefined || operations.updateBase64 === this.#refused) {
      return undefined;
    }
    const blocked = session.queuedOperations.length > 0;
    const sendable = blocked
      ? session.status === "commitPending" || session.status === "commitRejected"
      : session.status === "modified";
    return sendable ? "draft" : undefined;
  }

  #begin(): void {
    if (this.#sending !== null) {
      return;
    }
    // The import is on its way from here: queueing it publishes the runtime's
    // state before its request is made.
    let sent!: () => void;
    this.#sending = new Promise((resolve) => { sent = resolve; });
    void this.#send().finally(() => {
      this.#sending = null;
      sent();
      this.#consider();
    });
  }

  /** The import to send: the one queued again, or a new one of the session's unsent operations. */
  #next(): QueuedAuthoringOperation<TDraft> | undefined {
    const { runtime } = this.#options;
    const unsent = this.#unsent();
    if (unsent === undefined) {
      return undefined;
    }
    let session = runtime.session<TDraft>(this.resource) as AuthoringSession<TDraft>;
    if (unsent === "draft") {
      if (session.queuedOperations.length > 0) {
        // The draft changed since the store refused its operations: they go again as one import.
        runtime.supersedeBlocked(this.resource);
        session = runtime.session<TDraft>(this.resource) as AuthoringSession<TDraft>;
      }
      const operations = session.draftOperations;
      if (session.status !== "modified" || operations === undefined) {
        return undefined;
      }
      const operationId = (this.#options.operationId ?? createAuthoringOperationId)();
      this.#nonces.set(operationId, operations.peerNonces);
      runtime.queue<TDraft>(this.resource, {
        operationId,
        schemaVersion: session.schemaVersion,
        exchangeMode: "incremental",
        baseRevision: operations.baseFrontierBase64,
        updateBase64: operations.updateBase64,
        document: session.draft
      });
      session = runtime.session<TDraft>(this.resource) as AuthoringSession<TDraft>;
    }
    return session.queuedOperations.find(({ state }) => state === "queued");
  }

  async #send(): Promise<void> {
    const { runtime, client, replicas } = this.#options;
    const operation = this.#next();
    if (operation === undefined || operation.updateBase64 === undefined) {
      return;
    }
    const { operationId } = operation;
    runtime.beginReplay(this.resource, operationId);
    const mutation = replicas.plan.authoringState.importMutation as MutationName<M>;
    const params = {
      ...this.#options.params,
      operation_id: operationId,
      collaboration_schema_version: operation.schemaVersion,
      fence: { kind: "frontier" },
      exchange_mode: "incremental",
      base_frontier_base64: operation.baseRevision,
      update_base64: operation.updateBase64,
      peer_nonces: [...this.#nonces.get(operationId) ?? []],
      ...(this.#options.intent === undefined ? {} : { intent: this.#options.intent })
    };
    let accepted: ImportAcknowledgement;
    try {
      accepted = await client.projectionMutate(
        mutation,
        params as MutationParams<M, MutationName<M>>
      ) as ImportAcknowledgement;
    } catch (error) {
      if (this.#closed) {
        return;
      }
      const message = error instanceof Error ? error.message : String(error);
      if (!client.isRefusal(error)) {
        // The store may have taken the import: it goes again under the same id.
        this.#awaitsConnection = true;
        runtime.rejectIfQueued<TDraft>({
          resource: this.resource,
          operationId,
          category: CONNECTION_LOST,
          message,
          retryable: true
        });
        this.#report({ unaccepted: error });
        return;
      }
      this.#nonces.delete(operationId);
      const category = refusalCategory(error);
      this.#refused = operation.updateBase64;
      runtime.rejectIfQueued<TDraft>({
        resource: this.resource,
        operationId,
        category,
        message,
        retryable: false
      });
      this.#report({ unaccepted: error });
      if (category === RESYNC_REQUIRED) {
        void this.#watch?.resync().catch((failure: unknown) => this.#report({ unwatched: failure }));
      }
      return;
    }
    this.#nonces.delete(operationId);
    if (this.#closed) {
      return;
    }
    const frontier = accepted.accepted_frontier_base64;
    const session = this.session;
    const queued = runtime.session<TDraft>(this.resource)?.queuedOperations
      .some((candidate) => candidate.operationId === operationId) ?? false;
    if (session !== undefined && queued) {
      session.adoptAccepted({
        updateBase64: accepted.missing_update_base64,
        acceptedFrontierBase64: frontier,
        acceptedRevision: frontier
      });
      runtime.acknowledgeIfQueued<TDraft>({
        resource: this.resource,
        operationId,
        document: session.draftAt(frontier),
        acceptedRevision: frontier
      });
    }
    this.#report({ unaccepted: undefined });
    if (accepted.change !== undefined) {
      this.#options.onAccepted?.(accepted.change);
    }
  }
}

/** The category of a refused import: the conflict the store names, or the protocol's code. */
function refusalCategory(error: unknown): string {
  if (!(error instanceof RpcError) || error.projectionError === null) {
    return "refused";
  }
  const { details, code } = error.projectionError;
  if (details !== null && typeof details === "object") {
    const { conflict_kind: kind } = details as { conflict_kind?: unknown };
    if (typeof kind === "string") {
      return kind;
    }
  }
  return code;
}
