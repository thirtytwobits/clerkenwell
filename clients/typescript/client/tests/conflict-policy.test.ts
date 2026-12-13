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

/** The board's first archived column and that column's first card, by identity. */
function firstArchived(): { column: string; card: string } {
  const column = (sample("Board")["archive"] as DocumentRecord[])[0];
  const card = (column?.["cards"] as DocumentRecord[])[0];
  return { column: column?.["column_id"] as string, card: card?.["card_id"] as string };
}

/** An archived column no fixture holds, with one card. */
function addedColumn(title: string): DocumentRecord {
  const column = structuredClone((sample("Board")["archive"] as DocumentRecord[])[0]) as DocumentRecord;
  const card = { ...(column["cards"] as DocumentRecord[])[0], card_id: "added-card" };
  return { ...column, column_id: "added", title, cards: [card] };
}

/** The board with `column` appended to its archive. */
function withArchived(column: DocumentRecord): DocumentRecord {
  const board = sample("Board");
  (board["archive"] as DocumentRecord[]).push(column);
  return board;
}

/** The board with `card` appended to its first archived column. */
function withArchivedCard(card: DocumentRecord): DocumentRecord {
  const board = sample("Board");
  const column = (board["archive"] as DocumentRecord[])[0] as DocumentRecord;
  (column["cards"] as DocumentRecord[]).push(card);
  return board;
}

test("an edit that adds a keyed item sets the item's immutable fields", () => {
  const { wip_limit: _, ...column } = addedColumn("Added");
  const card = (column["cards"] as DocumentRecord[])[0] as DocumentRecord;
  for (const kind of ["human", "agent"] as const) {
    assert.deepEqual(judge("Board", withArchived(column), sample("Board"), kind), []);
    assert.deepEqual(judge("Board", withArchivedCard(card), sample("Board"), kind), []);
  }
});

test("an immutable field of a keyed item the base holds refuses any change", () => {
  const { column, card } = firstArchived();
  const retitled = sample("Board");
  const recarded = sample("Board");
  const archived = (board: DocumentRecord) => (board["archive"] as DocumentRecord[])[0] as DocumentRecord;
  archived(retitled)["title"] = "Retitled";
  ((archived(recarded)["cards"] as DocumentRecord[])[0] as DocumentRecord)["done"] = false;

  assert.deepEqual(judge("Board", retitled, sample("Board")), [`archive[${column}].title`]);
  assert.deepEqual(judge("Board", recarded, sample("Board")), [`archive[${column}].cards[${card}].done`]);
});

test("an edit that removes a keyed item changes none of the item's immutable fields", () => {
  const withoutColumn = sample("Board");
  (withoutColumn["archive"] as DocumentRecord[]).splice(0, 1);
  const withoutCard = sample("Board");
  const column = (withoutCard["archive"] as DocumentRecord[])[0] as DocumentRecord;
  (column["cards"] as DocumentRecord[]).splice(0, 1);
  for (const kind of ["human", "agent"] as const) {
    assert.deepEqual(judge("Board", withoutColumn, sample("Board"), kind), []);
    assert.deepEqual(judge("Board", withoutCard, sample("Board"), kind), []);
  }
});

test("an edit adds a keyed item the accepted document holds only with the same immutable value", () => {
  const mine = withArchived(addedColumn("Mine"));
  assert.deepEqual(judge("Board", mine, withArchived(addedColumn("Theirs"))), ["archive[added].title"]);
  assert.deepEqual(judge("Board", mine, withArchived(addedColumn("Mine"))), []);
});

test("a kind of writer adds a keyed item only as it may create a document", () => {
  const added = withArchived(addedColumn("Added"));
  const { column } = firstArchived();
  assert.deepEqual(judge("Board", added, sample("Board"), "agent"), ["archive[added].wip_limit"]);
  assert.deepEqual(judge("Board", added, sample("Board"), "human"), []);
  assert.ok(
    creationConflictingFieldPaths(COLLABORATION_PLANS.Board, sample("Board"), "agent")
      .includes(`archive[${column}].wip_limit`)
  );
});

test("a move is judged by the policy of the member that names the parent", () => {
  const outline = COLLABORATION_PLANS.Outline;
  const judgedAs = (conflict: CollaborationFieldPlan["conflict"]) => ({
    ...outline,
    fields: {
      ...outline.fields,
      "items.*.parent_id": { ...outline.fields["items.*.parent_id"], conflict }
    }
  });
  const item = (itemId: string, parent?: string): DocumentRecord => ({
    item_id: itemId,
    ...(parent === undefined ? {} : { parent_id: parent }),
    text: itemId,
    done: false
  });
  const tree = (...items: DocumentRecord[]): DocumentRecord => ({ ...sample("Outline"), items });
  const base = tree(item("a"), item("b"), item("c"), item("d"));
  const client = tree(item("a"), item("b"), item("c", "a"), item("d"));
  const movedElsewhere = tree(item("a"), item("b"), item("c", "b"), item("d"));
  const anotherMoved = tree(item("a"), item("b"), item("c"), item("d", "b"));
  const edited = tree(item("a"), item("b"), { ...item("c"), text: "edited" }, item("d"));

  for (const kind of ["human", "agent", "service", "system"] as const) {
    const judged = (conflict: CollaborationFieldPlan["conflict"], current: DocumentRecord) =>
      conflictingFieldPaths(judgedAs(conflict), base, client, current, kind);
    assert.deepEqual(judged("explicit", movedElsewhere), ["items[c].parent_id"], kind);
    for (const accepted of [base, client, anotherMoved, edited]) {
      assert.deepEqual(judged("explicit", accepted), [], kind);
    }
    for (const accepted of [base, client, movedElsewhere, anotherMoved, edited]) {
      assert.deepEqual(judged("lastWriterWins", accepted), [], kind);
    }
  }
});
