/**
 * Copyright (c) 2026 Scott A Dixon
 *
 * The autosync hook syncs a dirty draft once its delay has passed on the timers it is given.
 */
import assert from "node:assert/strict";
import { before, test, type TestContext } from "node:test";
import { parseHTML } from "linkedom";
import React, { act } from "react";
import { createRoot } from "react-dom/client";

import { useCollaborativeAutosync } from "@clerkenwell/react";
import { ManualTimers } from "../../client/tests/support/manual-timers.js";

type Draft = { body: string };

before(() => {
  const { window, document } = parseHTML("<html><body></body></html>");
  Object.assign(globalThis, { window, document, IS_REACT_ACT_ENVIRONMENT: true });
});

const draftKey = (draft: Draft): string => draft.body;

function Editor({ delayMs, draft, isDirty, synced, timers }: {
  delayMs: number;
  draft: Draft;
  isDirty: boolean;
  synced: Draft[];
  timers: ManualTimers;
}): null {
  const syncDraft = React.useCallback((syncing: Draft) => { synced.push(syncing); }, [synced]);
  useCollaborativeAutosync({ delayMs, draft, draftKey, isDirty, isSyncing: false, syncDraft, timers });
  return null;
}

function mount(t: TestContext, timers: ManualTimers, delayMs: number) {
  const root = createRoot(document.createElement("div"));
  const synced: Draft[] = [];
  t.after(() => act(() => root.unmount()));
  return {
    synced,
    render: (body: string, isDirty = true) => act(() => root.render(
      <Editor delayMs={delayMs} draft={{ body }} isDirty={isDirty} synced={synced} timers={timers} />
    ))
  };
}

test("a dirty draft syncs once its delay has passed on the supplied timers", async t => {
  const timers = new ManualTimers();
  const view = mount(t, timers, 40);

  await view.render("first");
  assert.deepEqual(timers.pendingDelays(), [40]);
  assert.deepEqual(view.synced, []);

  await act(() => timers.runNext());
  assert.deepEqual(view.synced, [{ body: "first" }]);
  assert.deepEqual(timers.pendingDelays(), []);
});

test("an edit before the delay has passed replaces the scheduled sync", async t => {
  const timers = new ManualTimers();
  const view = mount(t, timers, 40);

  await view.render("first");
  await view.render("second");
  assert.deepEqual(timers.pendingDelays(), [40]);

  await act(() => timers.runNext());
  assert.deepEqual(view.synced, [{ body: "second" }]);
});

test("a draft that is no longer dirty cancels its scheduled sync", async t => {
  const timers = new ManualTimers();
  const view = mount(t, timers, 40);

  await view.render("first");
  await view.render("first", false);
  assert.deepEqual(timers.pendingDelays(), []);
  assert.deepEqual(view.synced, []);
});
