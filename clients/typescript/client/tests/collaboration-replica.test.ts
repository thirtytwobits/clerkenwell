/**
 * Copyright (c) 2026 Scott A Dixon
 *
 * The plan-driven Loro replica: where each storage kind lives, what survives a
 * round trip, what a write refuses, and how replicas exchange updates.
 */
import assert from "node:assert/strict";
import test from "node:test";

import { resolveCollaborationContainer, type CollaborationFieldPlan } from "@clerkenwell/client";
import {
  collaborationReplicaSource,
  requireCollaborationSchemaVersion
} from "@clerkenwell/client/replica";
import { LoroDoc } from "loro-crdt";

import { AuthoringResyncRequired } from "../src/authoring-state.js";
import { base64ToBytes } from "../src/binary.js";
import {
  collaborationDocumentToLoroDoc,
  materializeCollaborationDocumentFromLoroDoc
} from "../src/collaboration-replica.js";

import {
  BOARD_PLAN,
  boardDocument,
  NOTE_PLAN,
  noteDocument,
  valueAt,
  type BoardDocument,
  type NoteDocument
} from "./support/plans.js";
import { renameTask } from "./support/board-server.js";
import {
  boardReplica,
  boardReplicaFromUpdate,
  noteReplica,
  noteReplicaFromUpdate,
  roundTripBoard,
  roundTripNote
} from "./support/replicas.js";

const noteFields: readonly CollaborationFieldPlan[] = Object.values(NOTE_PLAN.fields);

/** The entries the note's structured list holds in every operation `updateBase64` carries. */
function storedLinks(updateBase64: string): unknown[] {
  const doc = new LoroDoc();
  try {
    doc.import(base64ToBytes(updateBase64));
    return doc.getList(NOTE_PLAN.fields.links.storage.container).toArray();
  } finally {
    doc.free();
  }
}

function withoutRevision<TDocument extends { etag?: string }>(document: TDocument): TDocument {
  const { etag: _etag, ...rest } = document;
  return rest as TDocument;
}

test("a document round-trips through an exported update unchanged", () => {
  assert.deepEqual(roundTripNote(noteDocument()), noteDocument());
  assert.deepEqual(roundTripBoard(boardDocument()), boardDocument());
});

test("every root field lives in the container and key its plan names", () => {
  const note = noteDocument();
  const doc = collaborationDocumentToLoroDoc(NOTE_PLAN, note);

  for (const field of noteFields) {
    const storage = field.storage;
    const value = valueAt(note, field.path);
    switch (storage.kind) {
      case "scalar":
        assert.deepEqual(doc.getMap(storage.container!).get(storage.key!), value, field.path);
        break;
      case "text":
        if (field.value.codec === "propertyText") {
          const property = value as NoteDocument["abstract"];
          assert.equal(doc.getText(storage.container!).toString(), property.value, field.path);
          assert.equal(
            doc.getMap(storage.metadataContainer!).get(storage.metadataKey!),
            property["$mime"],
            field.path
          );
        } else {
          assert.equal(doc.getText(storage.container!).toString(), value, field.path);
        }
        break;
      case "orderedList":
        assert.deepEqual(doc.getList(storage.container!).toArray(), value, field.path);
        break;
      case "structuredList":
        assert.deepEqual(doc.getList(storage.container!).toArray(), value, field.path);
        break;
      case "structuredMap":
        assert.deepEqual(doc.getMap(storage.container!).toJSON(), value, field.path);
        break;
      case "structuredDocument":
        assert.ok(doc.getMap(storage.container!).size > 0, field.path);
        break;
      case "derivedRevision":
        break;
      default:
        assert.fail(`The note plan has no ${storage.kind} field at the root.`);
    }
  }
});

test("a keyed sequence stores its identities in order and each item under its own containers", () => {
  const board = boardDocument();
  const doc = collaborationDocumentToLoroDoc(BOARD_PLAN, board);
  const columns = BOARD_PLAN.fields.columns.storage;
  const tasks = BOARD_PLAN.fields["columns.*.tasks"].storage;
  const taskTitle = BOARD_PLAN.fields["columns.*.tasks.*.title"].storage;
  const taskNotes = BOARD_PLAN.fields["columns.*.tasks.*.notes"].storage;

  assert.deepEqual(
    doc.getList(columns.orderContainer).toArray(),
    board.columns.map(({ column_id }) => column_id)
  );
  for (const column of board.columns) {
    const context = { column_id: column.column_id };
    assert.deepEqual(
      doc.getList(resolveCollaborationContainer(tasks.orderContainer, context)).toArray(),
      column.tasks.map(({ id }) => id)
    );
    for (const task of column.tasks) {
      const itemContext = { ...context, [tasks.identityVariable]: task.id };
      assert.equal(
        doc.getMap(resolveCollaborationContainer(taskTitle.containerTemplate, itemContext)).get(taskTitle.key),
        task.title
      );
      assert.equal(
        doc.getText(resolveCollaborationContainer(taskNotes.containerTemplate, itemContext)).toString(),
        task.notes
      );
    }
  }
});

test("a derived identity is read from the sequence, not stored as an item field", () => {
  const board = boardDocument();
  const doc = collaborationDocumentToLoroDoc(BOARD_PLAN, board);
  const column = board.columns[0]!;
  const item = doc.getMap(
    resolveCollaborationContainer(BOARD_PLAN.fields["columns.*.name"].storage.containerTemplate, {
      column_id: column.column_id
    })
  );

  assert.equal(item.get("column_id"), undefined);
  assert.deepEqual(
    materializeCollaborationDocumentFromLoroDoc<BoardDocument>(doc, BOARD_PLAN, null).columns
      .map(({ column_id }) => column_id),
    board.columns.map(({ column_id }) => column_id)
  );
});

test("a derived revision is never stored and is supplied when materialising", () => {
  const revision = "replica:test-revision";
  const replica = noteReplica({ ...noteDocument(), etag: "written-by-a-client" });
  const reread = noteReplicaFromUpdate(replica.exportUpdateBase64());

  assert.equal(reread.currentDocument().etag, undefined);
  assert.equal(reread.materializedDocument(revision).etag, revision);
  assert.deepEqual(withoutRevision(reread.materializedDocument(revision)), noteDocument());
});

test("an absent optional field stays absent rather than acquiring content", () => {
  const note: NoteDocument = noteDocument();
  delete note.rating;
  delete note.subtitle;
  delete note.summary;
  delete note.attributes;
  delete note.outline;
  const board: BoardDocument = boardDocument();
  delete board.description;
  delete board.columns[0]!.tasks[0]!.estimate_hours;

  const note2 = roundTripNote(note);
  const board2 = roundTripBoard(board);

  assert.deepEqual(note2, note);
  for (const field of ["rating", "subtitle", "summary", "attributes", "outline"]) {
    assert.ok(!(field in note2), field);
  }
  assert.deepEqual(board2, board);
  assert.ok(!("description" in board2));
  assert.ok(!("archive" in board2));
});

test("an optional string left empty comes back absent", () => {
  const note = { ...noteDocument(), subtitle: "", summary: "" };
  const board = { ...boardDocument(), description: "" };

  const note2 = roundTripNote(note);

  assert.ok(!("subtitle" in note2));
  assert.ok(!("summary" in note2));
  assert.ok(!("description" in roundTripBoard(board)));
});

test("an optional field in a present group comes back absent or empty, and keeps that shape", () => {
  const note = noteDocument();
  delete note.style.accent_colour;

  const once = roundTripNote(note);
  const accent = once.style.accent_colour;

  assert.ok(accent === undefined || accent === "", `accent_colour came back as ${JSON.stringify(accent)}`);
  assert.equal(once.style.font_family, note.style.font_family);
  assert.deepEqual(roundTripNote(once), once);
});

test("an explicitly present empty map, document or optional sequence stays present", () => {
  const note = { ...noteDocument(), attributes: {}, outline: {} };
  const board = { ...boardDocument(), archive: [] };

  const note2 = roundTripNote(note);
  const board2 = roundTripBoard(board);

  assert.deepEqual(note2.attributes, {});
  assert.deepEqual(note2.outline, {});
  assert.deepEqual(board2.archive, []);
});

test("required empty lists and sequences round-trip empty", () => {
  const note = { ...noteDocument(), tags: [], links: [] };
  const board = {
    ...boardDocument(),
    columns: [{ column_id: "empty", name: "Empty", brief: "", tasks: [] }]
  };

  assert.deepEqual(roundTripNote(note), note);
  assert.deepEqual(roundTripBoard(board), board);
  assert.deepEqual(roundTripBoard({ ...board, columns: [] }).columns, []);
});

test("a structured list stores and reads back the keys of its entries as written, at every depth", () => {
  const links = [{
    target_id: "note-0",
    link_label: "Previous",
    anchorRange: { start_offset: 1, endOffset: 2 },
    span_groups: [[{ spanStart: 0 }], [{ span_start: 3 }]]
  }];
  const note = { ...noteDocument(), links };
  const doc = collaborationDocumentToLoroDoc(NOTE_PLAN, note);

  assert.deepEqual(doc.getList(NOTE_PLAN.fields.links.storage.container).toArray(), links);
  assert.deepEqual(roundTripNote(note).links, links);
});

test("a structured list entry's key spelled with an upper-case letter is written back as spelled", () => {
  const minutes = { target_id: "note-0", link_label: "Previous", fileName: "minutes.txt", file_name: "minutes-1.txt" };
  const agenda = { target_id: "note-2", link_label: "Next", fileName: "agenda.txt" };
  const replica = noteReplica({ ...noteDocument(), links: [minutes] });
  const read = replica.currentDocument();

  replica.replaceDocument({ ...read, links: [...read.links, agenda] });

  assert.deepEqual(read.links, [minutes]);
  assert.deepEqual(storedLinks(replica.exportUpdateBase64()), [minutes, agenda]);
  assert.deepEqual(noteReplicaFromUpdate(replica.exportUpdateBase64()).currentDocument().links, [minutes, agenda]);
});

test("a structured document keeps nested strings, identity-keyed lists and plain values", () => {
  const outline = {
    heading: "Agenda",
    depth: 2,
    flags: [true, false],
    items: [{ id: "a", text: "First" }, { id: "b", text: "Second", done: true }],
    tabs: [{ uid: "tab-1", label: "One" }],
    plain: [{ label: "no identity" }],
    nested: { caption: "Deep", tags: ["x", "y"] },
    reserved: { "$keyedBy": "id", note: "stored as a value" }
  };

  assert.deepEqual(roundTripNote({ ...noteDocument(), outline }).outline, outline);
});

test("each scalar codec refuses a value of the wrong type", () => {
  const invalid: readonly [string, Partial<Record<keyof NoteDocument, unknown>>][] = [
    ["integer", { priority: 1.5 }],
    ["number", { weight: Number.NaN }],
    ["number", { weight: Number.POSITIVE_INFINITY }],
    ["boolean", { pinned: "yes" }],
    ["string", { title: 7 }]
  ];
  for (const [codec, change] of invalid) {
    assert.throws(
      () => noteReplica({ ...noteDocument(), ...change } as NoteDocument),
      /Collaboration field/,
      codec
    );
  }
});

test("property text requires a text MIME type and a string value", () => {
  for (const abstract of [
    { "$mime": "application/json", value: "{}" },
    { "$mime": "text/plain", value: 3 },
    { value: "no MIME" },
    "bare string"
  ]) {
    assert.throws(
      () => noteReplica({ ...noteDocument(), abstract } as unknown as NoteDocument),
      /property value/,
      JSON.stringify(abstract)
    );
  }
  const plain = { "$mime": "text/plain", value: "Kept." };
  assert.deepEqual(roundTripNote({ ...noteDocument(), abstract: plain }).abstract, plain);
});

test("lists refuse entries of the wrong shape", () => {
  assert.throws(
    () => noteReplica({ ...noteDocument(), tags: ["ok", 3] } as unknown as NoteDocument),
    /string array/
  );
  assert.throws(
    () => noteReplica({ ...noteDocument(), links: ["not an object"] } as unknown as NoteDocument),
    /object array/
  );
});

test("every keyed item needs a unique, non-empty identity", () => {
  const board = boardDocument();
  const anonymous = structuredClone(board);
  anonymous.columns[0]!.column_id = "";
  const duplicated = structuredClone(board);
  duplicated.columns[1]!.column_id = duplicated.columns[0]!.column_id;
  const nestedDuplicate = structuredClone(board);
  nestedDuplicate.columns[0]!.tasks[1]!.id = nestedDuplicate.columns[0]!.tasks[0]!.id;

  assert.throws(() => boardReplica(anonymous), /identity/);
  assert.throws(() => boardReplica(duplicated), /duplicate identity/);
  assert.throws(() => boardReplica(nestedDuplicate), /duplicate identity/);
  assert.throws(
    () => boardReplica({ ...board, columns: "not a list" } as unknown as BoardDocument),
    /must be an array/
  );
});

test("a replica refuses an update from another schema version", () => {
  const replica = noteReplica(noteDocument());
  const update = replica.exportUpdateBase64();

  assert.doesNotThrow(() => requireCollaborationSchemaVersion("Note", NOTE_PLAN, NOTE_PLAN.schemaVersion));
  assert.throws(
    () => requireCollaborationSchemaVersion("Note", NOTE_PLAN, NOTE_PLAN.schemaVersion + 1),
    /schema version/
  );
  assert.throws(
    () => noteReplica(noteDocument()).importVersionedUpdateBase64(NOTE_PLAN.schemaVersion - 1, update),
    /schema version/
  );
  assert.doesNotThrow(
    () => noteReplicaFromUpdate(update).importVersionedUpdateBase64(NOTE_PLAN.schemaVersion, update)
  );
});

test("a replica starts from an accepted update when there is one, and needs content otherwise", () => {
  const update = noteReplica(noteDocument()).exportUpdateBase64();

  assert.deepEqual(collaborationReplicaSource("Note", noteDocument(), update), {
    kind: "update",
    updateBase64: update
  });
  assert.deepEqual(collaborationReplicaSource("Note", noteDocument(), undefined), {
    kind: "document",
    document: noteDocument()
  });
  assert.throws(() => collaborationReplicaSource("Note", undefined, undefined), /initial content/);
});

test("a fork edits under its own peer and its update applies to the parent", () => {
  const parent = boardReplica(boardDocument());
  const base = parent.acceptedFrontierBase64();
  const fork = parent.fork();
  const edited = structuredClone(fork.currentDocument());
  edited.columns[0]!.name = "Backlog";

  fork.replaceDocument(edited);

  assert.deepEqual(parent.currentDocument(), boardDocument());
  assert.equal(parent.coversFrontierBase64(fork.acceptedFrontierBase64()), false);
  assert.equal(parent.importUpdateBase64(fork.exportIncrementalUpdateBase64(base)), true);
  assert.equal(parent.coversFrontierBase64(fork.acceptedFrontierBase64()), true);
  assert.deepEqual(parent.currentDocument(), fork.currentDocument());
});

test("a replica covers its own frontier and importing ops it holds changes nothing", () => {
  const replica = boardReplica(boardDocument());

  assert.equal(replica.coversFrontierBase64(replica.acceptedFrontierBase64()), true);
  assert.equal(replica.importUpdateBase64(replica.exportUpdateBase64()), false);
});

test("rewriting an unchanged document emits no ops", () => {
  const replica = boardReplica(boardDocument());
  const base = replica.acceptedFrontierBase64();

  replica.replaceDocument(replica.currentDocument());

  const peer = boardReplicaFromUpdate(replica.exportUpdateBase64());
  assert.equal(peer.importUpdateBase64(replica.exportIncrementalUpdateBase64(base)), false);
});

test("an incremental update carries the edit, not the document", () => {
  const board = boardDocument();
  for (let index = 0; index < 20; index += 1) {
    board.columns[0]!.tasks.push({
      id: `filler-${index}`,
      title: `Filler ${index}`,
      notes: "Padding the board so one edit is small beside it.",
      labels: ["filler"]
    });
  }
  const replica = boardReplica(board);
  const base = replica.acceptedFrontierBase64();
  const accepted = boardReplicaFromUpdate(replica.exportUpdateBase64());
  const edited = structuredClone(replica.currentDocument());
  edited.columns[1]!.tasks[0]!.title = "Pick a later date";

  replica.replaceDocument(edited);

  const update = replica.exportIncrementalUpdateBase64(base);
  assert.equal(accepted.importUpdateBase64(update), true);
  assert.deepEqual(accepted.currentDocument(), edited);
  assert.ok(update.length < replica.exportUpdateBase64().length / 4);
});

test("adopting a document changes what the replica reports, not what it holds", () => {
  const replica = noteReplica(noteDocument());
  const update = replica.exportUpdateBase64();
  const adopted = { ...noteDocument(), title: "Presented differently" };

  replica.adoptDocument(adopted);

  assert.deepEqual(replica.currentDocument(), adopted);
  assert.equal(replica.exportUpdateBase64(), update);
  assert.deepEqual(noteReplicaFromUpdate(replica.exportUpdateBase64()).currentDocument(), noteDocument());
});

test("exporting past an update's frontier carries later edits to a replica built from that update", () => {
  const accepted = boardReplica(boardDocument());
  const update = accepted.exportUpdateBase64();
  const local = boardReplicaFromUpdate(update);
  const edited = renameTask(local.currentDocument(), "task-2", "Book the hall");
  local.replaceDocument(edited);

  const pending = local.exportIncrementalUpdateBase64(accepted.acceptedFrontierBase64());
  const elsewhere = boardReplicaFromUpdate(update);
  elsewhere.importUpdateBase64(pending);

  assert.equal(local.coversFrontierBase64(accepted.acceptedFrontierBase64()), true);
  assert.deepEqual(elsewhere.currentDocument(), edited);
});

test("a replica is not seeded from an update whose dependencies it lacks", () => {
  const accepted = boardReplica(boardDocument());
  accepted.replaceDocument(renameTask(accepted.currentDocument(), "task-1", "First"));
  const afterFirst = accepted.acceptedFrontierBase64();
  accepted.replaceDocument(renameTask(accepted.currentDocument(), "task-2", "Second"));

  assert.throws(() => boardReplicaFromUpdate(accepted.exportIncrementalUpdateBase64(afterFirst)));
});

test("a replica materialises its document at a frontier it holds and refuses one it does not", () => {
  const replica = boardReplica(boardDocument());
  const earlier = replica.currentDocument();
  const earlierFrontier = replica.acceptedFrontierBase64();
  replica.replaceDocument(renameTask(earlier, "task-1", "Later"));

  assert.deepEqual(replica.documentAt(earlierFrontier), earlier);
  assert.deepEqual(replica.documentAt(replica.acceptedFrontierBase64()), replica.currentDocument());
  assert.notDeepEqual(replica.currentDocument(), earlier);

  const elsewhere = boardReplica(boardDocument());
  elsewhere.replaceDocument(renameTask(elsewhere.currentDocument(), "task-2", "Elsewhere"));
  assert.throws(() => replica.documentAt(elsewhere.acceptedFrontierBase64()));
});

test("an export up to a frontier seeds a replica holding the document as it stood there", () => {
  const replica = boardReplica(boardDocument());
  const earlier = replica.currentDocument();
  const frontier = replica.acceptedFrontierBase64();
  replica.replaceDocument(renameTask(earlier, "task-1", "Later"));

  const seeded = boardReplicaFromUpdate(replica.exportUpdateBase64(frontier));
  assert.deepEqual(seeded.currentDocument(), earlier);
  assert.equal(seeded.acceptedFrontierBase64(), frontier);
  assert.deepEqual(
    boardReplicaFromUpdate(replica.exportUpdateBase64(replica.acceptedFrontierBase64())).currentDocument(),
    replica.currentDocument()
  );
});

test("shallow resync keeps unsent edits when the snapshot is too recent to replay them", () => {
  const authority = collaborationDocumentToLoroDoc(NOTE_PLAN, noteDocument());
  const base = authority.oplogFrontiers();
  const snapshot = (frontiers = authority.oplogFrontiers()) =>
    Buffer.from(authority.export({ mode: "shallow-snapshot", frontiers })).toString("base64");
  const writer = noteReplicaFromUpdate(snapshot());
  const accepted = writer.acceptedFrontierBase64();
  const local = { ...writer.currentDocument(), body: "local " + writer.currentDocument().body };
  writer.replaceDocument(local);
  const unsent = writer.exportIncrementalUpdateBase64(accepted);
  const text = authority.getText(NOTE_PLAN.fields.body.storage.container);
  for (const word of [" remote", " edits", " arrived"]) {
    text.insert(text.length, word);
    authority.commit();
  }

  assert.throws(() => writer.importVersionedUpdateBase64(NOTE_PLAN.schemaVersion, snapshot()),
    (error: unknown) => error instanceof AuthoringResyncRequired && error.frontier === accepted);
  assert.deepEqual(writer.currentDocument(), local);
  assert.equal(writer.exportIncrementalUpdateBase64(accepted), unsent);
  writer.importVersionedUpdateBase64(NOTE_PLAN.schemaVersion, snapshot(base));
  assert.equal(writer.currentDocument().body, local.body + " remote edits arrived");
  assert.deepEqual(noteReplicaFromUpdate(writer.exportUpdateBase64()).currentDocument(), writer.currentDocument());
});

test("a shallow author can read and export a retained edit frontier after typing again", () => {
  const authority = collaborationDocumentToLoroDoc(NOTE_PLAN, noteDocument());
  const snapshot = authority.export({ mode: "shallow-snapshot", frontiers: authority.oplogFrontiers() });
  const writer = noteReplicaFromUpdate(Buffer.from(snapshot).toString("base64"));
  writer.replaceDocument({ ...writer.currentDocument(), body: "first edit" });
  const first = writer.acceptedFrontierBase64();
  writer.replaceDocument({ ...writer.currentDocument(), body: "second edit" });
  assert.equal(writer.documentAt(first).body, "first edit");
  const restored = noteReplicaFromUpdate(writer.exportUpdateBase64(first));
  assert.equal(restored.currentDocument().body, "first edit");
  assert.equal(restored.acceptedFrontierBase64(), first);
  assert.equal(writer.currentDocument().body, "second edit");
});
