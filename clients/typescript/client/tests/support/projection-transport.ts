/** Copyright (c) 2026 Scott A Dixon */
import {
  PROJECTION_UPDATE_NOTIFICATION,
  type ProjectionConnectionState,
  type ProjectionName,
  type ProjectionNotification,
  type ProjectionParams,
  type ProjectionTransport,
  type ProjectionTransportEvent
} from "@clerkenwell/client";
import type { NoteSummary, TestProjectionModel as Model } from "./projections.js";

export class RefusedRequest extends Error {}

export function transportHarness() {
  const listeners = new Set<(notification: ProjectionNotification) => void>();
  const connections = new Set<(state: ProjectionConnectionState) => void>();
  const pending: Array<{
    params: ProjectionParams<Model, ProjectionName<Model>>;
    resolve: (value: { subscription_id: number; revision: number; up_to_date?: boolean }) => void;
    reject: (error: unknown) => void;
  }> = [];
  // What each subscribe said the client holds.
  const heldSent: unknown[] = [];
  const released: number[] = [];
  const resynced: number[] = [];
  let status = "connected";
  const client: ProjectionTransport<Model> = {
    addNotificationListener: (listener) => {
      listeners.add(listener);
      return () => { listeners.delete(listener); };
    },
    addConnectionStateListener: (listener) => {
      connections.add(listener);
      listener({ status });
      return () => { connections.delete(listener); };
    },
    projectionSubscribe: async (_projection, params, options) => {
      heldSent.push(options?.held);
      return new Promise((resolve, reject) => pending.push({ params, resolve, reject }));
    },
    projectionUnsubscribe: async (id) => { released.push(id); return { removed: true }; },
    projectionResync: async (id) => {
      resynced.push(id);
      return { subscription_id: id, from_revision: 1, revision: 2 };
    },
    isRefusal: (error) => error instanceof RefusedRequest
  };
  const emit = (params: ProjectionTransportEvent<Model>) => listeners.forEach((listener) =>
    listener({ method: PROJECTION_UPDATE_NOTIFICATION, params }));
  const snapshot = (id: number, revision: number, notes: NoteSummary[], held?: unknown) => emit({
    kind: "snapshot",
    subscription_id: id,
    revision,
    snapshot: { projection: "notes.list", value: { notes } },
    ...(held === undefined ? {} : { held })
  });
  const connection = (next: string) => {
    status = next;
    connections.forEach(listener => listener({ status }));
  };
  return { client, pending, heldSent, released, resynced, listeners, connections, emit, snapshot, connection };
}
