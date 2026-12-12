/**
 * Copyright (c) 2026 Scott A Dixon
 *
 * One document shows several text fields: an edit that reaches into several
 * changes each, the application arranges which fields the document shows, and
 * every field node stays where the application put it.
 */
import assert from "node:assert/strict";
import test from "node:test";

import type { TextBinding } from "@clerkenwell/client";
import { arrangeFields, textFields, undo } from "@clerkenwell/prosemirror";
import { Schema } from "prosemirror-model";
import { EditorState } from "prosemirror-state";

import { noteDocument } from "../../client/tests/support/plans.js";
import { noteReplica } from "../../client/tests/support/replicas.js";
import { insert } from "../../client/tests/support/text.js";
import { docOf, Editor, editorOf, fieldKey, fieldNode, heading, writers } from "./support/editor.js";

/**
 * An editor that shows the bodies of three notes, each a document of its own,
 * with a heading before each. `agree` requires each field to hold the text
 * the editor shows for it, and the document to hold its headings and field
 * nodes in their places.
 */
function threeNotes(...bodies: [string, string, string]) {
  const replicas = bodies.map((body) => noteReplica({ ...noteDocument(), body }));
  const fields: Record<string, TextBinding> = {
    one: replicas[0]!.bindText("body"),
    two: replicas[1]!.bindText("body"),
    three: replicas[2]!.bindText("body")
  };
  const editor = editorOf(
    docOf(
      heading("First"), fieldNode("one", ""),
      heading("Second"), fieldNode("two", ""),
      heading("Third"), fieldNode("three", "")
    ),
    fields
  );
  const agree = (one: string, two: string, three: string): void => {
    assert.deepEqual(
      { one: editor.shown("one"), two: editor.shown("two"), three: editor.shown("three") },
      { one, two, three }
    );
    assert.deepEqual(
      { one: fields.one!.read(), two: fields.two!.read(), three: fields.three!.read() },
      { one, two, three }
    );
    const places: string[] = [];
    editor.state.doc.forEach((node) => places.push(fieldKey(node) ?? node.textContent));
    assert.deepEqual(places, ["First", "one", "Second", "two", "Third", "three"]);
  };
  return { replicas, fields, editor, agree };
}

test("an editor shows the fields of several documents, and an edit reaches the document of its field", () => {
  const { replicas, editor, agree } = threeNotes("Alpha", "Beta", "Gamma");
  agree("Alpha", "Beta", "Gamma");

  editor.select("two", 4);
  editor.type("!");
  const writer = replicas[2]!.fork();
  insert(writer.bindText("body"), 0, "> ");
  replicas[2]!.importUpdateBase64(writer.exportUpdateBase64());

  agree("Alpha", "Beta!", "> Gamma");
  assert.equal(replicas[1]!.currentDocument().body, "Beta!");
  assert.equal(replicas[0]!.currentDocument().body, "Alpha");
});

// The selection starts in the second paragraph of the first field and ends
// in the first paragraph of the second. Removing it must take the selected
// text from each field and leave both field nodes, and the heading between
// them, in place.
test("removing a selection that spans two fields changes both", () => {
  const { editor, agree } = threeNotes("One\nTwo", "Three\nFour", "Five");
  editor.select("one", 5, 2, "two");

  editor.backspace();

  agree("One\nT", "ree\nFour", "Five");
  assert.deepEqual(editor.selection("one"), { anchor: 5, head: 5 });
});

test("typing over a selection that spans two fields puts the text in the first", () => {
  const { editor, agree } = threeNotes("One\nTwo", "Three\nFour", "Five");
  editor.select("one", 5, 2, "two");

  editor.type("x");
  editor.type("y");

  agree("One\nTxy", "ree\nFour", "Five");
  assert.deepEqual(editor.selection("one"), { anchor: 7, head: 7 });
});

// The middle field lies wholly inside the selection. Its text goes and its
// node stays, holding one empty paragraph.
test("a selection that covers a whole field empties the field and keeps its node", () => {
  const { editor, agree } = threeNotes("One", "Two\nmore", "Three");
  editor.select("one", 1, 3, "three");

  editor.paste("pasted", "lines");

  agree("Opasted\nlines", "", "ee");
});

test("removing all a field's text keeps the field's node", () => {
  const { editor, agree } = threeNotes("One", "Two\nmore", "Three");
  editor.select("two", 0, 8);

  editor.backspace();
  agree("One", "", "Three");
  editor.type("New");

  agree("One", "New", "Three");
});

// The selection runs from the first field to the third, once written forwards
// and once from its end back to its start. Undo must return each field's text
// and the selection as it was, in the direction it had.
test("an edit of several fields is one undo step", () => {
  for (const [anchorKey, anchor, headKey, head] of [["one", 5, "three", 2], ["three", 2, "one", 5]] as const) {
    const { editor, agree } = threeNotes("One\nTwo", "Three\nFour", "Five");
    editor.select(anchorKey, anchor, head, headKey);
    editor.type("x");
    agree("One\nTx", "", "ve");

    assert.equal(undo(editor.state, editor.dispatch), true);

    agree("One\nTwo", "Three\nFour", "Five");
    assert.equal(editor.selection(anchorKey).anchor, anchor);
    assert.equal(editor.selection(headKey).head, head);
    assert.equal(undo(editor.state, editor.dispatch), false);
  }
});

// Backspace at the start of a field's text would join the field's node to the
// node before it: a heading for the summary, the summary's node for the body.
// No field's text changes by the join, so the document and the caret must
// stay as they were.
test("a join of a field node to the node before it changes nothing", () => {
  const { local } = writers("Body", "Summary");
  const fields = { body: local.bindText("body"), summary: local.bindText("summary") };
  const editor = editorOf(docOf(heading("Note"), fieldNode("summary", ""), fieldNode("body", "")), fields);
  const before = editor.state.doc;

  for (const key of ["summary", "body"] as const) {
    editor.select(key, 0);
    editor.backspace();

    assert.equal(editor.state.doc.eq(before), true, key);
    assert.equal(editor.state.selection.empty, true, key);
    assert.equal(editor.state.selection.head, editor.position(key, 0), key);
    assert.deepEqual([fields.summary.read(), fields.body.read()], ["Summary", "Body"]);
    assert.equal(undo(editor.state), false, key);
  }
});

// A field node arrives in a transaction the application did not mark, as a
// paste of a copied field would: once between two fields and once inside a
// field. The document must go on showing each field once, in its place, and
// each field must hold what its node shows.
test("an unmarked transaction cannot add a field node", () => {
  const { fields, editor, agree } = threeNotes("One", "Two", "Three");

  editor.dispatch(editor.state.tr.insert(editor.state.doc.content.size, fieldNode("two", "copy")));
  agree("One", "Two", "Three");

  editor.dispatch(editor.state.tr.insert(editor.position("one", 3) + 1, fieldNode("zero", "new")));
  agree(fields.one!.read(), "Two", "Three");
});

// The application adds the note's summary to a document that shows its body,
// then takes the body away. The plugin asks for a binding when a field
// appears, fills the new node, and lets go of a field that has gone.
test("the application arranges which fields the document shows", () => {
  const { local, remote } = writers("Body text", "Summary text");
  const asked: string[] = [];
  const editor = new Editor(docOf(fieldNode("body", "")), [textFields({
    field: fieldKey,
    binding: (key) => {
      asked.push(key);
      return local.bindText(key as "body" | "summary");
    }
  })]);
  assert.deepEqual(asked, ["body"]);

  editor.dispatch(arrangeFields(editor.state.tr.insert(0, [heading("Summary"), fieldNode("summary", "")])));

  assert.deepEqual(asked, ["body", "summary"]);
  assert.deepEqual(editor.fields(), ["summary", "body"]);
  assert.equal(editor.shown("summary"), "Summary text");
  editor.select("summary", 12);
  editor.type("!");
  assert.equal(local.currentDocument().summary, "Summary text!");

  const body = editor.position("body", 0) - 2;
  editor.dispatch(arrangeFields(editor.state.tr.delete(body, editor.state.doc.content.size)));
  const shown = editor.state;
  insert(remote.bindText("body"), 0, "> ");
  insert(remote.bindText("summary"), 0, "> ");
  local.importUpdateBase64(remote.exportUpdateBase64());

  assert.deepEqual(editor.fields(), ["summary"]);
  assert.equal(editor.shown("summary"), "> Summary text!");
  assert.equal(editor.state.doc.childCount, shown.doc.childCount);
  assert.deepEqual(asked, ["body", "summary"]);

  editor.dispatch(arrangeFields(editor.state.tr.insert(editor.state.doc.content.size, fieldNode("body", ""))));

  assert.deepEqual(asked, ["body", "summary", "body"]);
  assert.equal(editor.shown("body"), "> Body text");
});

// A field's binding holds its imports while the editor composes. A field the
// application takes out of the document during the composition must take its
// imports again, since no composition of the editor's can reach it.
test("a field the application removes during a composition imports again", () => {
  const { local, remote } = writers("Body text", "Summary text");
  const fields = { body: local.bindText("body"), summary: local.bindText("summary") };
  const editor = editorOf(docOf(fieldNode("summary", ""), fieldNode("body", "")), fields);
  editor.composing = true;
  editor.event("compositionstart");

  editor.dispatch(arrangeFields(editor.state.tr.delete(0, editor.position("body", 0) - 2)));
  insert(remote.bindText("summary"), 0, "> ");
  insert(remote.bindText("body"), 0, "> ");
  local.importUpdateBase64(remote.exportUpdateBase64());

  assert.equal(fields.summary.read(), "> Summary text");
  assert.equal(fields.body.read(), "Body text");
  editor.destroy();
  assert.equal(fields.body.read(), "> Body text");
});

// The application's transaction carries a field node with text of its own.
// The node must show what the field holds, and the field must not change.
test("an arranged field node takes its field's text", () => {
  const { local } = writers("Body text", "Summary text");
  const fields = { body: local.bindText("body"), summary: local.bindText("summary") };
  const editor = editorOf(docOf(fieldNode("body", "")), fields);

  editor.dispatch(arrangeFields(editor.state.tr.insert(0, fieldNode("summary", "Stale", "lines"))));

  assert.equal(editor.shown("summary"), "Summary text");
  assert.equal(fields.summary.read(), "Summary text");
});

test("a document that shows one field twice is refused", () => {
  const { local } = writers("Body text");
  const fields = { body: local.bindText("body") };
  assert.throws(
    () => editorOf(docOf(fieldNode("body", ""), fieldNode("body", "")), fields),
    /shows the text field body twice/
  );

  const editor = editorOf(docOf(fieldNode("body", "")), fields);
  assert.throws(
    () => editor.dispatch(arrangeFields(editor.state.tr.insert(0, fieldNode("body", "")))),
    /shows the text field body twice/
  );
  assert.deepEqual(editor.fields(), ["body"]);
});

// A field node holds a textblock for each line and nothing else. A schema
// whose field node admits a list cannot show a field.
test("a field node whose type admits a node that is no textblock is refused", () => {
  const lists = new Schema({
    nodes: {
      doc: { content: "field+" },
      field: { content: "(paragraph | list)+", attrs: { key: { default: "body" } } },
      list: { content: "paragraph+" },
      paragraph: { content: "text*" },
      text: {}
    }
  });
  const plugin = textFields({ field: fieldKey, binding: () => writers("Body").local.bindText("body") });
  const doc = lists.node("doc", null, [lists.node("field", null, [lists.node("paragraph")])]);

  assert.throws(
    () => EditorState.create({ doc, plugins: [plugin] }),
    /holds textblocks alone, and field admits list/
  );
});

test("one plugin serves one editor view", () => {
  const { local } = writers("Body text");
  const plugin = textFields({ field: fieldKey, binding: () => local.bindText("body") });
  const editor = new Editor(docOf(fieldNode("body", "")), [plugin]);

  assert.throws(() => new Editor(docOf(fieldNode("body", "")), [plugin]), /serves one editor view/);

  editor.destroy();
  assert.equal(new Editor(docOf(fieldNode("body", "")), [plugin]).shown("body"), "Body text");
});
