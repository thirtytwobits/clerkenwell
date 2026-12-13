/**
 * Copyright (c) 2026 Scott A Dixon
 *
 * The projection protocol over a JSON-RPC socket.
 */
import assert from "node:assert/strict";
import test from "node:test";

import { ProjectionClient, RpcError, watchProjection, type DocumentChange } from "@clerkenwell/client";

import { fakeSocket, settle } from "./support/fake-socket.js";
import { TEST_COMPOSITION_PLANS, type TestProjectionModel } from "./support/projections.js";

function projectionClient() {
  const harness = fakeSocket();
  return { ...harness, client: new ProjectionClient<TestProjectionModel>(harness.socket) };
}

test("a subscription names its projection, its params and what the client holds", async () => {
  const { client, latest } = projectionClient();
  const held = { frontier_base64: "AAE=", etag: "loro:4" };

  const subscribed = client.projectionSubscribe("notes.byId", { note_id: "n1" }, { held });
  latest().accept();
  await settle();
  latest().answer(0, { subscription_id: 7, revision: 5, up_to_date: true });

  assert.deepEqual(await subscribed, { subscription_id: 7, revision: 5, up_to_date: true });
  assert.deepEqual(latest().request(0), {
    jsonrpc: "2.0",
    id: latest().request(0).id,
    method: "projection.subscribe",
    params: { projection: "notes.byId", params: { note_id: "n1" }, held }
  });
});

test("a mutation resolves with the result it produced", async () => {
  const { client, latest } = projectionClient();
  const renamed = { note_id: "n1", title: "Errands" };

  const mutated = client.projectionMutate("note.rename", renamed, { operationId: "rename-1" });
  latest().accept();
  await settle();
  latest().answer(0, { operation_id: "rename-1", revision: 2, result: { mutation: "note.rename", value: renamed } });

  assert.deepEqual(await mutated, renamed);
  assert.deepEqual(latest().request(0).params, { mutation: "note.rename", params: renamed, operation_id: "rename-1" });
});

test("a mutation answered with another mutation's result is rejected", async () => {
  const { client, latest } = projectionClient();

  const mutated = client.projectionMutate("note.rename", { note_id: "n1", title: "Errands" });
  latest().accept();
  await settle();
  latest().answer(0, { revision: 2, result: { mutation: "note.delete", value: {} } });

  await assert.rejects(mutated, /note\.rename/);
});

test("a command resolves with the result it produced", async () => {
  const { client, latest } = projectionClient();
  const params = { board_id: "b1" };
  const archived = { archived: 3 };

  const ran = client.projectionCommand("board.archiveDone", params, { operationId: "archive-1" });
  latest().accept();
  await settle();
  latest().answer(0, { operation_id: "archive-1", revision: 4, result: { command: "board.archiveDone", value: archived } });

  assert.deepEqual(await ran, archived);
  assert.deepEqual(latest().request(0), {
    jsonrpc: "2.0",
    id: latest().request(0).id,
    method: "projection.command",
    params: { command: "board.archiveDone", params, operation_id: "archive-1" }
  });
});

test("a command sends an operation id only when given one", async () => {
  const { client, latest } = projectionClient();
  const params = { board_id: "b1" };

  const ran = client.projectionCommand("board.archiveDone", params);
  latest().accept();
  await settle();
  latest().answer(0, { revision: 4, result: { command: "board.archiveDone", value: { archived: 0 } } });

  await ran;
  assert.deepEqual(latest().request(0).params, { command: "board.archiveDone", params });
});

test("a command answered with another command's result is rejected", async () => {
  const { client, latest } = projectionClient();

  const ran = client.projectionCommand("board.archiveDone", { board_id: "b1" });
  latest().accept();
  await settle();
  latest().answer(0, { revision: 4, result: { command: "board.preview", value: {} } });

  await assert.rejects(ran, /board\.archiveDone/);
});

test("a refusal is told apart from a request lost with its connection", async () => {
  const { client, latest } = projectionClient();

  const refused = client.projectionResync(3);
  const lost = client.projectionUnsubscribe(3);
  latest().accept();
  await settle();
  latest().refuseRequest(0, { code: -32004, message: "No subscription." });
  latest().drop();

  const refusal = await refused.catch((error: unknown) => error);
  const loss = await lost.catch((error: unknown) => error);
  assert.ok(refusal instanceof RpcError);
  assert.equal(client.isRefusal(refusal), true);
  assert.equal(client.isRefusal(loss), false);
  await client.socket.disconnect();
});

test("a watch keeps a projection current through its snapshot and patches", async () => {
  const { client, latest } = projectionClient();
  const values: unknown[] = [];
  const connected = client.socket.connect();
  latest().accept();
  await connected;

  const watching = watchProjection<TestProjectionModel, "notes.byId">({
    client,
    plans: TEST_COMPOSITION_PLANS,
    projection: "notes.byId",
    params: { note_id: "n1" },
    onValue: (value) => values.push(value),
    onError: (error) => assert.fail(String(error))
  });
  await settle();
  latest().answer(0, { subscription_id: 1, revision: 1 });
  const note = { title: "Shopping", body: "Bread." };
  latest().push({
    jsonrpc: "2.0",
    method: "projection.update",
    params: { kind: "snapshot", subscription_id: 1, revision: 1, snapshot: { projection: "notes.byId", value: { note_id: "n1", note } } }
  });
  const watch = await watching;
  latest().push({
    jsonrpc: "2.0",
    method: "projection.update",
    params: {
      kind: "patch", subscription_id: 1, from_revision: 1, to_revision: 2,
      patch: { projection: "notes.byId", value: { kind: "update", changes: { title: "Errands" } } }
    }
  });
  await settle();

  assert.equal(values.length, 2);
  assert.deepEqual(values.at(-1), { note_id: "n1", note: { ...note, title: "Errands" } });
  const unsubscribed = watch.unsubscribe();
  await settle();
  latest().answer(1, { removed: true });
  await unsubscribed;
  await client.socket.disconnect();
});

test("a document watch resumes from the supplied incarnation and generation", async () => {
  const { client, latest } = projectionClient();
  const after = { store: "notes", entity: "Note", resource_id: "n1", incarnation: "first", generation: 7 };
  const request = { entity: "Note", id: "n1", after };
  const watching = client.documentWatch(request);
  latest().accept();
  await settle();
  assert.equal(latest().request(0).method, "document.watch");
  assert.deepEqual(latest().request(0).params, request);
  latest().answer(0, { subscription_id: 3, cursor: after });
  assert.deepEqual(await watching, { subscription_id: 3, cursor: after });
});

// The request carries the changes, the operation id and the intent as given,
// and the call resolves with what the session reports became of each change.
test("a reversal names its changes and resolves with what became of each", async () => {
  const { client, latest } = projectionClient();
  const made = { store: "notes", entity: "Note", resource_id: "n1", incarnation: "first", generation: 7 };
  const moved = { store: "boards", entity: "Board", resource_id: "b1", incarnation: "first", generation: 3 };
  const request = {
    changes: [{ change: made }, { change: moved, store: { workspace: "w1" } }],
    operation_id: "undo-1",
    intent: "Undo"
  };
  const reversals = {
    reversals: [
      { outcome: "reversed", change: made, by: { ...made, generation: 9 } },
      { outcome: "refused", change: moved, code: "conflict", message: "The board changed." }
    ]
  };

  const reverting = client.documentRevert(request);
  latest().accept();
  await settle();
  assert.equal(latest().request(0).method, "document.revert");
  assert.deepEqual(latest().request(0).params, request);
  latest().answer(0, reversals);

  assert.deepEqual(await reverting, reversals);
});

// A creation sends `document.create` with the request as its parameters, and
// resolves with the change the server answers with.
test("a creation names its document and resolves with the change it journalled", async () => {
  const { client, latest } = projectionClient();
  const request = {
    entity: "Note",
    id: "n1",
    operation_id: "make-1",
    document: { note_id: "n1", body: "Made." },
    intent: "Start"
  };
  const changed = {
    change: { store: "notes", entity: "Note", resource_id: "n1", incarnation: "first", generation: 1 },
    duplicate: false
  };

  const creating = client.documentCreate(request);
  latest().accept();
  await settle();
  assert.equal(latest().request(0).method, "document.create");
  assert.deepEqual(latest().request(0).params, request);
  latest().answer(0, changed);

  assert.deepEqual(await creating, changed);
});

// A deletion sends `document.delete` with the request as its parameters, and
// resolves with the change the server answers with.
test("a deletion names its document and resolves with the change it journalled", async () => {
  const { client, latest } = projectionClient();
  const request = { entity: "Board", id: "b1", store: { workspace: "w1" }, operation_id: "remove-1" };
  const changed = {
    change: { store: "boards", entity: "Board", resource_id: "b1", incarnation: "first", generation: 4 },
    duplicate: true
  };

  const deleting = client.documentDelete(request);
  latest().accept();
  await settle();
  assert.equal(latest().request(0).method, "document.delete");
  assert.deepEqual(latest().request(0).params, request);
  latest().answer(0, changed);

  assert.deepEqual(await deleting, changed);
});

test("a document watch delivers the proposer and accepting principal", async () => {
  const { client, latest } = projectionClient();
  const connected = client.socket.connect();
  latest().accept();
  await connected;
  const event: DocumentChange = {
    specversion: "1.0", id: "event", source: "notes", type: "clerkenwell.document.committed",
    subject: "Note/n1", time: "2026-11-30T00:00:00Z", datacontenttype: "application/json",
    generation: 2, actorid: "editor", actorkind: "agent", proposalstate: "accepted",
    data: {
      entity: "Note", resource_id: "n1", incarnation: "incarnation", sequence: 2, diff: [],
      operation_id: "suggestion", etag_before: null, etag_after: null,
      frontier_before: null, frontier_after: null, accepted_by: { id: "reviewer", kind: "human" }
    }
  };
  const received: unknown[] = [];
  const remove = client.addDocumentWatchListener((update) => {
    if (update.kind === "record") received.push([update.event.actorid, update.event.data.accepted_by]);
  });
  latest().push({ jsonrpc: "2.0", method: "document.change", params: { kind: "record", subscription_id: 1, event } });
  await settle();
  assert.deepEqual(received, [["editor", { id: "reviewer", kind: "human" }]]);
  remove();
  await client.socket.disconnect();
});
