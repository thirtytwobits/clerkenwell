/**
 * Copyright (c) 2026 Scott A Dixon
 *
 * A person's edits in the editor reach the text field the document shows.
 */
import assert from "node:assert/strict";
import test from "node:test";

import type { TextBindingChange, TextEdit } from "@clerkenwell/client";
import { undo } from "@clerkenwell/prosemirror";
import { TextSelection } from "prosemirror-state";

import { insert } from "../../client/tests/support/text.js";
import { docOf, editorOf, exchange, fieldNode, schema, writers } from "./support/editor.js";

/**
 * An editor of one note's body. `agree` requires the field to hold the text
 * the editor shows, in its binding and in the replica's document.
 */
function bodyEditor(text: string) {
  const { local } = writers(text);
  const field = local.bindText("body");
  const editor = editorOf(docOf(fieldNode("body", "")), { body: field });
  const agree = (expected: string): void => {
    assert.equal(editor.shown("body"), expected);
    assert.equal(field.read(), expected);
    assert.equal(local.currentDocument().body, expected);
  };
  return { field, editor, agree };
}

/** The ranges `field` reports for each local edit it takes from here on. */
function reported(field: { subscribe(listener: (change: TextBindingChange) => void): () => void }): TextEdit[][] {
  const edits: TextEdit[][] = [];
  field.subscribe((change) => {
    assert.equal(change.origin, "local");
    edits.push([...change.changes]);
  });
  return edits;
}

// The document starts with an empty field node. The editor must show the
// field's text, a paragraph for each line, before anyone edits.
test("an editor shows the text its field holds, a paragraph for each line", () => {
  const { editor, agree } = bodyEditor("First line\nSecond line\n\nFourth line");

  agree("First line\nSecond line\n\nFourth line");
  let paragraphs = 0;
  editor.state.doc.descendants((node) => {
    if (node.type.name === "paragraph") paragraphs++;
  });
  assert.equal(paragraphs, 4);
});

test("typing in the editor reaches the field", () => {
  const { editor, agree } = bodyEditor("Hello world");

  editor.select("body", 5);
  editor.type(", dear");
  agree("Hello, dear world");
  editor.select("body", 0);
  editor.type("🦊 ");
  agree("🦊 Hello, dear world");
});

test("deleting in the editor reaches the field", () => {
  const { editor, agree } = bodyEditor("Hello, dear world");

  editor.select("body", 11);
  editor.backspace();
  editor.backspace();
  agree("Hello, de world");
  editor.select("body", 5, 9);
  editor.backspace();
  agree("Hello world");
});

// A paste of two paragraphs into the middle of a paragraph: the first joins
// the text before the caret and the second the text after it.
test("pasting in the editor reaches the field", () => {
  const { editor, agree } = bodyEditor("Hello world");

  editor.select("body", 6);
  editor.paste("big", "wide ");
  agree("Hello big\nwide world");
  editor.select("body", 0, 5);
  editor.paste("Goodbye");
  agree("Goodbye big\nwide world");
});

test("splitting a paragraph and joining two paragraphs reach the field as a line break", () => {
  const { editor, agree } = bodyEditor("Hello world");

  editor.select("body", 5);
  editor.enter();
  agree("Hello\n world");
  editor.enter();
  agree("Hello\n\n world");
  editor.backspace();
  editor.backspace();
  agree("Hello world");
});

// Every character of "aaaa" is the same, so the text before and after an
// edit does not say where the edit was. The field must be told the place the
// person edited.
test("an edit reaches the field as the range the person changed", () => {
  const { field, editor, agree } = bodyEditor("aaaa");
  const edits = reported(field);

  editor.select("body", 1);
  editor.type("a");
  editor.enter();
  editor.backspace();
  editor.select("body", 3);
  editor.backspace();

  agree("aaaa");
  assert.deepEqual(edits, [
    [{ from: 1, to: 1, insert: "a" }],
    [{ from: 2, to: 2, insert: "\n" }],
    [{ from: 2, to: 3, insert: "" }],
    [{ from: 2, to: 3, insert: "" }]
  ]);
});

// One transaction removes the first word and appends another. The field
// takes two edits, and neither covers the text between the two places.
test("a transaction that changes two places reaches the field as two edits", () => {
  const { field, editor, agree } = bodyEditor("Hello dear world");
  const edits = reported(field);

  const tr = editor.state.tr;
  tr.delete(editor.position("body", 0), editor.position("body", 6));
  tr.insertText(" again", tr.mapping.map(editor.position("body", 16)));
  editor.dispatch(tr);

  agree("dear world again");
  assert.deepEqual(edits, [
    [{ from: 0, to: 6, insert: "" }],
    [{ from: 10, to: 10, insert: " again" }]
  ]);
});

// The two animals share their first UTF-16 code unit. An edit that kept the
// shared unit would split a character, which a text field refuses.
test("replacing one character outside the Basic Multilingual Plane with another reaches the field", () => {
  const { editor, agree } = bodyEditor("A 🦊 here");

  editor.select("body", 2, 4);
  editor.type("🦁");

  agree("A 🦁 here");
});

// A mark, and a change of a paragraph's type, change no text.
test("a transaction that changes no text sends the field nothing", () => {
  const { field, editor, agree } = bodyEditor("Hello world");
  const edits = reported(field);

  editor.select("body", 3);
  editor.dispatch(editor.state.tr.setNodeMarkup(editor.position("body", 0) - 1, undefined, {}));

  agree("Hello world");
  assert.deepEqual(edits, []);
});

// The first word is made strong and a mention follows it: neither is text.
// The field must take neither as an edit, which the editor shows by having
// no step to undo. Text typed after the mention, and text another writer then
// inserts, must take the places the field gives them, and the mark and the
// mention must stay in the paragraph.
test("a mark and an inline node other than text reach no field, and text keeps its place around them", () => {
  const all = writers("Hello world");
  const field = all.local.bindText("body");
  const editor = editorOf(docOf(fieldNode("body", "")), { body: field });
  const start = editor.position("body", 0);

  editor.dispatch(editor.state.tr.addMark(start, start + 5, schema.marks.strong!.create()));
  editor.dispatch(editor.state.tr.insert(start + 5, schema.nodes.mention!.create()));
  assert.equal(field.read(), "Hello world");
  assert.equal(undo(editor.state), false);

  editor.dispatch(editor.state.tr.setSelection(TextSelection.create(editor.state.doc, start + 6)));
  editor.type("!");
  assert.equal(field.read(), "Hello! world");
  exchange(all);
  insert(all.remote.bindText("body"), 7, "big ");
  exchange(all);

  assert.equal(field.read(), "Hello! big world");
  const line = editor.state.doc.nodeAt(start - 1)!;
  assert.deepEqual(
    [line.child(0).text, line.child(0).marks.map((mark) => mark.type.name), line.child(1).type.name, line.child(2).text],
    ["Hello", ["strong"], "mention", "! big world"]
  );
  assert.deepEqual(editor.selection("body"), { anchor: 6, head: 6 });
});
