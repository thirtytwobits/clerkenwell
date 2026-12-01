/**
 * Copyright (c) 2026 Scott A Dixon
 *
 * Concurrent edits judged field by field against each field's conflict policy.
 */
import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import test from "node:test";

import {
  conflictingFieldPaths,
  creationConflictingFieldPaths,
  type CollaborationFieldPlan,
  type CollaborationWriterKind
} from "@clerkenwell/client";

import { COLLABORATION_PLANS } from "../../../../crates/clerkenwell-notebook/generated/typescript/index.js";

type Entity = keyof typeof COLLABORATION_PLANS;
type DocumentRecord = Record<string, unknown>;

const corpus = JSON.parse(
  await readFile(
    new URL(
      "../../../../crates/clerkenwell-notebook/generated/notebook.collaboration.fixtures.json",
      import.meta.url
    ),
    "utf8"
  )
) as { entities: { entity: Entity; wireDocument: DocumentRecord }[] };

function sample(entity: Entity): DocumentRecord {
  const fixture = corpus.entities.find((candidate) => candidate.entity === entity);
  assert.ok(fixture, `a ${entity} fixture`);
  return structuredClone(fixture.wireDocument);
}

function judge(
  entity: Entity,
  client: DocumentRecord,
  current: DocumentRecord,
  kind: CollaborationWriterKind = "human"
): string[] {
  return conflictingFieldPaths(COLLABORATION_PLANS[entity], sample(entity), client, current, kind);
}

function withNote(changes: DocumentRecord): DocumentRecord {
  return { ...sample("Note"), ...changes };
}

/** The board with its first column's title replaced. */
function withFirstColumnTitle(title: string): DocumentRecord {
  const board = sample("Board");
  const columns = board["columns"] as DocumentRecord[];
  columns[0] = { ...columns[0], title };
  return board;
}

function firstColumnId(): string {
  const columns = sample("Board")["columns"] as DocumentRecord[];
  const id = columns[0]?.["column_id"];
  assert.equal(typeof id, "string");
  return id as string;
}

test("an explicit field both sides changed to different values conflicts", () => {
  assert.deepEqual(
    judge("Note", withNote({ title: "Mine" }), withNote({ title: "Theirs" })),
    ["title"]
  );
});

test("an explicit field both sides changed to the same value does not conflict", () => {
  assert.deepEqual(judge("Note", withNote({ title: "Agreed" }), withNote({ title: "Agreed" })), []);
});

test("an explicit field only one side changed does not conflict", () => {
  assert.deepEqual(judge("Note", withNote({ title: "Mine" }), sample("Note")), []);
  assert.deepEqual(judge("Note", sample("Note"), withNote({ title: "Theirs" })), []);
});

test("an immutable field the edit changes conflicts even when nothing else changed it", () => {
  assert.deepEqual(judge("Note", withNote({ created_at: "rewritten" }), sample("Note")), ["created_at"]);
});

test("merged and last-writer-wins fields never conflict", () => {
  assert.deepEqual(
    judge(
      "Note",
      withNote({ summary: "Mine", pinned: false }),
      withNote({ summary: "Theirs", pinned: true, weight: 9 })
    ),
    []
  );
});

test("an explicit field of a nested group is named by its wire path", () => {
  const meta = sample("Note")["meta"] as DocumentRecord;
  assert.deepEqual(
    judge("Note", withNote({ meta: { ...meta, owner: "Mine" } }), withNote({ meta: { ...meta, owner: "Theirs" } })),
    ["meta.owner"]
  );
});

test("a kind of writer a field judges as immutable may not change it unopposed", () => {
  assert.deepEqual(judge("Note", withNote({ status: "archived" }), sample("Note"), "agent"), ["status"]);
  assert.deepEqual(judge("Note", withNote({ status: "archived" }), sample("Note"), "human"), []);
  assert.deepEqual(judge("Note", withNote({ title: "Mine" }), sample("Note"), "agent"), []);
});

test("creating a document sets fields only as their creator's kind may", () => {
  const plan = COLLABORATION_PLANS.Note;
  assert.deepEqual(creationConflictingFieldPaths(plan, sample("Note"), "agent"), ["status"]);
  assert.deepEqual(creationConflictingFieldPaths(plan, sample("Note"), "human"), []);
});

test("a keyed item's field is judged per item and named by the item's identity", () => {
  assert.deepEqual(
    judge("Board", withFirstColumnTitle("Mine"), withFirstColumnTitle("Theirs")),
    [`columns[${firstColumnId()}].title`]
  );
});

test("a writer's propose override requires review for a changed field", () => {
  const note = COLLABORATION_PLANS.Note;
  const plan = {
    ...note,
    fields: {
      ...note.fields,
      title: { ...note.fields.title, writers: { agent: "propose" as const } }
    }
  };
  const base = sample("Note");
  const edit = withNote({ title: "Needs review" });
  // @ts-expect-error A proposal requirement belongs to the writer override.
  plan.fields.title.writers.agent satisfies CollaborationFieldPlan["conflict"];
  assert.deepEqual(conflictingFieldPaths(plan, base, edit, base, "agent"), ["title"]);
  assert.deepEqual(conflictingFieldPaths(plan, base, base, edit, "agent"), []);
  assert.deepEqual(conflictingFieldPaths(plan, base, edit, base, "human"), []);
  assert.ok(creationConflictingFieldPaths(plan, edit, "agent").includes("title"));
  assert.deepEqual(creationConflictingFieldPaths(plan, edit, "human"), []);
});
