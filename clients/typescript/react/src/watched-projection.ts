/** Copyright (c) 2026 Scott A Dixon */
import {
  watchProjection,
  type ProjectionCompositionPlans,
  type ProjectionModel,
  type ProjectionName,
  type ProjectionParams,
  type ProjectionSnapshot,
  type ProjectionTransport,
  type Timers
} from "@clerkenwell/client";
import { useEffect, useMemo } from "react";

import { useProjectionSnapshot } from "./hooks.js";
import { ProjectionExternalStore } from "./store.js";

/**
 * The materialised value or failure of a watch. A failure keeps the last value the watch
 * delivered, if it delivered one. A disabled watch is loading.
 */
export type WatchedProjection<T> =
  | { readonly status: "loading" }
  | { readonly status: "ready"; readonly value: T }
  | { readonly status: "error"; readonly error: unknown; readonly value?: T };

const loading = Object.freeze({ status: "loading" } as const);
const idle = new ProjectionExternalStore(loading);

/** Sort the members of the JSON value the server would receive, preserving array order. */
function paramsKey(params: unknown): string {
  const wire = JSON.stringify(params);
  if (wire === undefined) throw new TypeError("Projection parameters must have a JSON representation.");
  return JSON.stringify(JSON.parse(wire, (_key, value: unknown) => {
    if (value === null || typeof value !== "object" || Array.isArray(value)) return value;
    const record = value as Record<string, unknown>;
    return Object.fromEntries(Object.keys(record).sort().map(key => [key, record[key]]));
  }));
}

/**
 * Watches a projection while mounted. A null client or null params disables the watch.
 * Changing the timer provider or first-snapshot timeout starts a fresh watch.
 */
export function useWatchedProjection<M extends ProjectionModel, P extends ProjectionName<M>>({
  client, plans, projection, params, timers, initialSnapshotTimeoutMs
}: {
  readonly client: ProjectionTransport<M> | null;
  readonly plans: ProjectionCompositionPlans<ProjectionName<M>>;
  readonly projection: P;
  readonly params: ProjectionParams<M, P> | null;
  readonly timers?: Timers;
  readonly initialSnapshotTimeoutMs?: number;
}): WatchedProjection<ProjectionSnapshot<M, P>> {
  type State = WatchedProjection<ProjectionSnapshot<M, P>>;
  const key = client === null || params === null ? null : paramsKey(params);
  const watch = useMemo(() => {
    if (client === null || key === null) return null;
    return {
      client, plans, projection, timers, initialSnapshotTimeoutMs,
      params: JSON.parse(key) as ProjectionParams<M, P>,
      store: new ProjectionExternalStore<State>(loading)
    };
  }, [client, plans, projection, key, timers, initialSnapshotTimeoutMs]);

  useEffect(() => {
    if (watch === null) return;
    const controller = new AbortController();
    const { signal } = controller;
    const onError = (error: unknown) => {
      if (signal.aborted) return;
      const previous = watch.store.getSnapshot();
      if (previous.status === "error" && Object.is(previous.error, error)) return;
      watch.store.setSnapshot(previous.status === "loading" || !("value" in previous)
        ? { status: "error", error }
        : { status: "error", error, value: previous.value });
    };
    void watchProjection<M, P>({
      client: watch.client,
      plans: watch.plans,
      projection: watch.projection,
      params: watch.params,
      timers: watch.timers,
      initialSnapshotTimeoutMs: watch.initialSnapshotTimeoutMs,
      signal,
      onValue(value) {
        if (!signal.aborted) watch.store.setSnapshot({ status: "ready", value });
      },
      onError
    }).catch(onError);
    return () => controller.abort();
  }, [watch]);

  return useProjectionSnapshot<State>(watch?.store ?? idle);
}
