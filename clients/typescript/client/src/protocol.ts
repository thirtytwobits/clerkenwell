/**
 * Copyright (c) 2026 Scott A Dixon
 *
 * Projection session protocol: subscribe, resync, unsubscribe, mutate and
 * command requests, their accepted results, pushed events and typed rejections.
 */
import type {
  CommandName,
  CommandParams,
  MutationName,
  MutationParams,
  ProjectionModel,
  ProjectionTransportCommandResult,
  ProjectionTransportMutationResult,
  ProjectionTransportPatch,
  ProjectionTransportSnapshot
} from "./projection-model.js";

export const PROJECTION_SUBSCRIBE_METHOD = "projection.subscribe";
export const PROJECTION_RESYNC_METHOD = "projection.resync";
export const PROJECTION_UNSUBSCRIBE_METHOD = "projection.unsubscribe";
export const PROJECTION_MUTATE_METHOD = "projection.mutate";
export const PROJECTION_COMMAND_METHOD = "projection.command";
export const PROJECTION_UPDATE_NOTIFICATION = "projection.update";

export interface ProjectionSubscribeRequest {
  projection: string;
  params?: unknown;
  /**
   * What an earlier subscription's last update said the client holds. The
   * subscription then sends only what the client lacks.
   */
  held?: unknown;
}

export interface ProjectionResyncRequest {
  subscription_id: number;
  authoring_frontier?: string;
}

export interface ProjectionUnsubscribeRequest {
  subscription_id: number;
}

export interface ProjectionMutationRequest<
  M extends ProjectionModel = ProjectionModel,
  TMutation extends MutationName<M> = MutationName<M>
> {
  mutation: TMutation;
  operation_id?: string;
  base_revision?: number;
  params: MutationParams<M, TMutation>;
}

export interface ProjectionCommandRequest<
  M extends ProjectionModel = ProjectionModel,
  TCommand extends CommandName<M> = CommandName<M>
> {
  command: TCommand;
  operation_id?: string;
  params: CommandParams<M, TCommand>;
}

export interface ProjectionSubscribeAccepted {
  subscription_id: number;
  revision: number;
  /**
   * The client already holds what the subscription would send, so no
   * snapshot follows: it keeps what it holds, at `revision`.
   */
  up_to_date?: boolean;
  /**
   * The store holds no document for the authoring state to follow, so no
   * snapshot follows: the client holds nothing of the document, and the
   * subscription sends the document's state once the store holds it.
   */
  absent?: boolean;
}

export interface ProjectionResyncAccepted {
  subscription_id: number;
  from_revision: number;
  revision: number;
}

export interface ProjectionUnsubscribeAccepted {
  removed: boolean;
}

export interface ProjectionMutationAccepted<M extends ProjectionModel = ProjectionModel> {
  operation_id?: string;
  base_revision?: number;
  revision: number;
  result: ProjectionTransportMutationResult<M>;
}

export interface ProjectionCommandAccepted<M extends ProjectionModel = ProjectionModel> {
  operation_id?: string;
  /** The revision the command's effects reach on its connection. */
  revision: number;
  result: ProjectionTransportCommandResult<M>;
}

export type ProjectionTransportEvent<M extends ProjectionModel = ProjectionModel> =
  | {
    kind: "snapshot";
    subscription_id: number;
    revision: number;
    snapshot: ProjectionTransportSnapshot<M>;
    /** What the update leaves the client holding, to send back when it subscribes again. */
    held?: unknown;
  }
  | {
    kind: "patch";
    subscription_id: number;
    from_revision: number;
    to_revision: number;
    patch: ProjectionTransportPatch<M>;
    held?: unknown;
  };

export type ProjectionErrorCode =
  | "unknown_mutation"
  | "unsupported_mutation"
  | "unknown_command"
  | "unsupported_command"
  | "unknown_projection"
  | "unsupported_projection"
  | "invalid_params"
  | "not_found"
  | "conflict"
  | "validation_failed"
  | "proposal_required"
  | "base_revision_in_future"
  | "stale_write"
  | "rate_limit"
  | "cancelled"
  | "interrupted"
  | "internal_error";

export interface ProjectionErrorEnvelope {
  code: ProjectionErrorCode;
  message: string;
  operation: "subscribe" | "resync" | "unsubscribe" | "mutate" | "command";
  retryable: boolean;
  name?: string;
  details?: unknown;
}

export function isProjectionTransportEvent<M extends ProjectionModel = ProjectionModel>(
  value: unknown
): value is ProjectionTransportEvent<M> {
  return isRecord(value) && typeof value.kind === "string";
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return value !== null && typeof value === "object" && !Array.isArray(value);
}
