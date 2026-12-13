/**
 * Copyright (c) 2026 Scott A Dixon
 *
 * The React-free client. It never loads the CRDT runtime; replicas come from
 * `@clerkenwell/client/replica`. Only what this file names is public.
 */

// The authoring runtime, its sessions and their controllers.
export type {
  AuthoringDraftOperations,
  AuthoringExchangeMode,
  AuthoringResourceIdentity,
  AuthoringRuntimeListener,
  AuthoringRuntimeState,
  AuthoringSession,
  AuthoringSessionController,
  AuthoringSessionStatus,
  AuthoringTextStageConfirmation,
  AuthoringTextStageController,
  QueuedAuthoringOperation,
  RedactedAuthoringRuntimeDiagnostic,
  RedactedAuthoringSessionDiagnostic
} from "./authoring-session.js";
export { AuthoringRuntime, redactedAuthoringRuntimeDiagnostic } from "./authoring-runtime.js";
export type { AuthoringSessionHandle } from "./authoring-runtime.js";
export { authoringSessionAcceptsDraft } from "./authoring-state-machine.js";

// A document's session kept in step with its store over a projection session.
export type {
  LiveDocument,
  LiveDocumentOptions,
  LiveDocumentReplicas,
  LiveDocumentTransport
} from "./live-document.js";
export { openLiveDocument } from "./live-document.js";

// The authoring state every collaborative entity's projection delivers.
export type {
  AuthoringPeerBlock,
  AuthoringState,
  AuthoringStatePatch,
  CollaborationExchangeMode
} from "./authoring-state.js";

// What an application persists of the runtime.
export type {
  PersistedAuthoringDraftOperations,
  PersistedAuthoringResourceIdentity,
  PersistedAuthoringRuntimeState,
  PersistedAuthoringSessionState,
  PersistedQueuedAuthoringOperation
} from "./authoring-persistence.js";
export {
  durableSessions,
  fromPersistedRuntime,
  sameSessions,
  toPersistedRuntime
} from "./authoring-persistence.js";

// Plans, as generated bindings instantiate them.
export type {
  AuthoringPlan,
  AuthoringPolicyKind,
  BlobRef,
  CollaborationConflictPolicy,
  CollaborationEntityPlan,
  CollaborationFieldPlan,
  CollaborationFieldStorage,
  CollaborationPlanTextFieldPath,
  CollaborationReplicaDocument,
  CollaborationStorageKind,
  CollaborationValueCodec,
  CollaborationWriterKind,
  CollaborationWriterPolicy,
  ProjectionCompositionPlan,
  ProjectionCompositionPlans
} from "./plans.js";
export { isBlobRef, resolveCollaborationContainer } from "./plans.js";
export { conflictingFieldPaths, creationConflictingFieldPaths } from "./conflict-policy.js";

// A projection model's names, parameters and payloads.
export type {
  CommandContract,
  CommandName,
  CommandParams,
  CommandResult,
  MutationContract,
  MutationName,
  MutationParams,
  MutationResult,
  ProjectionContract,
  ProjectionModel,
  ProjectionName,
  ProjectionParams,
  ProjectionPatch,
  ProjectionSnapshot,
  ProjectionTransportCommandResult,
  ProjectionTransportMutationResult,
  ProjectionTransportPatch,
  ProjectionTransportSnapshot
} from "./projection-model.js";

// The session protocol on the wire.
export type {
  ProjectionCommandAccepted,
  ProjectionCommandRequest,
  ProjectionErrorCode,
  ProjectionErrorEnvelope,
  ProjectionMutationAccepted,
  ProjectionMutationRequest,
  ProjectionResyncAccepted,
  ProjectionResyncRequest,
  ProjectionSubscribeAccepted,
  ProjectionSubscribeRequest,
  ProjectionTransportEvent,
  ProjectionUnsubscribeAccepted,
  ProjectionUnsubscribeRequest
} from "./protocol.js";
export {
  PROJECTION_COMMAND_METHOD,
  PROJECTION_MUTATE_METHOD,
  PROJECTION_RESYNC_METHOD,
  PROJECTION_SUBSCRIBE_METHOD,
  PROJECTION_UNSUBSCRIBE_METHOD,
  PROJECTION_UPDATE_NOTIFICATION,
  isProjectionTransportEvent
} from "./protocol.js";

// The socket, the projection client, subscription and materialisation.
export type {
  RpcNotification,
  RpcSocketOptions,
  RpcSocketState,
  RpcSocketStatus,
  WebSocketLike
} from "./rpc-socket.js";
export type { FrameSession, FrameTransport } from "./frame-socket.js";
export { FrameSocket } from "./frame-socket.js";
export { RpcError, RpcSocket } from "./rpc-socket.js";

// The timers and clock the client waits by.
export type { Timers } from "./timers.js";
export { PLATFORM_TIMERS } from "./timers.js";
export { ProjectionClient } from "./projection-client.js";
export type {
  ProjectionConnectionState,
  ProjectionNotification,
  ProjectionSubscribeTransport,
  ProjectionSubscription,
  ProjectionTransport,
  ProjectionWatch
} from "./projection-subscription.js";
export { subscribeProjection, watchProjection } from "./projection-subscription.js";
export type {
  MaterializedProjection,
  MaterializedProjectionFor,
  MaterializedProjectionValue,
  ProjectionMaterializerState
} from "./materialize.js";
export {
  ProjectionMaterializerError,
  applyProjectionEvent,
  createProjectionMaterializerState
} from "./materialize.js";

// Text binding.
export type {
  TextBinding,
  TextBindingChange,
  TextEdit,
  TextEmbed,
  TextLineValue,
  TextMarkEdit,
  TextMarks,
  TextPlace,
  TextRange,
  TextSelection
} from "./text-binding.js";
export { validateTextEdits } from "./text-binding.js";

export { changeCursor, type ChangeCursor, type ChangeDelta, type ChangeSegment, type DocumentChange, type DocumentChanged, type DocumentCreateRequest, type DocumentDeleteRequest, type DocumentReversal, type DocumentReversals, type DocumentRevertRequest, type DocumentRevertTarget, type DocumentWatchRequest, type DocumentWatchUpdate } from "./document-history.js";
