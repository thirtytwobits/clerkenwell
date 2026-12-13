/**
 * Copyright (c) 2026 Scott A Dixon
 *
 * Anchors in a bound text: an anchor names a place in one text and resolves
 * to the place's UTF-16 offset after edits before it, in any replica of the
 * document's history.
 */
import assert from "node:assert/strict";
import test from "node:test";

import type { TextBinding } from "@clerkenwell/client";

import { noteDocument } from "./support/plans.js";
import { noteReplica, type NoteReplica } from "./support/replicas.js";
import { insert } from "./support/text.js";

function note(body: string): NoteReplica {
  return noteReplica({ ...noteDocument(), body, summary: "Summary." });
}

function remove(binding: TextBinding, from: number, to: number): void {
  binding.edit({
    baseRevision: binding.revision,
    changes: [{ from, to, insert: "" }],
    selectionBefore: { anchor: to, head: to },
    selectionAfter: { anchor: from, head: from },
    group: "delete"
  });
}

// An anchor of each affinity at the place before "after" follows that place
// as characters of two UTF-16 code units are inserted and deleted before it.
test("an anchor follows its character through edits before it", () => {
  for (const affinity of [-1, 1] as const) {
    const replica = note("before 🦊 after");
    const body = replica.bindText("body");
    const anchor = body.anchor("before 🦊 ".length, affinity);

    remove(body, 0, "before 🦊".length);
    insert(body, 0, "new 🐈");

    assert.equal(body.read(), "new 🐈 after");
    assert.deepEqual(body.resolve(anchor), { offset: "new 🐈 ".length, deleted: false }, `${affinity}`);
    replica.disposeTextBindings();
  }
});

// Text inserted at an anchor's place goes on the side of the anchor away from
// the character the anchor holds to: "y" is inserted between "Rain" and
// " fell." where an anchor of each affinity stands.
test("text inserted at an anchor goes on the side away from its character", () => {
  const replica = note("Rain fell.");
  const body = replica.bindText("body");
  const before = body.anchor(4, -1);
  const after = body.anchor(4, 1);

  insert(body, 4, "y");

  assert.deepEqual(body.resolve(before), { offset: 4, deleted: false });
  assert.deepEqual(body.resolve(after), { offset: 5, deleted: false });
  replica.disposeTextBindings();
});

// An anchor whose character is deleted resolves to where the character was
// and reports the deletion: "fell" is deleted after anchors are made holding
// to its first character from before and to its last from after.
test("an anchor whose character is deleted resolves to where it was", () => {
  const replica = note("Rain fell.");
  const body = replica.bindText("body");
  const atStart = body.anchor(5, 1);
  const atEnd = body.anchor(9, -1);

  remove(body, 5, 9);

  assert.deepEqual(body.resolve(atStart), { offset: 5, deleted: true });
  assert.deepEqual(body.resolve(atEnd), { offset: 5, deleted: true });
  replica.disposeTextBindings();
});

// An anchor at the start that holds before stays at the start, and one at the
// end that holds after stays at the end, in a text that holds words and in an
// empty text, as text is written at each.
test("anchors at the start and end of a text stay there", () => {
  for (const initial of ["Rain fell.", ""]) {
    const replica = note(initial);
    const body = replica.bindText("body");
    const start = body.anchor(0, -1);
    const end = body.anchor(initial.length, 1);

    insert(body, initial.length, " All night.");
    insert(body, 0, "The ");

    assert.deepEqual(body.resolve(start), { offset: 0, deleted: false }, initial);
    assert.deepEqual(body.resolve(end), { offset: body.read().length, deleted: false }, initial);
    replica.disposeTextBindings();
  }
});

// An anchor made in one replica resolves in another replica of the same
// history once that replica has received the edits made after the anchor.
test("an anchor resolves in another replica of the document's history", () => {
  const seed = note("Rain fell.");
  const writer = seed.fork();
  const reader = seed.fork();
  const written = writer.bindText("body");
  const anchor = written.anchor(5, 1);

  insert(written, 0, "The ");
  reader.importUpdateBase64(writer.exportUpdateBase64());

  assert.deepEqual(reader.bindText("body").resolve(anchor), { offset: 9, deleted: false });
  seed.disposeTextBindings();
  writer.disposeTextBindings();
  reader.disposeTextBindings();
});

// An anchor made in another incarnation of a document resolves to no place:
// a note seeded apart from the first holds the same text under a history of
// its own.
test("an anchor of another incarnation resolves to no place", () => {
  const first = note("Rain fell.");
  const second = note("Rain fell.");
  const anchor = first.bindText("body").anchor(5, 1);

  assert.equal(second.bindText("body").resolve(anchor), null);
  first.disposeTextBindings();
  second.disposeTextBindings();
});

// A place past the end of the text, between the two code units of one
// character, or at no whole offset, is no place for an anchor.
test("an anchor is refused at an offset that is no place in the text", () => {
  const replica = note("a🦊");
  const body = replica.bindText("body");

  for (const offset of [2, 4, -1, 1.5]) {
    assert.throws(() => body.anchor(offset, 1), /is not a place in a text/, `${offset}`);
  }
  replica.disposeTextBindings();
});

// An anchor of another text field, and values that are no anchor, are refused.
test("an anchor of another text or no anchor is refused", () => {
  const replica = note("Rain fell.");
  const body = replica.bindText("body");
  const summary = replica.bindText("summary").anchor(0, 1);

  for (const anchor of [summary, "not an anchor", ""]) {
    assert.throws(() => body.resolve(anchor), /Invalid text anchor/, anchor);
  }
  replica.disposeTextBindings();
});
