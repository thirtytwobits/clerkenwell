/**
 * Copyright (c) 2026 Scott A Dixon
 *
 * Undo and redo in the editor revert the local writer's steps through the
 * fields' bindings, newest first, across the fields the document shows.
 */
import assert from "node:assert/strict";
import test from "node:test";

import { arrangeFields, redo, textFields, undo, type UndoOrder, type UndoStep } from "@clerkenwell/prosemirror";

import { ManualTimers } from "../../client/tests/support/manual-timers.js";
import { insert } from "../../client/tests/support/text.js";
import { docOf, Editor, editorOf, exchange, fieldKey, fieldNode, heading, writers } from "./support/editor.js";

/**
 * An editor of one note's body and summary, and another writer of the same
 * note. The editor waits by `timers`, which the test advances.
 */
function note(body: string, summary = "Summary") {
  const all = writers(body, summary);
  const fields = { body: all.local.bindText("body"), summary: all.local.bindText("summary") };
  const timers = new ManualTimers();
  const editor = editorOf(
    docOf(heading("Summary"), fieldNode("summary", ""), heading("Body"), fieldNode("body", "")),
    fields,
    timers
  );
  const agree = (expectedBody: string, expectedSummary = summary): void => {
    assert.equal(editor.shown("body"), expectedBody);
    assert.equal(fields.body.read(), expectedBody);
    assert.equal(editor.shown("summary"), expectedSummary);
    assert.equal(fields.summary.read(), expectedSummary);
  };
  const back = (): boolean => undo(editor.state, editor.dispatch);
  const forward = (): boolean => redo(editor.state, editor.dispatch);
  return { ...all, fields, timers, editor, agree, back, forward };
}

test("undo reverts the local writer's last typing and leaves another writer's change", () => {
  const all = note("Hello world");
  all.editor.select("body", 5);
  all.editor.type(", dear");
  insert(all.remote.bindText("body"), 11, " again");
  exchange(all);
  all.agree("Hello, dear world again");

  assert.equal(all.back(), true);

  all.agree("Hello world again");
  assert.deepEqual(all.editor.selection("body"), { anchor: 5, head: 5 });
  assert.equal(all.back(), false);
  all.agree("Hello world again");
});

test("redo returns what undo reverted, with the caret after it", () => {
  const { editor, agree, back, forward } = note("Hello world");
  editor.select("body", 5);
  editor.type(", dear");
  back();

  assert.equal(forward(), true);

  agree("Hello, dear world");
  assert.deepEqual(editor.selection("body"), { anchor: 11, head: 11 });
  assert.equal(forward(), false);
});

test("an edit after an undo leaves nothing to redo", () => {
  const { editor, agree, back, forward } = note("Hello world");
  editor.select("body", 5);
  editor.type(", dear");
  back();
  editor.type("!");

  assert.equal(forward(), false);

  agree("Hello! world");
});

// Typing that goes on from the caret is one step. Typing after the caret has
// gone elsewhere, a deletion, a line break and a paste are each a step of
// their own. Each undo must take back exactly the newest of them.
test("consecutive typing is one undo step, and every other gesture its own", () => {
  const { editor, agree, back } = note("Hello world");
  editor.select("body", 5);
  editor.type(", dear");
  editor.select("body", 17);
  editor.type("!!");
  editor.backspace();
  editor.enter();
  editor.type("Bye");
  editor.paste(" now");
  const steps = [
    "Hello, dear world!\nBye now",
    "Hello, dear world!\nBye",
    "Hello, dear world!\n",
    "Hello, dear world!",
    "Hello, dear world!!",
    "Hello, dear world",
    "Hello world"
  ];
  agree(steps[0]!);

  for (const expected of steps.slice(1)) {
    assert.equal(back(), true, expected);
    agree(expected);
  }
  assert.equal(back(), false);
});

// One step in the body, then two in the summary. Each field's own history
// would undo its newest group whichever field the editor asked, so only the
// order across the two fields tells the editor's steps apart.
test("steps in several fields undo and redo newest first", () => {
  const { editor, agree, back, forward } = note("Body", "Summary");
  editor.select("body", 4);
  editor.type(" one");
  editor.select("summary", 7);
  editor.type(" two");
  editor.select("summary", 0);
  editor.type("> ");
  agree("Body one", "> Summary two");

  back();
  agree("Body one", "Summary two");
  back();
  agree("Body one", "Summary");
  assert.deepEqual(editor.selection("summary"), { anchor: 7, head: 7 });
  back();
  agree("Body", "Summary");
  assert.equal(back(), false);

  forward();
  agree("Body one", "Summary");
  forward();
  agree("Body one", "Summary two");
  forward();
  agree("Body one", "> Summary two");
  assert.equal(forward(), false);
});

// The undone step is in the body and the new edit in the summary. The
// summary's binding knows nothing of the body's history, so the editor has to
// forget the undone step itself.
test("an edit of one field after an undo in another leaves nothing to redo", () => {
  const { editor, agree, back, forward } = note("Body", "Summary");
  editor.select("body", 4);
  editor.type(" one");
  back();
  editor.select("summary", 7);
  editor.type("!");

  assert.equal(forward(), false);

  agree("Body", "Summary!");
});

// The note's abstract, which the editor does not show, is edited through its
// own binding between two keystrokes. That ends the body's undo group without
// a word to the editor. The editor's steps must still take back all it typed,
// newest first, and then have nothing left.
test("typing split by an edit of another field of the replica undoes in two steps", () => {
  const { local, editor, agree, back } = note("Hello");
  const abstract = local.bindText("abstract");
  editor.select("body", 5);
  editor.type(" a");
  insert(abstract, 0, "x");
  editor.type("b");
  agree("Hello ab");

  assert.equal(back(), true);
  agree("Hello a");
  assert.equal(back(), true);
  agree("Hello");
  assert.equal(back(), false);
});

// Every keystroke of a composition replaces the composing text, and the
// whole composition is one step.
test("one composition is one undo step", () => {
  const { editor, timers, agree, back } = note("Hello");
  editor.select("body", 5);
  editor.type(" ");

  editor.composing = true;
  editor.event("compositionstart");
  editor.type("n");
  editor.dispatch(editor.state.tr.insertText("に", editor.position("body", 6), editor.position("body", 7)));
  editor.dispatch(editor.state.tr.insertText("日本", editor.position("body", 6), editor.position("body", 7)));
  editor.composing = false;
  editor.event("compositionend");
  timers.runNext();
  editor.type("!");
  agree("Hello 日本!");

  back();
  agree("Hello 日本");
  back();
  agree("Hello ");
  back();
  agree("Hello");
});

test("without a dispatch the commands say whether there is a step to revert", () => {
  const { editor, back } = note("Hello");
  assert.equal(undo(editor.state), false);
  assert.equal(redo(editor.state), false);

  editor.select("body", 5);
  editor.type("!");
  assert.equal(undo(editor.state), true);
  assert.equal(redo(editor.state), false);

  back();
  assert.equal(undo(editor.state), false);
  assert.equal(redo(editor.state), true);
});

// A browser's own Undo and Redo, from its menu or a gesture, arrive as
// `beforeinput` events. The editor must run its steps and stop the browser's.
test("the browser's undo and redo input run the editor's steps", () => {
  const { editor, agree } = note("Hello");
  editor.select("body", 5);
  editor.type("!");
  let prevented = 0;
  const input = (inputType: string): void =>
    editor.event("beforeinput", { inputType, preventDefault: () => { prevented++; } });

  input("historyUndo");
  agree("Hello");
  input("historyRedo");
  agree("Hello!");
  input("insertText");

  agree("Hello!");
  assert.equal(prevented, 2);
});

// The body's step is the newest when the application takes the body out of
// the document, which leaves the step no field to undo an edit in. Undo must
// reach past it to the summary's step.
test("undo passes a step whose fields the document no longer shows", () => {
  const { editor, fields, back } = note("Body", "Summary");
  editor.select("summary", 7);
  editor.type("!");
  editor.select("body", 4);
  editor.type("?");
  editor.dispatch(arrangeFields(editor.state.tr.delete(editor.position("body", 0) - 2, editor.state.doc.content.size)));

  assert.equal(back(), true);

  assert.equal(fields.summary.read(), "Summary");
  assert.equal(fields.body.read(), "Body?");
  assert.equal(back(), false);
});

/**
 * An application's order of changes: the editor's steps and `other`, a change
 * of the application's own. It counts each time it is asked to undo and to
 * redo, and does neither.
 */
function applicationOrder() {
  const changes: (UndoStep | "other")[] = [];
  const asked = { undo: 0, redo: 0 };
  const order: UndoOrder = {
    record: (step) => { changes.push(step); },
    newest: (step) => changes.at(-1) === step,
    canUndo: () => changes.length > 0,
    canRedo: () => false,
    undo: () => { asked.undo++; return changes.length > 0; },
    redo: () => { asked.redo++; return false; }
  };
  const steps = (): UndoStep[] => changes.filter((change): change is UndoStep => change !== "other");
  return { order, changes, asked, steps };
}

/** An editor of one note's body and summary whose undo steps `order` keeps. */
function ordered(order: UndoOrder, body = "Hello", summary = "Summary") {
  const { local } = writers(body, summary);
  const fields = { body: local.bindText("body"), summary: local.bindText("summary") };
  const editor = new Editor(docOf(fieldNode("summary", ""), fieldNode("body", "")), [
    textFields({ field: fieldKey, binding: (key) => fields[key as "body" | "summary"], order })
  ]);
  return { editor, fields };
}

// Typing that goes on from the caret is one step, and a paste is another, so
// the order must be given two steps. Each step is then undone and redone
// through the order's own hold of it, newest first, with no command of the
// editor's.
test("an application's order is given each step the editor records, and reverts each", () => {
  const { order, steps } = applicationOrder();
  const { editor, fields } = ordered(order);
  editor.select("body", 5);
  editor.type(", dear");
  editor.paste(" reader");
  assert.equal(steps().length, 2);
  const [typed, pasted] = steps() as [UndoStep, UndoStep];

  assert.equal(pasted.undo(), true);
  assert.equal(fields.body.read(), "Hello, dear");
  assert.equal(editor.shown("body"), "Hello, dear");
  assert.equal(typed.undo(), true);
  assert.equal(fields.body.read(), "Hello");
  assert.deepEqual(editor.selection("body"), { anchor: 5, head: 5 });

  assert.equal(typed.redo(), true);
  assert.equal(pasted.redo(), true);
  assert.equal(fields.body.read(), "Hello, dear reader");
  assert.equal(editor.shown("body"), "Hello, dear reader");
});

// The application records a change of its own between two keystrokes at one
// caret. The second keystroke must be a step of its own, which undoes without
// the first.
test("typing joins a step only while the step is the order's newest change", () => {
  const { order, changes, steps } = applicationOrder();
  const { editor, fields } = ordered(order);
  editor.select("body", 5);
  editor.type("!");
  changes.push("other");
  editor.type("?");

  assert.equal(steps().length, 2);
  assert.equal(steps()[1]!.undo(), true);
  assert.equal(fields.body.read(), "Hello!");
});

// The summary's step is undone once the application has taken the summary out
// of the document, so the step has no field to undo an edit in.
test("a step whose fields the document no longer shows has no edit to undo", () => {
  const { order, steps } = applicationOrder();
  const { editor, fields } = ordered(order);
  editor.select("summary", 7);
  editor.type("!");
  editor.dispatch(arrangeFields(editor.state.tr.delete(0, editor.position("body", 0) - 2)));

  assert.equal(steps()[0]!.undo(), false);

  assert.equal(fields.summary.read(), "Summary!");
});

// With an application's order the commands and the browser's undo and redo
// input must ask the order, which here undoes nothing: the editor's text
// stays, and the order counts each request.
test("the commands and the browser's undo input ask an application's order", () => {
  const { order, asked } = applicationOrder();
  const { editor, fields } = ordered(order);
  assert.equal(undo(editor.state), false);
  editor.select("body", 5);
  editor.type("!");

  assert.equal(undo(editor.state), true);
  assert.equal(redo(editor.state), false);
  assert.equal(undo(editor.state, editor.dispatch), true);
  assert.equal(redo(editor.state, editor.dispatch), false);
  editor.event("beforeinput", { inputType: "historyUndo", preventDefault: () => {} });
  editor.event("beforeinput", { inputType: "historyRedo", preventDefault: () => {} });

  assert.deepEqual(asked, { undo: 2, redo: 2 });
  assert.equal(fields.body.read(), "Hello!");
});
