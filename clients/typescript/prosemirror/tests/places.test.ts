/**
 * Copyright (c) 2026 Scott A Dixon
 *
 * Places in an editor's text fields: the place of a selection keeps to its
 * words as the text before it changes, and gives back the selection of those
 * words.
 */
import assert from "node:assert/strict";
import test from "node:test";

import { placeOfSelection, selectionOfPlace } from "@clerkenwell/prosemirror";

import { insert } from "../../client/tests/support/text.js";
import { docOf, editorOf, exchange, fieldNode, writers } from "./support/editor.js";

/** An editor of the body of the local writer of `writers`. */
function bodyEditor(body: string, summary = "Summary") {
  const notes = writers(body, summary);
  const fields = { body: notes.local.bindText("body"), summary: notes.local.bindText("summary") };
  const editor = editorOf(docOf(fieldNode("body", ""), fieldNode("summary", "")), fields);
  return { notes, fields, editor };
}

/** The document positions of the ends of the selection of `place` in `editor`. */
function selected(editor: ReturnType<typeof bodyEditor>["editor"], place: Parameters<typeof selectionOfPlace>[1]) {
  const found = selectionOfPlace(editor.state, place);
  return found === null ? null : { from: found.selection.from, to: found.selection.to, deleted: found.deleted };
}

// A selected run across two lines has a place, which gives back the
// selection of the same words after the person types at the start of the text
// and another writer types at the run's start, which goes outside the run.
test("the place of a selected run gives back the selection of its words after edits before it", () => {
  const { notes, editor } = bodyEditor("Rain fell.\nAll night.");
  editor.select("body", 5, 14);
  const place = placeOfSelection(editor.state);

  editor.select("body", 0);
  editor.type("The ");
  insert(notes.remote.bindText("body"), 5, "hard ");
  exchange(notes);

  assert.equal(editor.shown("body"), "The Rain hard fell.\nAll night.");
  assert.equal(place?.key, "body");
  assert.deepEqual(selected(editor, place!), {
    from: editor.position("body", 14),
    to: editor.position("body", 23),
    deleted: false
  });
});

// An empty selection is a point, which has no end and keeps to the
// character after it.
test("the place of the caret is a point that keeps to the character after it", () => {
  const { editor } = bodyEditor("Rain fell.");
  editor.select("body", 5);
  const place = placeOfSelection(editor.state);

  editor.type("now ");

  assert.equal(place?.end, undefined);
  const at = editor.position("body", 9);
  assert.deepEqual(selected(editor, place!), { from: at, to: at, deleted: false });
});

// A run whose words are deleted gives the empty selection of where they were,
// and reports the deletion.
test("the place of a deleted run gives the selection of where it was", () => {
  const { editor } = bodyEditor("Rain fell. All night.");
  editor.select("body", 5, 10);
  const place = placeOfSelection(editor.state);

  editor.backspace();

  const at = editor.position("body", 5);
  assert.deepEqual(selected(editor, place!), { from: at, to: at, deleted: true });
});

// A selection whose ends are in two fields has no place, and a place in a
// field the editor does not show has no selection.
test("a selection across fields has no place, and a place of no shown field no selection", () => {
  const { fields, editor } = bodyEditor("Rain fell.");
  editor.select("body", 2, 3, "summary");
  const elsewhere = { key: "excerpt", start: fields.body.anchor(0, 1) };

  assert.equal(placeOfSelection(editor.state), null);
  assert.equal(selectionOfPlace(editor.state, elsewhere), null);
});
