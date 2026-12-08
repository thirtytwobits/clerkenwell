/** Copyright (c) 2026 Scott A Dixon */
import assert from "node:assert/strict";
import { before, test, type TestContext } from "node:test";
import { parseHTML } from "linkedom";
import React, { act, StrictMode } from "react";
import { createRoot } from "react-dom/client";
import { renderToStaticMarkup } from "react-dom/server";

import type { ProjectionParams, ProjectionSnapshot, ProjectionTransport, Timers } from "@clerkenwell/client";
import { useWatchedProjection, type WatchedProjection } from "@clerkenwell/react";
import { ManualTimers } from "../../client/tests/support/manual-timers.js";
import { RefusedRequest, transportHarness } from "../../client/tests/support/projection-transport.js";
import { TEST_COMPOSITION_PLANS, type TestProjectionModel as Model } from "../../client/tests/support/projections.js";

type Params = ProjectionParams<Model, "notes.byId">;
type State = WatchedProjection<ProjectionSnapshot<Model, "notes.byId">>;
type Source = ReturnType<typeof transportHarness>;
type Timing = { timers?: Timers; initialSnapshotTimeoutMs?: number };

before(() => {
  const { window, document } = parseHTML("<html><body></body></html>");
  Object.assign(globalThis, { window, document, IS_REACT_ACT_ENVIRONMENT: true });
});

function Note({ client, params, record, ...timing }: Timing & {
  client: ProjectionTransport<Model> | null;
  params: Params | null;
  record(state: State): void;
}): React.ReactElement {
  const state = useWatchedProjection({ client, params, plans: TEST_COMPOSITION_PLANS, projection: "notes.byId", ...timing });
  record(state);
  return <p>{state.status === "ready" ? state.value.note?.title : state.status}</p>;
}

function mount(t: TestContext, source: Source, strict = false) {
  const container = document.createElement("div");
  const root = createRoot(container);
  const states: State[] = [];
  const unmount = () => act(() => root.unmount());
  t.after(unmount);
  return {
    container, states, unmount,
    async render(params: Params | null, client: ProjectionTransport<Model> | null = source.client, timing: Timing = {}) {
      const element = <Note client={client} params={params} record={state => states.push(state)} {...timing} />;
      await act(() => root.render(strict ? <StrictMode>{element}</StrictMode> : element));
    }
  };
}

function snapshot(source: Source, id: number, revision: number, title: string, held?: unknown) {
  source.emit({
    kind: "snapshot", subscription_id: id, revision, held,
    snapshot: { projection: "notes.byId", value: { note: { title, body: "" } } }
  });
}

test("changing the timeout cancels the old deadline and the supplied clock expires the new watch", async t => {
  const source = transportHarness();
  const view = mount(t, source);
  const timers = new ManualTimers();
  const render = (initialSnapshotTimeoutMs: number) =>
    view.render({ note_id: "a" }, source.client, { timers, initialSnapshotTimeoutMs });

  await render(80);
  await render(80);
  assert.equal(source.pending.length, 1);
  assert.deepEqual(timers.pendingDelays(), [80]);
  await render(0);
  assert.equal(source.pending.length, 2);
  assert.deepEqual(timers.pendingDelays(), [0]);
  assert.equal(view.container.textContent, "loading");
  await act(() => timers.runNext());
  const state = view.states.at(-1);
  assert.ok(state?.status === "error" && state.error instanceof Error);
  assert.match(state.error.message, /timed out/i);
  await act(() => source.pending[0]!.resolve({ subscription_id: 1, revision: 1 }));
  await act(() => source.pending[1]!.resolve({ subscription_id: 2, revision: 1 }));
  assert.deepEqual(source.released, [1, 2]);
});

test("switching clocks starts a fresh store and unmount cancels its pending deadline", async t => {
  const source = transportHarness();
  const view = mount(t, source);
  const before = new ManualTimers();
  const after = new ManualTimers();
  await view.render({ note_id: "a" }, source.client, { timers: before });
  assert.deepEqual(before.pendingDelays(), [30_000]);
  await act(() => {
    source.pending[0]!.resolve({ subscription_id: 1, revision: 1 });
    snapshot(source, 1, 1, "Previous");
  });
  assert.deepEqual(before.pendingDelays(), []);
  assert.equal(view.container.textContent, "Previous");

  const firstRender = view.states.length;
  await view.render({ note_id: "a" }, source.client, { timers: after });
  assert.deepEqual(view.states[firstRender], { status: "loading" });
  assert.deepEqual(source.released, [1]);
  assert.deepEqual(after.pendingDelays(), [30_000]);
  await view.unmount();
  assert.deepEqual(after.pendingDelays(), []);
});

test("switching parameters renders loading immediately and isolates the new subscription", async t => {
  const source = transportHarness();
  const view = mount(t, source);
  await view.render({ note_id: "a" });
  await act(() => {
    source.pending[0]!.resolve({ subscription_id: 10, revision: 1 });
    snapshot(source, 10, 1, "A");
  });
  assert.equal(view.container.textContent, "A");

  const firstRenderOfB = view.states.length;
  await view.render({ note_id: "b" });
  assert.deepEqual(view.states[firstRenderOfB], { status: "loading" });
  assert.deepEqual(source.released, [10]);
  assert.deepEqual(source.pending.map(request => request.params), [{ note_id: "a" }, { note_id: "b" }]);
  await act(() => {
    snapshot(source, 10, 2, "Late A");
    source.pending[1]!.resolve({ subscription_id: 20, revision: 1 });
  });
  assert.equal(view.container.textContent, "loading");
  await act(() => snapshot(source, 20, 1, "B"));
  assert.equal(view.container.textContent, "B");
});

test("unmount during the first subscribe removes listeners and releases a late acceptance once", async t => {
  const source = transportHarness();
  const view = mount(t, source);
  await view.render({ note_id: "a" });
  assert.equal(source.pending.length, 1);
  await view.unmount();
  assert.equal(source.listeners.size, 0);
  assert.equal(source.connections.size, 0);
  assert.deepEqual(source.released, []);
  const renders = view.states.length;
  await act(() => {
    source.pending[0]!.resolve({ subscription_id: 17, revision: 1 });
    snapshot(source, 17, 1, "After unmount");
  });
  assert.deepEqual(source.released, [17]);
  assert.equal(view.states.length, renders);
});

test("equivalent JSON objects share a watch, while array order changes the request", async t => {
  const source = transportHarness();
  const view = mount(t, source);
  const first = { note_id: "a", filter: { tags: ["b", "a"], owner: "writer" } };
  const reordered = { filter: { owner: "writer", tags: ["b", "a"] }, note_id: "a" };
  await view.render(first);
  await view.render(reordered);
  assert.equal(source.pending.length, 1);
  const changed = { ...reordered, filter: { ...reordered.filter, tags: ["a", "b"] } };
  await view.render(changed);
  assert.deepEqual(source.pending.map(request => request.params), [first, changed]);
  await act(() => source.pending[0]!.resolve({ subscription_id: 11, revision: 1 }));
  assert.deepEqual(source.released, [11]);
});

test("an initial subscribe refusal preserves the original error", async t => {
  const source = transportHarness();
  const view = mount(t, source);
  await view.render({ note_id: "a" });
  const refusal = new RefusedRequest("Access refused");
  await act(() => source.pending[0]!.reject(refusal));
  const state = view.states.at(-1);
  assert.ok(state?.status === "error");
  assert.equal(state.error, refusal);
  assert.equal("value" in state, false);
});

function failedPatch(source: Source, id: number, from: number) {
  source.emit({
    kind: "patch", subscription_id: id, from_revision: from, to_revision: from + 1,
    patch: { projection: "notes.byId", value: { kind: "remove", note_id: "a" } }
  });
}

test("a failed patch reports an error with the last value and the resynchronised snapshot restores ready", async t => {
  const source = transportHarness();
  const view = mount(t, source);
  await view.render({ note_id: "a" });
  await act(() => {
    source.pending[0]!.resolve({ subscription_id: 3, revision: 1 });
    snapshot(source, 3, 1, "Original");
  });
  assert.equal(view.container.textContent, "Original");
  const original = view.states.at(-1);
  assert.ok(original?.status === "ready");
  await act(() => failedPatch(source, 3, 2));
  assert.equal(view.container.textContent, "error");
  const failed = view.states.at(-1);
  assert.ok(failed?.status === "error");
  assert.equal(failed.value, original.value);
  assert.deepEqual(source.resynced, [3]);
  await act(() => snapshot(source, 3, 4, "Recovered"));
  assert.equal(view.container.textContent, "Recovered");
});

test("each later failure keeps the delivered value, and a fresh watch starts without it", async t => {
  const source = transportHarness();
  const view = mount(t, source);
  await view.render({ note_id: "a" });
  await act(() => {
    source.pending[0]!.resolve({ subscription_id: 4, revision: 1 });
    snapshot(source, 4, 1, "Kept");
  });
  const kept = view.states.at(-1);
  assert.ok(kept?.status === "ready");
  await act(() => failedPatch(source, 4, 2));
  const first = view.states.at(-1);
  await act(() => failedPatch(source, 4, 3));
  const second = view.states.at(-1);
  assert.ok(first?.status === "error" && second?.status === "error");
  assert.notEqual(first.error, second.error);
  assert.equal(second.value, kept.value);

  const fresh = view.states.length;
  await view.render({ note_id: "b" });
  assert.deepEqual(view.states[fresh], { status: "loading" });
  await act(() => source.pending[1]!.reject(new RefusedRequest("Refused")));
  const refused = view.states.at(-1);
  assert.ok(refused?.status === "error");
  assert.equal("value" in refused, false);
});

test("disabled inputs and server rendering share loading and start no watch", async t => {
  const source = transportHarness();
  const states: State[] = [];
  assert.equal(renderToStaticMarkup(<Note client={source.client} params={{ note_id: "a" }}
    record={state => states.push(state)} />), "<p>loading</p>");
  const view = mount(t, source);
  await view.render(null);
  await view.render({ note_id: "a" }, null);
  assert.ok(view.states.every(state => state === states[0]));
  assert.equal(source.pending.length, 0);
  assert.equal(source.listeners.size + source.connections.size, 0);
});

test("Strict Mode effect replay leaves one active watch, released once on unmount", async t => {
  const source = transportHarness();
  const view = mount(t, source, true);
  await view.render({ note_id: "a" });
  assert.equal(source.pending.length, 1);
  assert.equal(source.listeners.size, 1);
  assert.equal(source.connections.size, 1);
  await act(() => {
    source.pending[0]!.resolve({ subscription_id: 7, revision: 1 });
    snapshot(source, 7, 1, "Active");
  });
  assert.equal(view.container.textContent, "Active");
  await view.unmount();
  assert.deepEqual(source.released, [7]);
  assert.equal(source.listeners.size + source.connections.size, 0);
});

test("reconnect preserves the ready value until the replacement subscription delivers", async t => {
  const source = transportHarness();
  const view = mount(t, source);
  await view.render({ note_id: "a" });
  await act(() => {
    source.pending[0]!.resolve({ subscription_id: 1, revision: 1 });
    snapshot(source, 1, 1, "Before reconnect");
  });
  await act(() => source.connection("disconnected"));
  assert.equal(view.container.textContent, "Before reconnect");
  await act(() => source.connection("connected"));
  assert.equal(view.container.textContent, "Before reconnect");
  await act(() => {
    source.pending[1]!.resolve({ subscription_id: 2, revision: 1 });
    snapshot(source, 2, 1, "After reconnect");
  });
  assert.equal(view.container.textContent, "After reconnect");
});

test("a late refusal from the previous client cannot replace the new client's value", async t => {
  const old = transportHarness();
  const current = transportHarness();
  const view = mount(t, old);
  await view.render({ note_id: "a" });
  await view.render({ note_id: "a" }, current.client);
  await act(() => {
    current.pending[0]!.resolve({ subscription_id: 1, revision: 1 });
    snapshot(current, 1, 1, "Current");
  });
  await act(() => old.pending[0]!.reject(new RefusedRequest("Previous client")));
  assert.equal(view.container.textContent, "Current");
  await view.render(null);
  assert.deepEqual(current.released, [1]);
  assert.equal(view.container.textContent, "loading");
});

test("an up-to-date resume restores ready after a failed reconnect without another update", async t => {
  const source = transportHarness();
  const view = mount(t, source);
  const held = { etag: "accepted" };
  await view.render({ note_id: "a" });
  await act(() => {
    source.pending[0]!.resolve({ subscription_id: 1, revision: 1 });
    snapshot(source, 1, 1, "Saved note", held);
  });
  const saved = view.states.at(-1);
  assert.ok(saved?.status === "ready");

  await act(() => {
    source.connection("disconnected");
    source.connection("connected");
  });
  const error = new Error("Connection lost during subscribe");
  await act(() => source.pending[1]!.reject(error));
  assert.deepEqual(view.states.at(-1), { status: "error", error, value: saved.value });

  await act(() => {
    source.connection("disconnected");
    source.connection("connected");
  });
  assert.deepEqual(source.heldSent, [undefined, held, held]);
  await act(() => source.pending[2]!.resolve({ subscription_id: 3, revision: 7, up_to_date: true }));
  const resumed = view.states.at(-1);
  assert.ok(resumed?.status === "ready");
  assert.equal(resumed.value, saved.value);
  assert.equal(view.container.textContent, "Saved note");
});
