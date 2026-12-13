/**
 * Copyright (c) 2026 Scott A Dixon
 *
 * A live document over a session: its session opens on the store's accepted
 * state, takes what other writers change, and sends what it holds unsent as
 * imports, through refusals, lost connections, removal and a replaced history.
 */
import assert from "node:assert/strict";
import test from "node:test";

import {
  AuthoringRuntime,
  openLiveDocument,
  type ChangeCursor,
  type LiveDocument
} from "@clerkenwell/client";

import { BOARD_COMPOSITION_PLANS, BoardHost, type BoardModel } from "./support/board-host.js";
import { FakeBoardServer, addTask, renameTask } from "./support/board-server.js";
import { ManualTimers } from "./support/manual-timers.js";
import { boardDocument, type BoardDocument } from "./support/plans.js";
import { BOARD_DRAFTS, type BoardTextFieldPath } from "./support/replicas.js";

type LiveBoard = LiveDocument<BoardDocument, BoardTextFieldPath>;

const tick = () => new Promise<void>((resolve) => setImmediate(resolve));

/** The session of `live` now. */
const sessionOf = (live: LiveBoard) => live.session;

/** The delay the tests' documents wait after an edit before they send it. */
const DELAY_MS = 500;

/** A board's store, a session that serves it, and a live document of it over that session. */
function setup(open: { refusesWatch?: boolean; holdsBoard?: boolean } = {}) {
  const server = new FakeBoardServer(boardDocument());
  const host = new BoardHost(server);
  host.refusesWatch = open.refusesWatch ?? false;
  host.holdsBoard = open.holdsBoard ?? true;
  const runtime = new AuthoringRuntime();
  const timers = new ManualTimers();
  const accepted: ChangeCursor[] = [];
  let changes = 0;
  let nextOperation = 1;
  const live: LiveBoard = openLiveDocument<BoardModel, BoardDocument, BoardTextFieldPath>({
    client: host.client,
    runtime,
    plans: BOARD_COMPOSITION_PLANS,
    replicas: BOARD_DRAFTS,
    params: { board_id: "board-1" },
    resourceKey: "board-1",
    operationId: () => `import-${nextOperation++}`,
    timers,
    delayMs: DELAY_MS,
    onChange: () => { changes += 1; },
    onAccepted: (change) => accepted.push(change)
  });
  /** The title of each of the server's tasks, by id. */
  const titles = () => new Map(
    server.board().columns.flatMap(({ tasks }) => tasks).map(({ id, title }) => [id, title])
  );
  /** Changes the draft of the document's session with `edit`. */
  const edit = (change: (board: BoardDocument) => BoardDocument): void => {
    const session = live.session;
    assert.ok(session !== undefined, "the document has a session");
    session.replaceDraft(change(session.currentDraft()));
  };
  /** Runs the one wait the document scheduled, which is the wait of `DELAY_MS`. */
  const wait = (): void => {
    assert.deepEqual(timers.pendingDelays().filter((delay) => delay === DELAY_MS), [DELAY_MS]);
    timers.runNext();
  };
  return { server, host, runtime, timers, live, accepted, titles, edit, wait, changed: () => changes };
}

test("a live document's session opens clean on the store's accepted state", async () => {
  const { server, live, changed } = setup();
  assert.equal(sessionOf(live), undefined);

  await live.opened;

  assert.deepEqual(live.session?.currentDraft(), server.board());
  assert.equal(live.session?.state().status, "clean");
  assert.equal(live.problem, undefined);
  assert.equal(changed(), 1);
});

test("an edit is sent after the delay as one import of the operations the replica made", async () => {
  const { server, host, live, accepted, titles, edit, wait } = setup();
  await live.opened;
  const opened = server.snapshot();

  edit((board) => renameTask(board, "task-1", "Book the venue"));
  edit((board) => addTask(board, "todo", "task-9"));
  await tick();
  assert.equal(host.imports.length, 0);
  wait();
  await tick();

  assert.equal(host.imports.length, 1);
  const [sent] = host.imports;
  assert.equal(sent?.base_frontier_base64, opened.accepted_frontier_base64);
  assert.ok((sent?.update_base64.length ?? 0) < opened.update_base64.length);
  assert.equal(sent?.board_id, "board-1");
  assert.equal(titles().get("task-1"), "Book the venue");
  assert.equal(titles().get("task-9"), "task-9");
  assert.equal(live.session?.state().status, "clean");
  assert.deepEqual(live.session?.currentDraft(), server.board());
  assert.deepEqual(accepted.map(({ generation }) => generation), [1]);
});

test("flush sends an edit without waiting for the delay", async () => {
  const { host, live, timers, titles, edit } = setup();
  await live.opened;

  edit((board) => renameTask(board, "task-1", "Sent at once"));
  const held = await live.flush();

  assert.equal(held, true);
  assert.equal(host.imports.length, 1);
  assert.equal(titles().get("task-1"), "Sent at once");
  assert.equal(live.session?.state().status, "clean");
  assert.deepEqual(timers.pendingDelays().filter((delay) => delay === DELAY_MS), []);
});

test("flush resolves with false when the store refuses what the document held", async () => {
  const { host, live, titles, edit } = setup();
  await live.opened;
  host.answers.push("refuse");

  edit((board) => renameTask(board, "task-1", "Refused"));
  const held = await live.flush();

  assert.equal(held, false);
  assert.notEqual(titles().get("task-1"), "Refused");
  assert.equal(await live.flush(), false);
});

test("flush resolves with false when the connection that carried the document's import is lost", async () => {
  const { host, live, edit } = setup();
  await live.opened;
  host.answers.push("lose");

  edit((board) => renameTask(board, "task-1", "Lost"));
  const held = await live.flush();

  assert.equal(held, false);
});

test("flush resolves with true when the document holds nothing unsent", async () => {
  const { host, live } = setup();
  await live.opened;

  assert.equal(await live.flush(), true);
  assert.equal(host.imports.length, 0);
});

test("an edit made while an import is on its way is sent after the import, and both are kept", async () => {
  const { server, host, live, titles, edit, wait } = setup();
  await live.opened;
  const release = host.hold();

  edit((board) => renameTask(board, "task-1", "First"));
  wait();
  await tick();
  edit((board) => renameTask(board, "task-2", "Second"));
  await tick();
  assert.equal(host.imports.length, 1);
  release();
  await tick();
  wait();
  await tick();

  assert.equal(host.imports.length, 2);
  assert.equal(titles().get("task-1"), "First");
  assert.equal(titles().get("task-2"), "Second");
  assert.equal(live.session?.state().status, "clean");
  assert.deepEqual(live.session?.currentDraft(), server.board());
});

test("another writer's change reaches the session, and an unsent edit is kept and sent", async () => {
  const { server, host, live, titles, edit, wait } = setup();
  await live.opened;

  edit((board) => renameTask(board, "task-1", "Mine"));
  server.editRemotely((board) => renameTask(board, "task-2", "Theirs"));
  host.deliver();
  const draft = live.session?.currentDraft();
  assert.ok(draft !== undefined);
  const drafted = new Map(draft.columns.flatMap(({ tasks }) => tasks).map(({ id, title }) => [id, title]));
  assert.equal(drafted.get("task-1"), "Mine");
  assert.equal(drafted.get("task-2"), "Theirs");
  wait();
  await tick();

  assert.equal(host.imports.length, 1);
  assert.equal(titles().get("task-1"), "Mine");
  assert.equal(titles().get("task-2"), "Theirs");
  assert.equal(live.session?.state().status, "clean");
});

test("the store's own delivery of an import arriving before its answer leaves the session clean", async () => {
  const { server, host, live, edit, wait } = setup();
  await live.opened;
  const release = host.hold();

  edit((board) => renameTask(board, "task-1", "Echoed"));
  wait();
  await tick();
  host.deliver();
  release();
  await tick();

  assert.equal(host.imports.length, 1);
  assert.equal(live.session?.state().status, "clean");
  assert.deepEqual(live.session?.currentDraft(), server.board());
});

test("a refused import is the document's problem, and its operations go again once the draft changes", async () => {
  const { host, live, timers, titles, edit, wait } = setup();
  await live.opened;
  host.answers.push("refuse");

  edit((board) => renameTask(board, "task-1", "Refused"));
  wait();
  await tick();
  assert.equal(host.imports.length, 1);
  assert.ok(live.problem instanceof Error);
  assert.equal(live.session?.state().status, "commitRejected");
  assert.deepEqual(timers.pendingDelays().filter((delay) => delay === DELAY_MS), []);

  edit((board) => renameTask(board, "task-2", "Changed since"));
  await tick();
  wait();
  await tick();

  assert.equal(host.imports.length, 2);
  assert.equal(titles().get("task-1"), "Refused");
  assert.equal(titles().get("task-2"), "Changed since");
  assert.equal(live.problem, undefined);
  assert.equal(live.session?.state().status, "clean");
});

test("an import lost with its connection goes again under its id when the connection returns", async () => {
  const { server, host, live, timers, titles, edit, wait } = setup();
  await live.opened;
  host.answers.push("lose");

  edit((board) => renameTask(board, "task-1", "Sent twice"));
  wait();
  await tick();
  assert.ok(live.problem instanceof Error);
  assert.deepEqual(timers.pendingDelays().filter((delay) => delay === DELAY_MS), []);
  host.connection("disconnected");
  host.connection("connected");
  await tick();
  wait();
  await tick();

  assert.deepEqual(host.imports.map(({ operation_id: id }) => id), ["import-1", "import-1"]);
  assert.equal(titles().get("task-1"), "Sent twice");
  assert.equal(live.problem, undefined);
  assert.equal(live.session?.state().status, "clean");
  assert.deepEqual(live.session?.currentDraft(), server.board());
});

test("a document the store removes has no session, and has one again when the store holds it again", async () => {
  const { server, host, runtime, live } = setup();
  await live.opened;

  host.remove();
  assert.equal(sessionOf(live), undefined);
  assert.equal(runtime.session(live.resource), undefined);

  const restored = renameTask(boardDocument(), "task-1", "Restored");
  server.reseed(restored);
  host.deliver(true);

  assert.deepEqual(live.session?.currentDraft(), server.board());
  assert.equal(live.session?.state().status, "clean");
});

/**
 * Reads the draft of the session `live` names each time `runtime` tells its
 * listeners of a change, as a view over the runtime does, and records what
 * each read threw.
 */
function readOnEachChange(runtime: AuthoringRuntime, live: LiveBoard): unknown[] {
  const thrown: unknown[] = [];
  runtime.subscribe(() => {
    try {
      live.session?.currentDraft();
    } catch (error) {
      thrown.push(error);
    }
  });
  return thrown;
}

// The session a live document names is never one the runtime has closed, so a
// listener of the runtime reads it whenever the runtime tells of a change. The
// listener reads the session's draft at each change the runtime tells of, while
// the store removes the document, then holds it again under a replaced history,
// and the document is closed. No read throws.
test("a listener of the runtime reads the document's session through a removal, a replaced history and a close", async () => {
  const { server, host, runtime, live } = setup();
  await live.opened;
  const thrown = readOnEachChange(runtime, live);

  host.remove();
  server.reseed(renameTask(boardDocument(), "task-1", "Held again"));
  host.deliver(true);
  server.reseed(renameTask(boardDocument(), "task-1", "Replaced"));
  host.deliver(true);
  await live.close();

  assert.deepEqual(thrown, []);
});

test("a document its store does not hold yet opens with no session, and has one once the store holds it", async () => {
  const { server, host, live } = setup({ holdsBoard: false });

  await live.opened;
  assert.equal(sessionOf(live), undefined);
  assert.equal(live.problem, undefined);

  host.deliver();

  assert.deepEqual(live.session?.currentDraft(), server.board());
  assert.equal(live.session?.state().status, "clean");
});

test("a store that replaces the history its client held gives the document a new session on the store's document", async () => {
  const { server, host, live } = setup();
  await live.opened;
  const first = live.session;

  server.reseed(renameTask(boardDocument(), "task-1", "Seeded again"));
  host.deliver(true);

  assert.notEqual(live.session, first);
  assert.deepEqual(live.session?.currentDraft(), server.board());
  assert.equal(live.session?.state().status, "clean");
});

test("closing a document sends what it holds unsent and releases its session", async () => {
  const { host, runtime, live, titles, edit } = setup();
  await live.opened;

  edit((board) => renameTask(board, "task-1", "Sent at the close"));
  await live.close();

  assert.equal(host.imports.length, 1);
  assert.equal(titles().get("task-1"), "Sent at the close");
  assert.equal(live.session, undefined);
  assert.equal(runtime.session(live.resource), undefined);
  assert.equal(runtime.authoringSession(live.resource), undefined);
});

test("a closed document whose import was refused leaves its session in the runtime with its draft", async () => {
  const { host, runtime, live, edit } = setup();
  await live.opened;
  host.answers.push("refuse");

  edit((board) => renameTask(board, "task-1", "Kept"));
  await live.close();

  const kept = runtime.session<BoardDocument>(live.resource);
  const titles = kept?.draft.columns.flatMap(({ tasks }) => tasks).map(({ title }) => title);
  assert.ok(titles?.includes("Kept"));
  assert.equal(runtime.authoringSession(live.resource), undefined);
});

test("a watch the store refuses fails the document's opening and is its problem", async () => {
  const { live } = setup({ refusesWatch: true });

  await assert.rejects(live.opened);

  assert.equal(live.session, undefined);
  assert.ok(live.problem instanceof Error);
});
