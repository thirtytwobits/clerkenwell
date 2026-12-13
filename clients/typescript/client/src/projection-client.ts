/**
 * Copyright (c) 2026 Scott A Dixon
 *
 * The projection session protocol over an {@link RpcSocket}: the transport
 * `subscribeProjection` and `watchProjection` follow, mutations and commands.
 */
import type {
  CommandName,
  CommandParams,
  CommandResult,
  MutationName,
  MutationParams,
  MutationResult,
  ProjectionModel,
  ProjectionName,
  ProjectionParams
} from "./projection-model.js";
import type {
  ChangeCursor,
  DocumentChanged,
  DocumentCreateRequest,
  DocumentDeleteRequest,
  DocumentReversals,
  DocumentRevertRequest,
  DocumentWatchRequest,
  DocumentWatchUpdate
} from "./document-history.js";
import type { ProjectionTransport } from "./projection-subscription.js";
import {
  PROJECTION_COMMAND_METHOD,
  PROJECTION_MUTATE_METHOD,
  PROJECTION_RESYNC_METHOD,
  PROJECTION_SUBSCRIBE_METHOD,
  PROJECTION_UNSUBSCRIBE_METHOD,
  type ProjectionCommandAccepted,
  type ProjectionMutationAccepted,
  type ProjectionResyncAccepted,
  type ProjectionSubscribeAccepted,
  type ProjectionUnsubscribeAccepted
} from "./protocol.js";
import { RpcError, type RpcNotification, type RpcSocket, type RpcSocketState } from "./rpc-socket.js";

export class ProjectionClient<M extends ProjectionModel = ProjectionModel> implements ProjectionTransport<M> {
  constructor(readonly socket: RpcSocket) {}

  addNotificationListener(listener: (notification: RpcNotification) => void): () => void {
    return this.socket.addNotificationListener(listener);
  }

  addConnectionStateListener(listener: (state: RpcSocketState) => void): () => void {
    return this.socket.addConnectionStateListener(listener);
  }

  /** Whether the server refused a request, rather than the request being lost with its connection. */
  isRefusal(error: unknown): boolean {
    return error instanceof RpcError;
  }

  projectionSubscribe<K extends ProjectionName<M>>(
    projection: K,
    params: ProjectionParams<M, K>,
    options: { readonly held?: unknown } = {}
  ): Promise<ProjectionSubscribeAccepted> {
    return this.socket.call(PROJECTION_SUBSCRIBE_METHOD, {
      projection,
      params,
      ...(options.held === undefined ? {} : { held: options.held })
    });
  }

  /** Starts an incarnation-scoped watch, optionally resuming from the last processed event. */
  documentWatch(request: DocumentWatchRequest): Promise<{ subscription_id: number; cursor: ChangeCursor }> {
    return this.socket.call("document.watch", request);
  }

  documentUnwatch(subscriptionId: number): Promise<{ subscription_id: number }> {
    return this.socket.call("document.unwatch", { subscription_id: subscriptionId });
  }

  addDocumentWatchListener(listener: (update: DocumentWatchUpdate) => void): () => void {
    return this.socket.addNotificationListener(({ method, params }) => {
      if (method === "document.change") listener(params as DocumentWatchUpdate);
    });
  }

  /**
   * Reverses journalled changes as the session's principal, newest first. The
   * changes of one store are reversed as one change of the store, every one of
   * them or none.
   */
  documentRevert(request: DocumentRevertRequest): Promise<DocumentReversals> {
    return this.socket.call("document.revert", request);
  }

  /**
   * Creates a collaborative document as the session's principal. A creation
   * of a document the store holds is refused.
   */
  documentCreate(request: DocumentCreateRequest): Promise<DocumentChanged> {
    return this.socket.call("document.create", request);
  }

  /**
   * Deletes a collaborative document as the session's principal. The
   * reversal of the change the deletion answers with restores the document.
   */
  documentDelete(request: DocumentDeleteRequest): Promise<DocumentChanged> {
    return this.socket.call("document.delete", request);
  }

  projectionResync(subscriptionId: number, authoringFrontier?: string): Promise<ProjectionResyncAccepted> {
    return this.socket.call(PROJECTION_RESYNC_METHOD, {
      subscription_id: subscriptionId,
      ...(authoringFrontier === undefined ? {} : { authoring_frontier: authoringFrontier })
    });
  }

  projectionUnsubscribe(subscriptionId: number): Promise<ProjectionUnsubscribeAccepted> {
    return this.socket.call(PROJECTION_UNSUBSCRIBE_METHOD, { subscription_id: subscriptionId });
  }

  /** Runs a mutation, resolving with its result. */
  async projectionMutate<K extends MutationName<M>>(
    mutation: K,
    params: MutationParams<M, K>,
    options: { readonly operationId?: string; readonly baseRevision?: number } = {}
  ): Promise<MutationResult<M, K>> {
    const accepted = await this.socket.call<ProjectionMutationAccepted<M>>(PROJECTION_MUTATE_METHOD, {
      mutation,
      params,
      ...(options.operationId === undefined ? {} : { operation_id: options.operationId }),
      ...(options.baseRevision === undefined ? {} : { base_revision: options.baseRevision })
    });
    if (accepted.result.mutation !== mutation) {
      throw new Error(`Expected a ${mutation} result, received ${accepted.result.mutation}.`);
    }
    return accepted.result.value as MutationResult<M, K>;
  }

  /** Runs a command, resolving with its result. */
  async projectionCommand<K extends CommandName<M>>(
    command: K,
    params: CommandParams<M, K>,
    options: { readonly operationId?: string } = {}
  ): Promise<CommandResult<M, K>> {
    const accepted = await this.socket.call<ProjectionCommandAccepted<M>>(PROJECTION_COMMAND_METHOD, {
      command,
      params,
      ...(options.operationId === undefined ? {} : { operation_id: options.operationId })
    });
    if (accepted.result.command !== command) {
      throw new Error(`Expected a ${command} result, received ${accepted.result.command}.`);
    }
    return accepted.result.value as CommandResult<M, K>;
  }
}
