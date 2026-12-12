/**
 * Copyright (c) 2026 Scott A Dixon
 *
 * A rich text field in an editor: the editor shows the field's ranges as
 * marks, its line values as its paragraphs' attributes and its embedded
 * values as nodes, and sends each change of them to the field.
 */
import assert from "node:assert/strict";
import test from "node:test";

import type { TextBinding, TextMarkEdit } from "@clerkenwell/client";
import { textFields, type TextMarksView, undo } from "@clerkenwell/prosemirror";
import { type Node, Schema } from "prosemirror-model";

import { noteDocument, type RichNoteBody } from "../../client/tests/support/plans.js";
import { noteReplica, richNoteReplica } from "../../client/tests/support/replicas.js";
import { Editor } from "./support/editor.js";

/**
 * Field nodes of paragraphs whose `kind` shows the line value of that name.
 * A `class` mark shows a class range of its value, and classes overlap; a
 * `link` mark shows a link range and ends where it ends. A figure shows an
 * embedded figure, and a mention shows nothing of the field.
 */
const schema = new Schema({
  nodes: {
    doc: { content: "field+" },
    field: { content: "paragraph+", attrs: { key: { default: "body" } } },
    paragraph: { content: "inline*", attrs: { kind: { default: null } } },
    figure: { group: "inline", inline: true, atom: true, attrs: { source: {} } },
    mention: { group: "inline", inline: true, atom: true },
    text: { group: "inline" }
  },
  marks: {
    class: { attrs: { value: {} }, excludes: "" },
    link: { attrs: { to: {} }, inclusive: false }
  }
});

const view: TextMarksView = {
  range: (mark) =>
    mark.type.name === "class" ? { name: "class", value: mark.attrs.value as string }
    : mark.type.name === "link" ? { name: "link", value: mark.attrs.to as string }
    : null,
  mark: (shown, name, value) =>
    name === "class" ? shown.marks.class!.create({ value })
    : name === "link" ? shown.marks.link!.create({ to: value })
    : null,
  lineValues: (line) => (line.attrs.kind === null ? {} : { kind: line.attrs.kind }),
  line: (shown, values) => ({ type: shown.nodes.paragraph!, attrs: { kind: values.kind ?? null } }),
  embedded: (node) => (node.type.name === "figure" ? { name: "figure", value: node.attrs.source } : null),
  embed: (shown, _name, value) => shown.nodes.figure!.create({ source: value })
};

const emphasis = schema.marks.class!.create({ value: "emphasis" });
const strong = schema.marks.class!.create({ value: "strong" });

/** The doc of one field node, `key`, of empty paragraphs. */
function blank(key = "body"): Node {
  return schema.node("doc", null, [schema.node("field", { key }, [schema.node("paragraph")])]);
}

/** An editor that shows `binding` as the field `body`, and its marks by `view`. */
function editorOf(binding: TextBinding): Editor {
  return new Editor(blank(), [textFields({ field: fieldOf, binding: () => binding, marks: view })]);
}

function fieldOf(node: Node): string | null {
  return node.type.name === "field" ? (node.attrs.key as string) : null;
}

/** A writer of a note whose body is `body`, an editor of the body, and another writer. */
function writers(body: RichNoteBody) {
  const seed = richNoteReplica(body);
  const local = seed.fork();
  const remote = seed.fork();
  const field = local.bindText("body");
  const editor = editorOf(field);
  const exchange = (): void => {
    remote.importUpdateBase64(local.exportUpdateBase64());
    local.importUpdateBase64(remote.exportUpdateBase64());
  };
  return { local, remote, field, editor, exchange };
}

/** The document position of `offset` in the text of the field node `body`. */
function position(editor: Editor, offset: number): number {
  return editor.position("body", offset);
}

function edit(binding: TextBinding, changes: { from: number; to: number; insert: string }[], marks: TextMarkEdit[]): void {
  binding.edit({
    baseRevision: binding.revision,
    changes,
    selectionBefore: { anchor: 0, head: 0 },
    selectionAfter: { anchor: 0, head: 0 },
    group: "other",
    marks
  });
}

test("an editor shows a rich text field's ranges as marks, line values as attributes and embedded values as nodes", () => {
  const { editor } = writers({
    text: "Rain￼ fell.\nAll night.",
    ranges: [{ name: "class", value: "emphasis", from: 0, to: 5 }, { name: "link", value: "weather", from: 6, to: 10 }],
    lines: [{ name: "kind", line: 1, value: "quotation" }],
    embeds: [{ name: "figure", at: 4, value: "rain.png" }]
  });

  const expected = schema.node("field", { key: "body" }, [
    schema.node("paragraph", null, [
      schema.text("Rain", [emphasis]),
      schema.nodes.figure!.create({ source: "rain.png" }, null, [emphasis]),
      schema.text(" "),
      schema.text("fell", [schema.marks.link!.create({ to: "weather" })]),
      schema.text(".")
    ]),
    schema.node("paragraph", { kind: "quotation" }, [schema.text("All night.")])
  ]);
  assert.ok(editor.state.doc.child(0).eq(expected), JSON.stringify(editor.state.doc.child(0).toJSON()));
});

test("a mark the person gives text reaches the field as a range", () => {
  const { local, editor } = writers({ text: "It rained all night." });

  editor.dispatch(editor.state.tr.addMark(position(editor, 3), position(editor, 9), strong));

  assert.deepEqual(local.currentDocument().body, {
    text: "It rained all night.",
    ranges: [{ name: "class", value: "strong", from: 3, to: 9 }]
  });
});

test("a mark the person removes leaves the field without the range", () => {
  const { local, editor } = writers({
    text: "It rained all night.",
    ranges: [{ name: "class", value: "emphasis", from: 0, to: 9 }]
  });

  editor.dispatch(editor.state.tr.removeMark(position(editor, 3), position(editor, 9), emphasis));

  assert.deepEqual(local.currentDocument().body.ranges, [{ name: "class", value: "emphasis", from: 0, to: 3 }]);
});

test("typed text takes the ranges of the marks the editor gives it, and no other", () => {
  const { local, editor } = writers({
    text: "It rained.",
    ranges: [{ name: "class", value: "emphasis", from: 3, to: 9 }]
  });

  // The class range expands at its end and the editor's class mark is
  // inclusive: text typed at the end of "rained" is emphasised in both.
  editor.select("body", 9);
  editor.type(" hard");
  // A stored strong mark gives typed text a class the field holds nowhere near.
  editor.select("body", 0);
  editor.dispatch(editor.state.tr.addStoredMark(strong));
  editor.type("So ");
  // Text typed at the start of the emphasis takes neither class.
  editor.select("body", 6);
  editor.dispatch(editor.state.tr.setStoredMarks([]));
  editor.type("all ");
  // Text typed at the end of the emphasis with no mark stays outside it,
  // though the field's range expands at its end.
  editor.select("body", 21);
  editor.dispatch(editor.state.tr.setStoredMarks([]));
  editor.type(" now");

  assert.deepEqual(local.currentDocument().body, {
    text: "So It all rained hard now.",
    ranges: [
      { name: "class", value: "strong", from: 0, to: 3 },
      { name: "class", value: "emphasis", from: 10, to: 21 }
    ]
  });
});

test("splitting a paragraph that has a value gives the value to both paragraphs", () => {
  const { local, editor } = writers({
    text: "It rained all night.",
    lines: [{ name: "kind", line: 0, value: "quotation" }]
  });

  editor.select("body", 9);
  editor.enter();

  assert.deepEqual(local.currentDocument().body, {
    text: "It rained\n all night.",
    lines: [{ name: "kind", line: 0, value: "quotation" }, { name: "kind", line: 1, value: "quotation" }]
  });
});

test("a paragraph's attribute the person sets reaches the field as its line's value", () => {
  const { local, editor } = writers({ text: "It rained.\nAll night." });
  const second = editor.state.doc.child(0).child(0).nodeSize + 1;

  editor.dispatch(editor.state.tr.setNodeMarkup(second, null, { kind: "quotation" }));

  assert.deepEqual(local.currentDocument().body.lines, [{ name: "kind", line: 1, value: "quotation" }]);
});

test("a node the person inserts that shows a value embeds the value in the field", () => {
  const { local, editor } = writers({ text: "Rain fell." });

  editor.select("body", 4);
  editor.dispatch(editor.state.tr.replaceSelectionWith(schema.nodes.figure!.create({ source: "rain.png" }), false));

  assert.deepEqual(local.currentDocument().body, {
    text: "Rain￼ fell.",
    embeds: [{ name: "figure", at: 4, value: "rain.png" }]
  });
});

// A paste whose text holds a U+FFFC, as text copied from a document with an
// attachment does, inserts the text without the U+FFFC: the field, which
// declares embedded values, takes the text and embeds nothing.
test("a paste drops each U+FFFC of the text it inserts", () => {
  const { local, editor } = writers({ text: "Rain fell." });

  editor.select("body", 4);
  editor.paste(" \uFFFCand hail\uFFFC");

  assert.deepEqual(local.currentDocument().body, { text: "Rain and hail fell." });
  assert.equal(editor.shown("body"), "Rain and hail fell.");
});

test("another writer's ranges, line values and embedded values appear in the editor", () => {
  const { remote, editor, exchange } = writers({ text: "Rain fell.\nAll night." });
  const other = remote.bindText("body");

  edit(other, [{ from: 4, to: 4, insert: "￼" }], [
    { kind: "embed", name: "figure", at: 4, value: "rain.png" },
    { kind: "range", name: "class", value: "emphasis", from: 6, to: 10, set: true },
    { kind: "line", name: "kind", line: 1, value: "quotation" }
  ]);
  exchange();

  const expected = schema.node("field", { key: "body" }, [
    schema.node("paragraph", null, [
      schema.text("Rain"),
      schema.nodes.figure!.create({ source: "rain.png" }),
      schema.text(" "),
      schema.text("fell", [emphasis]),
      schema.text(".")
    ]),
    schema.node("paragraph", { kind: "quotation" }, [schema.text("All night.")])
  ]);
  assert.ok(editor.state.doc.child(0).eq(expected), JSON.stringify(editor.state.doc.child(0).toJSON()));
});

test("undo takes back a mark the person gave, in the editor and in the field", () => {
  const { local, editor } = writers({ text: "It rained." });
  editor.dispatch(editor.state.tr.addMark(position(editor, 3), position(editor, 9), strong));

  assert.equal(undo(editor.state, editor.dispatch), true);

  assert.equal(local.currentDocument().body.ranges, undefined);
  assert.equal(editor.state.doc.rangeHasMark(0, editor.state.doc.content.size, schema.marks.class!), false);
});

test("in a plain text field a mark reaches nothing", () => {
  const replica = noteReplica({ ...noteDocument(), body: "Rain fell." });
  const field = replica.bindText("body");
  const editor = editorOf(field);
  const revision = field.revision;

  editor.dispatch(editor.state.tr.addMark(position(editor, 0), position(editor, 4), strong));

  assert.equal(field.revision, revision);
  assert.equal(replica.currentDocument().body, "Rain fell.");
});
