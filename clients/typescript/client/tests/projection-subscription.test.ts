/**
 * Copyright (c) 2026 Scott A Dixon
 *
 * Subscriptions over a transport: one-shot subscribe, and a watch that keeps a
 * materialised projection through reconnects, stale events and resync.
 */
import assert from "node:assert/strict";
import test from "node:test";

import { subscribeProjection, watchProjection } from "@clerkenwell/client";
import { TEST_COMPOSITION_PLANS, type TestProjectionModel as Model, type NoteSummary } from "./support/projections.js";
import { RefusedRequest, transportHarness } from "./support/projection-transport.js";
import { AuthoringResyncRequired } from "../src/authoring-state.js";
import { ManualTimers } from "./support/manual-timers.js";

const tick = () => new Promise<void>((resolve) => setImmediate(resolve));

const accepted = [{ note_id: "accepted", title: "Accepted" }];

test("a watch consumes an early snapshot and ignores stale, duplicate and foreign revisions", async () => {
  const h = transportHarness();
  const values: NoteSummary[][] = [];
  const errors: unknown[] = [];
  const ready = watchProjection({
    client: h.client,
    plans: TEST_COMPOSITION_PLANS,
    projection: "notes.list",
    params: {},
    onValue: (value) => values.push(value.notes),
    onError: (error) => errors.push(error)
  });
  await tick();
  h.snapshot(1, 2, accepted);
  h.pending[0]!.resolve({ subscription_id: 1, revision: 2 });
  const watch = await ready;
  h.snapshot(1, 1, [{ note_id: "stale", title: "Stale" }]);
  h.snapshot(1, 2, [{ note_id: "duplicate", title: "Duplicate" }]);
  h.snapshot(2, 3, [{ note_id: "foreign", title: "Another subscription" }]);

  assert.deepEqual(values, [accepted]);
  assert.deepEqual(errors, []);
  await watch.unsubscribe();
  assert.deepEqual(h.released, [1]);
  assert.equal(h.listeners.size + h.connections.size, 0);
});

test("a connection opening during subscribe creates only one subscription", async () => {
  const h = transportHarness();
  const subscribe = h.client.projectionSubscribe;
  h.client.projectionSubscribe = (...args) => {
    h.connection("connecting");
    h.connection("connected");
    return subscribe(...args);
  };
  const values: NoteSummary[][] = [];
  const ready = watchProjection({
    client: h.client,
    plans: TEST_COMPOSITION_PLANS,
    projection: "notes.list",
    params: {},
    onValue: (value) => values.push(value.notes),
    onError: (error) => assert.fail(String(error))
  });
  await tick();
  assert.equal(h.pending.length, 1);
  h.snapshot(1, 1, accepted);
  h.pending[0]!.resolve({ subscription_id: 1, revision: 1 });
  const watch = await ready;
  assert.deepEqual(values, [accepted]);
  await watch.unsubscribe();
});

test("a reconnect while subscribe is in flight keeps the new connection's subscription", async () => {
  const h = transportHarness();
  const values: NoteSummary[][] = [];
  const ready = watchProjection({
    client: h.client,
    plans: TEST_COMPOSITION_PLANS,
    projection: "notes.list",
    params: {},
    onValue: (value) => values.push(value.notes),
    onError: (error) => assert.fail(String(error))
  });
  await tick();
  h.connection("disconnected");
  h.connection("connected");
  await tick();
  assert.equal(h.pending.length, 2);
  h.pending[0]!.resolve({ subscription_id: 1, revision: 1 });
  await tick();
  h.snapshot(1, 1, accepted);
  h.pending[1]!.resolve({ subscription_id: 1, revision: 1 });
  const watch = await ready;
  assert.deepEqual(values, [accepted]);
  assert.deepEqual(h.released, []);
  await watch.unsubscribe();
});

test("a missing revision requests resync and keeps the last accepted value", async () => {
  const h = transportHarness();
  const values: NoteSummary[][] = [];
  const errors: unknown[] = [];
  const ready = watchProjection({
    client: h.client,
    plans: TEST_COMPOSITION_PLANS,
    projection: "notes.list",
    params: {},
    onValue: (value) => values.push(value.notes),
    onError: (error) => errors.push(error)
  });
  await tick();
  h.snapshot(1, 1, accepted);
  h.pending[0]!.resolve({ subscription_id: 1, revision: 1 });
  const watch = await ready;
  h.emit({
    kind: "patch",
    subscription_id: 1,
    from_revision: 2,
    to_revision: 3,
    patch: { projection: "notes.list", value: { kind: "remove", note_id: "accepted" } }
  });
  assert.deepEqual(values, [accepted]);
  assert.equal(errors.length, 1);
  assert.deepEqual(h.resynced, [1]);

  const recovered = [{ note_id: "recovered", title: "Recovered" }];
  h.snapshot(1, 4, recovered);
  assert.deepEqual(values, [accepted, recovered]);
  await watch.unsubscribe();
});

test("a watch folds patches through the projection's composition plan", async () => {
  const h = transportHarness();
  const values: NoteSummary[][] = [];
  const patches: unknown[] = [];
  const ready = watchProjection({
    client: h.client,
    plans: TEST_COMPOSITION_PLANS,
    projection: "notes.list",
    params: {},
    onValue: (value, patch) => { values.push(value.notes); patches.push(patch); },
    onError: (error) => assert.fail(String(error))
  });
  await tick();
  h.pending[0]!.resolve({ subscription_id: 1, revision: 1 });
  await tick();
  h.snapshot(1, 1, accepted);
  await ready;
  const added = { note_id: "added", title: "Added" };
  const upsert = { kind: "upsert", summary: added } as const;
  h.emit({
    kind: "patch",
    subscription_id: 1,
    from_revision: 1,
    to_revision: 2,
    patch: { projection: "notes.list", value: upsert }
  });

  assert.deepEqual(values, [accepted, [...accepted, added]]);
  assert.deepEqual(patches, [undefined, upsert]);
});

test("a reconnecting watch sends what it holds and keeps its value when the server has nothing newer", async () => {
  const h = transportHarness();
  const values: NoteSummary[][] = [];
  const ready = watchProjection({
    client: h.client,
    plans: TEST_COMPOSITION_PLANS,
    projection: "notes.list",
    params: {},
    onValue: (value) => values.push(value.notes),
    onError: (error) => assert.fail(String(error))
  });
  await tick();
  const held = { etag: "loro:1" };
  h.pending[0]!.resolve({ subscription_id: 1, revision: 1 });
  await tick();
  h.snapshot(1, 1, accepted, held);
  const watch = await ready;

  h.connection("disconnected");
  h.connection("connected");
  await tick();
  assert.deepEqual(h.heldSent, [undefined, held]);
  h.pending[1]!.resolve({ subscription_id: 5, revision: 9, up_to_date: true });
  await tick();
  assert.deepEqual(values, [accepted], "an up-to-date client is sent nothing and changes nothing");

  const added = { note_id: "added", title: "Added" };
  h.emit({
    kind: "patch",
    subscription_id: 5,
    from_revision: 9,
    to_revision: 10,
    patch: { projection: "notes.list", value: { kind: "upsert", summary: added } }
  });
  assert.deepEqual(values, [accepted, [...accepted, added]]);
  await watch.unsubscribe();
});

test("a watch of a document its store does not hold starts from no state and takes the document once stored", async () => {
  const h = transportHarness();
  const values: unknown[] = [];
  const ready = watchProjection({
    client: h.client,
    plans: TEST_COMPOSITION_PLANS,
    projection: "notes.authoringState",
    params: { note_id: "note-1" },
    onValue: (value) => values.push(value),
    onError: (error) => assert.fail(String(error))
  });
  await tick();
  h.pending[0]!.resolve({ subscription_id: 1, revision: 4, absent: true });
  const watch = await ready;
  assert.deepEqual(values, [null]);

  const stored = { update_base64: "stored" };
  h.emit({
    kind: "patch",
    subscription_id: 1,
    from_revision: 4,
    to_revision: 5,
    patch: { projection: "notes.authoringState", value: { kind: "replace", state: stored } }
  });

  assert.deepEqual(values, [null, stored]);
  await watch.unsubscribe();
});

test("a reconnecting watch whose document its store holds no longer is left holding no state", async () => {
  const h = transportHarness();
  const values: unknown[] = [];
  const ready = watchProjection({
    client: h.client,
    plans: TEST_COMPOSITION_PLANS,
    projection: "notes.authoringState",
    params: { note_id: "note-1" },
    onValue: (value) => values.push(value),
    onError: (error) => assert.fail(String(error))
  });
  await tick();
  const stored = { update_base64: "stored" };
  const held = { frontier: "first" };
  h.pending[0]!.resolve({ subscription_id: 1, revision: 1 });
  await tick();
  h.emit({
    kind: "snapshot",
    subscription_id: 1,
    revision: 1,
    snapshot: { projection: "notes.authoringState", value: stored },
    held
  });
  const watch = await ready;

  h.connection("disconnected");
  h.connection("connected");
  await tick();
  h.pending[1]!.resolve({ subscription_id: 2, revision: 7, absent: true });
  await tick();

  assert.deepEqual(h.heldSent, [undefined, held]);
  assert.deepEqual(values, [stored, null]);
  await watch.unsubscribe();
});

test("a one-shot subscription to a document its store does not hold resolves with no state", async () => {
  const h = transportHarness();
  const subscribing = subscribeProjection({
    client: h.client,
    projection: "notes.authoringState",
    params: { note_id: "note-1" }
  });
  await tick();
  h.pending[0]!.resolve({ subscription_id: 1, revision: 4, absent: true });

  const subscription = await subscribing;

  assert.equal(subscription.snapshot, null);
  await subscription.unsubscribe();
});

test("a watch whose last update named nothing it holds resubscribes holding nothing", async () => {
  const h = transportHarness();
  const ready = watchProjection({
    client: h.client,
    plans: TEST_COMPOSITION_PLANS,
    projection: "notes.list",
    params: {},
    onValue: () => undefined,
    onError: (error) => assert.fail(String(error))
  });
  await tick();
  h.pending[0]!.resolve({ subscription_id: 1, revision: 1 });
  await tick();
  h.snapshot(1, 1, accepted);
  const watch = await ready;

  h.connection("disconnected");
  h.connection("connected");
  await tick();
  assert.deepEqual(h.heldSent, [undefined, undefined]);
  await watch.unsubscribe();
});

test("a refused subscribe fails the watch; a lost one waits for the next connection", async () => {
  const refused = transportHarness();
  const refusedWatch = watchProjection({
    client: refused.client,
    plans: TEST_COMPOSITION_PLANS,
    projection: "notes.list",
    params: {},
    onValue: () => assert.fail("A refused subscription published a value."),
    onError: () => undefined
  });
  await tick();
  const refusal = new RefusedRequest("Unknown projection.");
  refused.pending[0]!.reject(refusal);
  await assert.rejects(refusedWatch, (error) => error === refusal);

  const lost = transportHarness();
  const values: NoteSummary[][] = [];
  const lostWatch = watchProjection({
    client: lost.client,
    plans: TEST_COMPOSITION_PLANS,
    projection: "notes.list",
    params: {},
    onValue: (value) => values.push(value.notes),
    onError: () => undefined
  });
  await tick();
  lost.pending[0]!.reject(new Error("The connection closed."));
  await tick();
  lost.connection("connected");
  await tick();
  assert.equal(lost.pending.length, 2);
  lost.pending[1]!.resolve({ subscription_id: 7, revision: 1 });
  await tick();
  lost.snapshot(7, 1, accepted);
  const watch = await lostWatch;
  assert.deepEqual(values, [accepted]);
  await watch.unsubscribe();
});

test("an aborted watch releases its subscription and rejects", async () => {
  const h = transportHarness();
  const controller = new AbortController();
  const ready = watchProjection({
    client: h.client,
    plans: TEST_COMPOSITION_PLANS,
    signal: controller.signal,
    projection: "notes.list",
    params: {},
    onValue: () => undefined,
    onError: () => undefined
  });
  await tick();
  h.pending[0]!.resolve({ subscription_id: 3, revision: 1 });
  await tick();
  controller.abort();

  await assert.rejects(ready, /cancelled/);
  assert.deepEqual(h.released, [3]);
  assert.equal(h.listeners.size + h.connections.size, 0);
});

test("a watch gives up on its first snapshot when the caller's deadline passes", async () => {
  const h = transportHarness();
  const timers = new ManualTimers();
  const deadline = 1_000;
  const ready = watchProjection({
    client: h.client,
    plans: TEST_COMPOSITION_PLANS,
    projection: "notes.list",
    params: {},
    initialSnapshotTimeoutMs: deadline,
    timers,
    onValue: () => assert.fail("A snapshot was not published."),
    onError: () => undefined
  });
  assert.deepEqual(timers.pendingDelays(), [deadline]);
  timers.runNext();
  await assert.rejects(ready, /Timed out waiting for projection snapshot/);
});

test("a one-shot subscription releases itself when its first snapshot never arrives", async () => {
  const h = transportHarness();
  const timers = new ManualTimers();
  const subscribed = subscribeProjection({
    client: h.client,
    projection: "notes.list",
    params: {},
    timers
  });
  await tick();
  h.pending[0]!.resolve({ subscription_id: 1, revision: 1 });
  await tick();
  timers.runNext();
  await assert.rejects(subscribed, /Timed out waiting for notes\.list projection snapshot/);
  assert.deepEqual(h.released, [1]);
  assert.deepEqual(timers.pendingDelays(), []);
});

test("a one-shot subscription resolves its first snapshot, reports patches, and releases on unsubscribe", async () => {
  const h = transportHarness();
  const patches: unknown[] = [];
  const snapshots: NoteSummary[][] = [];
  const subscribing = subscribeProjection<Model, "notes.list">({
    client: h.client,
    projection: "notes.list",
    params: {},
    onSnapshot: (value) => snapshots.push(value.notes),
    onPatch: (patch) => patches.push(patch)
  });
  await tick();
  h.snapshot(4, 0, accepted);
  h.pending[0]!.resolve({ subscription_id: 4, revision: 0 });
  const subscription = await subscribing;

  assert.equal(subscription.subscriptionId, 4);
  assert.deepEqual(subscription.snapshot.notes, accepted);
  assert.deepEqual(snapshots, [accepted]);

  const remove = { kind: "remove", note_id: "accepted" } as const;
  h.emit({
    kind: "patch",
    subscription_id: 4,
    from_revision: 0,
    to_revision: 1,
    patch: { projection: "notes.list", value: remove }
  });
  h.emit({
    kind: "patch",
    subscription_id: 5,
    from_revision: 0,
    to_revision: 1,
    patch: { projection: "notes.list", value: { kind: "reset", notes: [] } }
  });
  assert.deepEqual(patches, [remove]);

  await subscription.unsubscribe();
  assert.deepEqual(h.released, [4]);
  assert.equal(h.listeners.size, 0);
});

for (const arrival of ["before", "after"] as const) {
  test(`a one-shot subscription whose snapshot handler throws on a snapshot arriving ${arrival} the accept fails with that error`, async () => {
    const h = transportHarness();
    const failure = new Error("The handler refused the snapshot.");
    const subscribing = subscribeProjection<Model, "notes.list">({
      client: h.client,
      projection: "notes.list",
      params: {},
      onSnapshot: () => { throw failure; }
    });
    const failed = assert.rejects(subscribing, (error) => error === failure);
    await tick();
    if (arrival === "before") h.snapshot(6, 0, accepted);
    h.pending[0]!.resolve({ subscription_id: 6, revision: 0 });
    await tick();
    if (arrival === "after") h.snapshot(6, 0, accepted);

    await failed;
    assert.equal(h.listeners.size, 0);
    assert.deepEqual(h.released, [6]);
  });
}

test("a one-shot subscription that fails releases its listener", async () => {
  const h = transportHarness();
  const subscribing = subscribeProjection({
    client: h.client,
    projection: "notes.list",
    params: {}
  });
  await tick();
  const failure = new RefusedRequest("Refused.");
  h.pending[0]!.reject(failure);

  await assert.rejects(subscribing, (error) => error === failure);
  assert.equal(h.listeners.size, 0);
  assert.deepEqual(h.released, []);
});

test("a late subscribe refusal from an earlier connection cannot fail a recovered watch", async () => {
  const h = transportHarness();
  const errors: unknown[] = [];
  const ready = watchProjection({
    client: h.client,
    plans: TEST_COMPOSITION_PLANS,
    projection: "notes.list",
    params: {},
    onValue: () => undefined,
    onError: error => errors.push(error)
  });
  await tick();
  h.connection("disconnected");
  h.connection("connected");
  await tick();
  h.pending[1]!.resolve({ subscription_id: 3, revision: 1 });
  h.snapshot(3, 1, accepted);
  const watch = await ready;
  h.pending[0]!.reject(new RefusedRequest("Earlier connection"));
  await tick();
  assert.deepEqual(errors, []);
  await watch.unsubscribe();
});

test("a restored draft requests its older base once and receives the resynchronised value", async () => {
  const h = transportHarness();
  const requested: (string | undefined)[] = [];
  h.client.projectionResync = async (id, frontier) => {
    requested.push(frontier);
    return { subscription_id: id, from_revision: 1, revision: 2 };
  };
  let compatible = false;
  const ready = watchProjection({
    client: h.client, plans: TEST_COMPOSITION_PLANS, projection: "notes.list", params: {},
    onValue: () => {
      if (!compatible) throw new AuthoringResyncRequired("restored-base", "missing dependency");
    },
    onError: () => undefined
  });
  await tick();
  h.snapshot(1, 1, accepted);
  h.pending[0]!.resolve({ subscription_id: 1, revision: 1 });
  await tick();
  h.snapshot(1, 2, accepted);
  assert.deepEqual(requested, ["restored-base"]);
  compatible = true;
  h.snapshot(1, 3, accepted);
  await (await ready).unsubscribe();
});
