/**
 * Copyright (c) 2026 Scott A Dixon
 *
 * A rich text field holds ranges over its text, values of its lines and
 * values embedded in it, and merges each with the text it is in.
 */
import assert from "node:assert/strict";
import test from "node:test";

import { LoroDoc } from "loro-crdt";

import type {
  TextBinding,
  TextBindingChange,
  TextMarkEdit
} from "@clerkenwell/client";
import { CollaborationReplica } from "@clerkenwell/client/replica";

import { peerBlock } from "./support/peers.js";
import { RICH_NOTE_PLAN as NOTE_PLAN, type RichNote as Note, type RichNoteBody as Body } from "./support/plans.js";
import { mergeRewrites, richNoteReplica as replica } from "./support/replicas.js";
import { createScratchTextBinding, insert } from "./support/text.js";

function rewrite(body: Body): (note: Note) => Note {
  return (note) => ({ ...note, body });
}

/** The rich text `writer` holds, read from its operations. */
function held(writer: CollaborationReplica<Note>): Body {
  return writer.materializedDocument().body;
}

/** Two writers each rewrite `base`; each takes the other's rewrite, in both orders. */
function merged(base: Body, left: Body, right: Body): Body {
  const { forward, reverse } = mergeRewrites(replica(base), [rewrite(left), rewrite(right)]);
  assert.deepEqual(forward.body, reverse.body);
  return forward.body;
}

// A rich text written whole reads back as written: its text, its ranges, the
// values of its lines, the first line's among them, and its embedded values.
test("a rich text reads back as written", () => {
  const written: Body = {
    text: "It rained.\nAll night ￼.",
    ranges: [
      { name: "class", value: "emphasis", from: 3, to: 9 },
      { name: "link", value: "weather", from: 11, to: 14 }
    ],
    lines: [
      { name: "kind", line: 0, value: "opening" },
      { name: "kind", line: 1, value: "quotation" }
    ],
    embeds: [{ name: "figure", at: 21, value: { asset: "rain.png" } }]
  };

  assert.deepEqual(held(replica(written)), written);
});

// A rich text survives being sent as an update: a replica built from another
// replica's operations reads the same ranges, line values and embedded values.
test("a rich text reads back from its operations", () => {
  const written: Body = {
    text: "It rained.\n￼",
    ranges: [{ name: "class", value: "emphasis", from: 0, to: 2 }],
    lines: [{ name: "kind", line: 0, value: "opening" }],
    embeds: [{ name: "figure", at: 11, value: "rain.png" }]
  };

  const rebuilt = CollaborationReplica.from<Note>(
    "Note",
    NOTE_PLAN,
    { kind: "update", updateBase64: replica(written).exportUpdateBase64() },
    peerBlock()
  );

  assert.deepEqual(held(rebuilt), written);
});

// Ranges of one name and different values overlap, and each keeps its own
// extent. Ranges of one name and one value that overlap or touch read as one.
test("ranges of one name overlap by value and join by value", () => {
  const body = replica({
    text: "It rained all night.",
    ranges: [
      { name: "class", value: "emphasis", from: 3, to: 9 },
      { name: "class", value: "quotation", from: 0, to: 12 },
      { name: "class", value: "emphasis", from: 9, to: 12 },
      { name: "class", value: "emphasis", from: 10, to: 16 }
    ]
  });

  assert.deepEqual(held(body).ranges, [
    { name: "class", value: "quotation", from: 0, to: 12 },
    { name: "class", value: "emphasis", from: 3, to: 16 }
  ]);
});

// Two writers who set a range and edit the text concurrently converge on one
// text and one set of ranges, and the range covers the text typed inside it.
// The range expands at its end, so text inserted before its start stays
// outside it.
test("concurrent ranges and text edits converge", () => {
  const body = merged(
    { text: "It rained all night." },
    {
      text: "It rained all night.",
      ranges: [{ name: "class", value: "emphasis", from: 3, to: 9 }]
    },
    { text: "So It rai-ained all night." }
  );

  assert.deepEqual(body, {
    text: "So It rai-ained all night.",
    ranges: [{ name: "class", value: "emphasis", from: 6, to: 15 }]
  });
});

// Concurrent ranges of one name and different values both survive: two
// writers who give overlapping text different classes keep both.
test("concurrent ranges of different values both survive", () => {
  const body = merged(
    { text: "It rained all night." },
    {
      text: "It rained all night.",
      ranges: [{ name: "class", value: "emphasis", from: 3, to: 13 }]
    },
    {
      text: "It rained all night.",
      ranges: [{ name: "class", value: "quotation", from: 0, to: 9 }]
    }
  );

  assert.deepEqual(body.ranges, [
    { name: "class", value: "quotation", from: 0, to: 9 },
    { name: "class", value: "emphasis", from: 3, to: 13 }
  ]);
});

// A line's value stays with its line: when another writer inserts a line
// before it, the value moves down with the line.
test("a line value moves with its line", () => {
  const body = merged(
    { text: "It rained.\nAll night." },
    {
      text: "It rained.\nAll night.",
      lines: [{ name: "kind", line: 1, value: "quotation" }]
    },
    { text: "Then.\nIt rained.\nAll night." }
  );

  assert.deepEqual(body.lines, [{ name: "kind", line: 2, value: "quotation" }]);
});

// Joining two lines keeps the values of the first and drops the second's.
test("joining lines keeps the first line's values", () => {
  const writer = replica({
    text: "It rained.\nAll night.",
    lines: [
      { name: "kind", line: 0, value: "opening" },
      { name: "kind", line: 1, value: "quotation" }
    ]
  });
  const joined: Body = {
    text: "It rained. All night.",
    lines: [{ name: "kind", line: 0, value: "opening" }]
  };

  writer.replaceDocument({ note_id: "note-1", body: joined });

  assert.deepEqual(held(writer), joined);
});

// An embedded value one writer inserts and the text another writer edits
// around it converge with the value between the same two characters.
test("an embedded value stays between its characters", () => {
  const body = merged(
    { text: "Rain, then sun." },
    {
      text: "Rain￼, then sun.",
      embeds: [{ name: "figure", at: 4, value: "rain.png" }]
    },
    { text: "Heavy Rain, then hot sun." }
  );

  assert.deepEqual(body, {
    text: "Heavy Rain￼, then hot sun.",
    embeds: [{ name: "figure", at: 10, value: "rain.png" }]
  });
});

// A deletion that covers an embedded value removes it, and replacing an
// embedded value's value keeps its place.
test("an embedded value is removed with its character and replaced in its place", () => {
  const writer = replica({
    text: "Rain￼.",
    embeds: [{ name: "figure", at: 4, value: "rain.png" }]
  });
  const replaced: Body = {
    text: "Rain￼.",
    embeds: [{ name: "figure", at: 4, value: "storm.png" }]
  };

  writer.replaceDocument({ note_id: "note-1", body: replaced });
  assert.deepEqual(held(writer), replaced);

  writer.replaceDocument({ note_id: "note-1", body: { text: "Rain." } });
  assert.deepEqual(held(writer), { text: "Rain." });
});

// A replica refuses a rich text that holds a name its field does not declare,
// a range value that is not a string, a place outside its text, an embedded
// value not at a U+FFFC, a U+FFFC with no embedded value, and a member a rich
// text does not have.
test("a rich text outside its declarations is refused", () => {
  const refused: unknown[] = [
    { text: "Rain.", ranges: [{ name: "colour", value: "red", from: 0, to: 4 }] },
    { text: "Rain.", ranges: [{ name: "class", value: 7, from: 0, to: 4 }] },
    { text: "Rain.", ranges: [{ name: "class", value: "emphasis", from: 2, to: 9 }] },
    { text: "Rain.", ranges: [{ name: "class", value: "emphasis", from: 3, to: 3 }] },
    { text: "Rain.", lines: [{ name: "mood", line: 0, value: "grey" }] },
    { text: "Rain.", lines: [{ name: "kind", line: 1, value: "quotation" }] },
    { text: "Rain.", embeds: [{ name: "figure", at: 1, value: "rain.png" }] },
    { text: "Rain￼.", embeds: [{ name: "chart", at: 4, value: "rain.png" }] },
    { text: "Rain￼." },
    { text: "Rain.", colour: "red" }
  ];

  for (const body of refused) {
    assert.throws(() => replica(body as Body), Error, JSON.stringify(body));
  }
});

/** Makes `marks`, with no change to the characters, as one edit of `binding`. */
function mark(binding: TextBinding, marks: readonly TextMarkEdit[], group = "marking"): void {
  binding.edit({
    baseRevision: binding.revision,
    changes: [],
    selectionBefore: { anchor: 0, head: 0 },
    selectionAfter: { anchor: 0, head: 0 },
    group,
    marks
  });
}

const EMPHASIS: TextMarkEdit = { kind: "range", name: "class", value: "emphasis", from: 3, to: 9, set: true };

// A mark edit sets a range the binding reads back and the replica's document
// holds, and the binding reports a local change of its marks.
test("a mark edit sets a range the replica holds and reports its marks changed", () => {
  const writer = replica({ text: "It rained." });
  const field = writer.bindText("body");
  const changes: TextBindingChange[] = [];
  field.subscribe((change) => changes.push(change));

  mark(field, [EMPHASIS]);

  assert.deepEqual(field.readMarks().ranges, [{ name: "class", value: "emphasis", from: 3, to: 9 }]);
  assert.deepEqual(writer.currentDocument().body.ranges, field.readMarks().ranges);
  assert.deepEqual(changes.map(({ origin, marksChanged }) => ({ origin, marksChanged })), [
    { origin: "local", marksChanged: true }
  ]);
  writer.disposeTextBindings();
});

// A range another writer sets arrives as a remote change of the marks, and
// typing that leaves the marks alone reports none.
test("a remote mark arrives as a change of marks with a remote origin", () => {
  const seed = replica({ text: "It rained." });
  const [local, remote] = [seed.fork(), seed.fork()];
  const field = local.bindText("body");
  const changes: TextBindingChange[] = [];
  field.subscribe((change) => changes.push(change));

  insert(field, 0, "So ");
  mark(remote.bindText("body"), [EMPHASIS]);
  local.importUpdateBase64(remote.exportUpdateBase64());

  assert.deepEqual(changes.map(({ origin, marksChanged }) => ({ origin, marksChanged })), [
    { origin: "local", marksChanged: false },
    { origin: "remote", marksChanged: true }
  ]);
  assert.deepEqual(field.readMarks().ranges, [{ name: "class", value: "emphasis", from: 6, to: 12 }]);
  local.disposeTextBindings();
  remote.disposeTextBindings();
});

// A mark edit of what the text already holds writes no operation: the
// replica's update is unchanged and the binding reports no change.
test("a mark edit of what the text already holds writes nothing", () => {
  const writer = replica({ text: "It rained.\nAll night." });
  const field = writer.bindText("body");
  const line: TextMarkEdit = { kind: "line", name: "kind", line: 1, value: "quotation" };
  mark(field, [EMPHASIS, line]);
  const update = writer.exportUpdateBase64();
  const changes: TextBindingChange[] = [];
  field.subscribe((change) => changes.push(change));

  mark(field, [{ ...EMPHASIS, from: 4, to: 8 }, line, { kind: "line", name: "kind", line: 0, value: null }]);

  assert.equal(writer.exportUpdateBase64(), update);
  assert.deepEqual(changes, []);
  writer.disposeTextBindings();
});

// Undo takes back a mark edit and redo makes it again, each reported as a
// change of the marks from history.
test("undo takes back a mark edit and redo makes it again", () => {
  const writer = replica({ text: "It rained." });
  const field = writer.bindText("body");
  const changes: TextBindingChange[] = [];
  mark(field, [EMPHASIS]);
  field.subscribe((change) => changes.push(change));
  const caret = { anchor: 0, head: 0 };

  field.undo(caret);
  assert.deepEqual(field.readMarks().ranges, []);
  assert.equal(writer.currentDocument().body.ranges, undefined);

  field.redo(caret);
  assert.deepEqual(field.readMarks().ranges, [{ name: "class", value: "emphasis", from: 3, to: 9 }]);
  assert.deepEqual(changes.map(({ origin, marksChanged }) => ({ origin, marksChanged })), [
    { origin: "history", marksChanged: true },
    { origin: "history", marksChanged: true }
  ]);
  writer.disposeTextBindings();
});

// An edit that inserts a U+FFFC embeds a value at it in the same edit, and an
// edit's line values reach the first line and a later line.
test("an edit embeds a value at the U+FFFC it inserts and gives lines values", () => {
  const writer = replica({ text: "Rain.\nAll night." });
  const field = writer.bindText("body");

  field.edit({
    baseRevision: field.revision,
    changes: [{ from: 4, to: 4, insert: "\uFFFC" }],
    selectionBefore: { anchor: 4, head: 4 },
    selectionAfter: { anchor: 5, head: 5 },
    group: "figure",
    marks: [
      { kind: "embed", name: "figure", at: 4, value: "rain.png" },
      { kind: "line", name: "kind", line: 0, value: "opening" },
      { kind: "line", name: "kind", line: 1, value: "quotation" }
    ]
  });

  assert.deepEqual(writer.currentDocument().body, {
    text: "Rain\uFFFC.\nAll night.",
    lines: [
      { name: "kind", line: 0, value: "opening" },
      { name: "kind", line: 1, value: "quotation" }
    ],
    embeds: [{ name: "figure", at: 4, value: "rain.png" }]
  });
  writer.disposeTextBindings();
});

// A deletion that covers an embedded value removes the value with its
// U+FFFC, and undo returns the value to its place between the same two
// characters.
test("undo returns an embedded value a deletion removed to its place", () => {
  const embedded = { text: "Rain\uFFFC fell.", embeds: [{ name: "figure", at: 4, value: "rain.png" }] };
  const writer = replica(embedded);
  const field = writer.bindText("body");

  field.edit({
    baseRevision: field.revision,
    changes: [{ from: 3, to: 5, insert: "" }],
    selectionBefore: { anchor: 5, head: 5 },
    selectionAfter: { anchor: 3, head: 3 },
    group: "deleting"
  });
  assert.deepEqual(writer.currentDocument().body, { text: "Rai fell." });

  field.undo({ anchor: 3, head: 3 });
  assert.deepEqual(writer.currentDocument().body, embedded);
  writer.disposeTextBindings();
});

// A binding refuses, before changing anything, an inserted U+FFFC with no
// embedded value, a name the field does not declare, a range outside the
// text, and any mark of a plain text field.
test("an edit outside the field's declarations is refused before changing anything", () => {
  const writer = replica({ text: "It rained." });
  const field = writer.bindText("body");
  const refused: { changes: { from: number; to: number; insert: string }[]; marks: TextMarkEdit[] }[] = [
    { changes: [{ from: 0, to: 0, insert: "\uFFFC" }], marks: [] },
    { changes: [], marks: [{ kind: "range", name: "colour", value: "red", from: 0, to: 2, set: true }] },
    { changes: [], marks: [{ kind: "range", name: "class", value: "emphasis", from: 3, to: 40, set: true }] },
    { changes: [], marks: [{ kind: "line", name: "kind", line: 1, value: "quotation" }] }
  ];

  for (const { changes, marks } of refused) {
    assert.throws(() => field.edit({
      baseRevision: field.revision,
      changes,
      selectionBefore: { anchor: 0, head: 0 },
      selectionAfter: { anchor: 0, head: 0 },
      group: "refused",
      marks
    }), Error, JSON.stringify(marks));
    assert.equal(field.read(), "It rained.");
    assert.deepEqual(field.readMarks(), { ranges: [], lines: [], embeds: [] });
  }
  assert.throws(() => mark(createScratchTextBinding("It rained."), [EMPHASIS]), Error);
  writer.disposeTextBindings();
});

// After a resync replaces the document a binding edits, the binding still
// undoes a mark edit made before the resync, and another writer's mark the
// resync brings stays.
test("after a replacement resync undo takes back a mark edit", () => {
  const authority = new LoroDoc();
  authority.import(Buffer.from(replica({ text: "It rained" }).exportUpdateBase64(), "base64"));
  // Another writer's edit made before the snapshot's base, which a writer
  // holding only the snapshot cannot take: the resync replaces its document.
  const older = authority.fork();
  authority.getText(NOTE_PLAN.fields.body.storage.container).insert(9, ".");
  authority.commit();
  const base = authority.oplogFrontiers();
  const snapshot = (): string =>
    Buffer.from(authority.export({ mode: "shallow-snapshot", frontiers: base })).toString("base64");
  const writer = CollaborationReplica.from<Note>(
    "Note",
    NOTE_PLAN,
    { kind: "update", updateBase64: snapshot() },
    peerBlock()
  );
  const field = writer.bindText("body");
  mark(field, [EMPHASIS]);
  const remote = CollaborationReplica.from<Note>(
    "Note",
    NOTE_PLAN,
    { kind: "update", updateBase64: Buffer.from(older.export({ mode: "snapshot" })).toString("base64") },
    peerBlock()
  );
  mark(remote.bindText("body"), [{ kind: "range", name: "link", value: "weather", from: 0, to: 2, set: true }]);
  authority.import(Buffer.from(remote.exportUpdateBase64(), "base64"));

  writer.importVersionedUpdateBase64(NOTE_PLAN.schemaVersion, snapshot());
  field.undo({ anchor: 0, head: 0 });

  assert.deepEqual(writer.currentDocument().body, {
    text: "It rained.",
    ranges: [{ name: "link", value: "weather", from: 0, to: 2 }]
  });
  writer.disposeTextBindings();
  remote.disposeTextBindings();
});

