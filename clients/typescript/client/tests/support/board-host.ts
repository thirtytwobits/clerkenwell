/**
 * Copyright (c) 2026 Scott A Dixon
 *
 * A session stand-in for live-document tests: it serves one board's
 * authoring state to a subscription and takes the board's imports, over a
 * {@link FakeBoardServer}.
 */
import {
  PROJECTION_UPDATE_NOTIFICATION,
  type AuthoringState,
  type AuthoringStatePatch,
  type ChangeCursor,
  type LiveDocumentTransport,
  type ProjectionCompositionPlans,
  type ProjectionConnectionState,
  type ProjectionNotification,
  type ProjectionTransportEvent
} from "@clerkenwell/client";

import type { FakeBoardServer } from "./board-server.js";
import { peerBlock } from "./peers.js";
import { RefusedRequest } from "./projection-transport.js";

export interface BoardImportParams {
  board_id: string;
  operation_id: string;
  collaboration_schema_version: number;
  fence: { kind: "frontier" };
  exchange_mode: "incremental";
  base_frontier_base64: string;
  update_base64: string;
  peer_nonces: string[];
  intent?: string;
}

export interface BoardImportResult {
  board_id: string;
  operation_id: string;
  duplicate: boolean;
  accepted_frontier_base64: string;
  missing_update_base64: string;
  change?: ChangeCursor;
}

export type BoardModel = {
  projections: {
    "boards.authoringState": {
      params: { board_id: string };
      snapshot: AuthoringState | null;
      patch: AuthoringStatePatch;
    };
  };
  mutations: {
    "board.importUpdate": { params: BoardImportParams; result: BoardImportResult };
  };
  commands: Record<never, never>;
};

export const BOARD_COMPOSITION_PLANS = {
  "boards.authoringState": {
    strategy: "replaceOrRemove",
    snapshotMode: "field",
    snapshotField: "state",
    removeMode: "nullSnapshot",
    dependsOn: ["Board"]
  }
} as const satisfies ProjectionCompositionPlans<"boards.authoringState", "Board">;

/** A request lost with its connection, which the host did not answer. */
export class LostRequest extends Error {}

export class BoardHost {
  /** Every import the host was sent, in order. */
  readonly imports: BoardImportParams[] = [];
  /** How the host answers each coming import, in order; it accepts an import it holds no answer for. */
  readonly answers: Array<"refuse" | "lose"> = [];
  /** Whether the host refuses a subscription. */
  refusesWatch = false;
  /** Whether the store holds the board: a subscription to a board it does not hold is sent no snapshot. */
  holdsBoard = true;
  readonly client: LiveDocumentTransport<BoardModel>;

  private readonly listeners = new Set<(notification: ProjectionNotification) => void>();
  private readonly connections = new Set<(state: ProjectionConnectionState) => void>();
  private readonly accepted = new Map<string, BoardImportResult>();
  private subscription: { id: number; revision: number } | null = null;
  private nextSubscription = 1;
  private held: Promise<void> | null = null;
  private generation = 0;

  constructor(private readonly server: FakeBoardServer) {
    this.client = {
      addNotificationListener: (listener) => {
        this.listeners.add(listener);
        return () => { this.listeners.delete(listener); };
      },
      addConnectionStateListener: (listener) => {
        this.connections.add(listener);
        listener({ status: "connected" });
        return () => { this.connections.delete(listener); };
      },
      projectionSubscribe: async () => {
        if (this.refusesWatch) {
          throw new RefusedRequest("The host holds no such board.");
        }
        const subscription = { id: this.nextSubscription++, revision: 1 };
        this.subscription = subscription;
        if (!this.holdsBoard) {
          return { subscription_id: subscription.id, revision: subscription.revision, absent: true };
        }
        this.emit({
          kind: "snapshot",
          subscription_id: subscription.id,
          revision: subscription.revision,
          snapshot: { projection: "boards.authoringState", value: this.state(false) }
        });
        return { subscription_id: subscription.id, revision: subscription.revision };
      },
      projectionUnsubscribe: async () => {
        this.subscription = null;
        return { removed: true };
      },
      projectionResync: async (id) => ({ subscription_id: id, from_revision: 1, revision: 1 }),
      isRefusal: (error) => error instanceof RefusedRequest,
      projectionMutate: async (_mutation, params) => {
        this.imports.push(structuredClone(params));
        const answer = this.answers.shift();
        if (answer === "refuse") {
          throw new RefusedRequest("The host refuses the import.");
        }
        const result = this.accept(params);
        if (answer === "lose") {
          throw new LostRequest("The connection closed before the host answered.");
        }
        await this.held;
        return result;
      }
    };
  }

  /** Holds the answer of every import the host accepts until the returned function is called. */
  hold(): () => void {
    let release!: () => void;
    this.held = new Promise((resolve) => { release = resolve; });
    return () => {
      this.held = null;
      release();
    };
  }

  /** Sends the subscription the board's accepted state. */
  deliver(replacesHeld = false): void {
    this.patch({ kind: "replace", state: this.state(replacesHeld) });
  }

  /** Tells the subscription the store holds the board no longer. */
  remove(): void {
    this.patch({ kind: "remove" });
  }

  /** Changes the state of the session's connection. */
  connection(status: string): void {
    this.connections.forEach((listener) => listener({ status }));
  }

  private state(replacesHeld: boolean): AuthoringState {
    return {
      ...this.server.snapshot(),
      etag: `etag-${this.generation}`,
      peer_block: peerBlock(),
      replaces_held: replacesHeld
    };
  }

  /** The answer to an import, which the host takes once however often it is sent. */
  private accept(params: BoardImportParams): BoardImportResult {
    const taken = this.accepted.get(params.operation_id);
    if (taken !== undefined) {
      return { ...taken, duplicate: true };
    }
    const accepted = this.server.accept({
      baseFrontierBase64: params.base_frontier_base64,
      updateBase64: params.update_base64
    });
    this.generation += 1;
    const result: BoardImportResult = {
      board_id: params.board_id,
      operation_id: params.operation_id,
      duplicate: false,
      accepted_frontier_base64: accepted.state.accepted_frontier_base64,
      missing_update_base64: accepted.missingUpdateBase64,
      change: {
        store: "boards",
        entity: "Board",
        resource_id: params.board_id,
        incarnation: "first",
        generation: this.generation
      }
    };
    this.accepted.set(params.operation_id, result);
    return result;
  }

  private patch(value: AuthoringStatePatch): void {
    const subscription = this.subscription;
    if (subscription === null) {
      throw new Error("No subscription follows the board.");
    }
    const from = subscription.revision;
    subscription.revision += 1;
    this.emit({
      kind: "patch",
      subscription_id: subscription.id,
      from_revision: from,
      to_revision: subscription.revision,
      patch: { projection: "boards.authoringState", value }
    });
  }

  private emit(params: ProjectionTransportEvent<BoardModel>): void {
    this.listeners.forEach((listener) => listener({ method: PROJECTION_UPDATE_NOTIFICATION, params }));
  }
}
