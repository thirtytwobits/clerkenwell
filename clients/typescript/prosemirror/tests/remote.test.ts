/**
 * Copyright (c) 2026 Scott A Dixon
 *
 * Another writer's changes appear in the editor, leave the selection on the
 * text it was on, and wait while the editor composes text.
 */
import assert from "node:assert/strict";
import test from "node:test";

import type { TextBinding } from "@clerkenwell/client";

import { ManualTimers } from "../../client/tests/support/manual-timers.js";
import { insert } from "../../client/tests/support/text.js";
import { docOf, editorOf, fieldNode, writers } from "./support/editor.js";

/**
 * An editor of one note's body, and another writer's binding of the same
 * body. The editor waits by `timers`, which the test advances.
 */
function sharedBody(text: string) {
  const all = writers(text);
  const field = all.local.bindText("body");
  const theirs = all.remote.bindText("body");
  const timers = new ManualTimers();
  const editor = editorOf(docOf(fieldNode("body", "")), { body: field }, timers);
  /** The editor's replica takes what the other writer has written. */
  const arrive = (): void => {
    all.local.importUpdateBase64(all.remote.exportUpdateBase64());
  };
  const agree = (expected: string): void => {
    assert.equal(editor.shown("body"), expected);
    assert.equal(field.read(), expected);
  };
  return { ...all, field, theirs, timers, editor, arrive, agree };
}

function remove(binding: TextBinding, from: number, to: number): void {
  binding.edit({
    baseRevision: binding.revision,
    changes: [{ from, to, insert: "" }],
    selectionBefore: { anchor: from, head: from },
    selectionAfter: { anchor: from, head: from },
    group: "remove"
  });
}

test("another writer's text appears in the editor and the caret stays in its word", () => {
  const { editor, theirs, arrive, agree } = sharedBody("Hello world");
  editor.select("body", 8);

  insert(theirs, 0, "Dear all. ");
  arrive();

  agree("Dear all. Hello world");
  assert.deepEqual(editor.selection("body"), { anchor: 18, head: 18 });
});

// Text that arrives at the caret goes after the caret, so what the person
// types next stays joined to what they typed before.
test("text another writer puts at the caret follows the caret", () => {
  const { editor, theirs, arrive, agree } = sharedBody("Hello world");
  editor.select("body", 5);

  insert(theirs, 5, " there");
  arrive();

  agree("Hello there world");
  assert.deepEqual(editor.selection("body"), { anchor: 5, head: 5 });
});

// "world" is selected, from its end back to its start. Text arrives at each
// end of the selection and before it. The selection must cover "world" alone,
// in the same direction.
test("text another writer puts at the ends of a selection stays outside the selection", () => {
  const { editor, theirs, arrive, agree } = sharedBody("Hello world");
  editor.select("body", 11, 6);

  insert(theirs, 11, "!");
  insert(theirs, 6, "big ");
  insert(theirs, 0, "> ");
  arrive();

  agree("> Hello big world!");
  assert.deepEqual(editor.selection("body"), { anchor: 17, head: 12 });
});

test("a line break another writer adds splits a paragraph, and one they remove joins two", () => {
  const { editor, theirs, arrive, agree } = sharedBody("One two three");
  editor.select("body", 10);

  insert(theirs, 3, "\n");
  insert(theirs, 8, "\nfour\n");
  arrive();
  agree("One\n two\nfour\n three");
  assert.deepEqual(editor.selection("body"), { anchor: 17, head: 17 });

  remove(theirs, 3, 4);
  arrive();
  agree("One two\nfour\n three");

  // From inside the first paragraph to inside the last, across the second.
  remove(theirs, 5, 15);
  arrive();
  agree("One three");
  assert.deepEqual(editor.selection("body"), { anchor: 6, head: 6 });
});

test("writers who edit one paragraph at once both keep their words", () => {
  const all = sharedBody("Hello world");
  all.editor.select("body", 0);
  all.editor.type("Oh. ");
  insert(all.theirs, 11, " again");

  all.remote.importUpdateBase64(all.local.exportUpdateBase64());
  all.arrive();

  all.agree("Oh. Hello world again");
  assert.equal(all.theirs.read(), "Oh. Hello world again");
});

// The same binding serves another view of the replica. What that view writes
// is no edit of the editor's, and the editor must show it.
test("an edit another view makes through the field's binding appears in the editor", () => {
  const { editor, field, agree } = sharedBody("Hello world");

  insert(field, 5, ",");

  agree("Hello, world");
  editor.select("body", 12);
  editor.type("!");
  agree("Hello, world!");
});

// The view reads composed text from the DOM after the event that ends the
// composition, so the plugin lets imports in on a timer that follows the
// event. The test runs the timer by hand.
test("an import that arrives during a composition waits until the composition ends", () => {
  const { editor, theirs, timers, arrive, agree } = sharedBody("Hello world");
  editor.select("body", 11);

  editor.composing = true;
  editor.event("compositionstart");
  editor.type("に");
  insert(theirs, 0, "Dear all. ");
  arrive();
  agree("Hello worldに");
  editor.type("ほ");
  agree("Hello worldにほ");

  editor.composing = false;
  editor.event("compositionend");
  agree("Hello worldにほ");
  timers.runNext();

  agree("Dear all. Hello worldにほ");
  assert.deepEqual(editor.selection("body"), { anchor: 23, head: 23 });
});

// Some input methods end one composition and start the next in one go. The
// imports stay out until a composition ends with none after it: the second
// composition leaves nothing scheduled of the first.
test("an import waits through a composition that follows another at once", () => {
  const { editor, theirs, timers, arrive, agree } = sharedBody("Hello");
  editor.select("body", 5);

  editor.composing = true;
  editor.event("compositionstart");
  insert(theirs, 0, "> ");
  arrive();
  editor.event("compositionend");
  editor.event("compositionstart");
  assert.deepEqual(timers.pendingDelays(), []);
  agree("Hello");

  editor.composing = false;
  editor.event("compositionend");
  timers.runNext();
  agree("> Hello");
});

// A composition has ended and its hold is still scheduled to end when the
// editor is destroyed. Nothing of the editor's stays scheduled, and the
// field imports again.
test("an editor destroyed as a composition ends leaves nothing scheduled", () => {
  const { editor, theirs, timers, arrive, field } = sharedBody("Hello");
  editor.composing = true;
  editor.event("compositionstart");
  editor.composing = false;
  editor.event("compositionend");

  editor.destroy();
  insert(theirs, 0, "> ");
  arrive();

  assert.deepEqual(timers.pendingDelays(), []);
  assert.equal(field.read(), "> Hello");
});

test("an editor that is destroyed takes no more changes", () => {
  const { editor, theirs, arrive, field } = sharedBody("Hello");
  const before = editor.state;

  editor.destroy();
  insert(theirs, 0, "> ");
  arrive();

  assert.equal(field.read(), "> Hello");
  assert.equal(editor.state, before);
});
