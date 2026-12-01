/**
 * Copyright (c) 2026 Scott A Dixon
 *
 * Replica views: a text field edited away from its replica, such as on another
 * thread, trading operations with it over an asynchronous link.
 */
import assert from "node:assert/strict";
import test from "node:test";
import { LoroDoc } from "loro-crdt";
import { peerBlock } from "./support/peers.js";

import type { TextBindingChange } from "@clerkenwell/client";
import { CollaborationTextView } from "@clerkenwell/client/replica";

import { boardDocument, NOTE_PLAN, noteDocument } from "./support/plans.js";
import { BOARD_DRAFTS, noteReplica, noteReplicaFromUpdate, type NoteReplica } from "./support/replicas.js";
import { insert, replaceAll } from "./support/text.js";

/** A view whose messages to and from its replica wait until they are pumped. */
interface LinkedView {
  view: CollaborationTextView;
  /** Deliver every queued message, in order, until none remain. */
  pump: () => Promise<void>;
  detach: () => void;
  delivered: { toReplica: number; toView: number };
}

function link(replica: NoteReplica, fieldPath: "body" | "summary" = "body"): LinkedView {
  const toReplica: Uint8Array[] = [];
  const toView: Uint8Array[] = [];
  const delivered = { toReplica: 0, toView: 0 };
  const attached = replica.attachView((update) => toView.push(update));
  const view = new CollaborationTextView({
    entityName: "Note",
    plan: NOTE_PLAN,
    fieldPath,
    snapshot: attached.snapshot,
    peer: attached.peer,
    publish: (update) => toReplica.push(update)
  });
  return {
    view,
    delivered,
    detach: () => attached.detach(),
    pump: async () => {
      // A view publishes its edits once the input transaction has finished.
      await Promise.resolve();
      while (toReplica.length > 0 || toView.length > 0) {
        const update = toReplica.shift();
        if (update !== undefined) {
          attached.receive(update);
          delivered.toReplica += 1;
        }
        const back = toView.shift();
        if (back !== undefined) {
          view.receive(back);
          delivered.toView += 1;
        }
        await Promise.resolve();
      }
    }
  };
}

test("a view starts from its replica's text and its edits reach the replica", async () => {
  const replica = noteReplica(noteDocument());
  const linked = link(replica);
  assert.equal(linked.view.binding.read(), noteDocument().body);

  insert(linked.view.binding, 0, "Minuted: ");
  await linked.pump();

  assert.equal(replica.currentDocument().body, linked.view.binding.read());
  linked.view.dispose();
});

test("a view's edits reach the replica's bindings and its other views, but never come back", async () => {
  const replica = noteReplica(noteDocument());
  const binding = replica.bindText("body");
  const author = link(replica);
  const reader = link(replica);

  insert(author.view.binding, 0, "Draft ");
  await author.pump();
  await reader.pump();

  assert.equal(binding.read(), author.view.binding.read());
  assert.equal(reader.view.binding.read(), author.view.binding.read());
  assert.equal(author.delivered.toView, 0);
  author.view.dispose();
  reader.view.dispose();
  replica.disposeTextBindings();
});

test("operations the replica takes reach a view as remote ranges", async () => {
  const replica = noteReplica(noteDocument());
  const peer = replica.fork();
  const linked = link(replica);
  const changes: TextBindingChange[] = [];
  linked.view.binding.subscribe((change) => changes.push(change));
  const frontier = replica.acceptedFrontierBase64();

  insert(peer.bindText("body"), 0, "Elsewhere: ");
  replica.importUpdateBase64(peer.exportIncrementalUpdateBase64(frontier));
  await linked.pump();

  assert.equal(linked.view.binding.read(), replica.currentDocument().body);
  assert.deepEqual(changes.map((change) => change.origin), ["remote"]);
  assert.deepEqual(changes[0]?.changes, [{ from: 0, to: 0, insert: "Elsewhere: " }]);
  linked.view.dispose();
  peer.disposeTextBindings();
});

test("a whole-document write reaches a view", async () => {
  const replica = noteReplica(noteDocument());
  const linked = link(replica);
  const rewritten = "Rewritten from the document.";

  replica.replaceDocument({ ...replica.currentDocument(), body: rewritten });
  await linked.pump();

  assert.equal(linked.view.binding.read(), rewritten);
  linked.view.dispose();
});

test("concurrent edits in a view and its replica converge", async () => {
  const replica = noteReplica(noteDocument());
  const peer = replica.fork();
  const linked = link(replica);
  const frontier = replica.acceptedFrontierBase64();

  insert(linked.view.binding, 0, "View. ");
  insert(peer.bindText("body"), peer.currentDocument().body.length, " Peer.");
  replica.importUpdateBase64(peer.exportIncrementalUpdateBase64(frontier));
  await linked.pump();

  const text = linked.view.binding.read();
  assert.equal(replica.currentDocument().body, text);
  assert.ok(text.startsWith("View. ") && text.endsWith(" Peer."));
  linked.view.dispose();
  peer.disposeTextBindings();
});

test("a view's frontier is one its replica holds, once received, at the text the view showed", async () => {
  const replica = noteReplica(noteDocument());
  const linked = link(replica);

  insert(linked.view.binding, 0, "Captured. ");
  const text = linked.view.binding.read();
  const frontier = linked.view.frontierBase64();
  insert(linked.view.binding, text.length, "Typed after capture.");
  await linked.pump();

  assert.ok(replica.coversFrontierBase64(frontier));
  assert.equal(replica.documentAt(frontier).body, text);
  assert.notEqual(linked.view.frontierBase64(), frontier);
  linked.view.dispose();
});

test("a composing view takes the replica's operations once its composition ends", async () => {
  const replica = noteReplica(noteDocument());
  const peer = replica.fork();
  const linked = link(replica);
  const frontier = replica.acceptedFrontierBase64();
  const before = linked.view.binding.read();

  const release = linked.view.binding.beginComposition();
  insert(peer.bindText("body"), 0, "Remote. ");
  replica.importUpdateBase64(peer.exportIncrementalUpdateBase64(frontier));
  await linked.pump();
  assert.equal(linked.view.binding.read(), before);

  release();
  assert.equal(linked.view.binding.read(), replica.currentDocument().body);
  linked.view.dispose();
  peer.disposeTextBindings();
});

test("a view's undo takes back only its own edits", async () => {
  const replica = noteReplica({ ...noteDocument(), body: "" });
  const peer = replica.fork();
  const linked = link(replica);
  const frontier = replica.acceptedFrontierBase64();

  insert(linked.view.binding, 0, "Mine.");
  await linked.pump();
  insert(peer.bindText("body"), 0, "Theirs. ");
  replica.importUpdateBase64(peer.exportIncrementalUpdateBase64(frontier));
  await linked.pump();
  const end = linked.view.binding.read().length;
  linked.view.binding.undo({ anchor: end, head: end });
  await linked.pump();

  assert.equal(linked.view.binding.read(), "Theirs. ");
  assert.equal(replica.currentDocument().body, "Theirs. ");
  linked.view.dispose();
  peer.disposeTextBindings();
});

test("a view edits one field and follows every other field it holds", async () => {
  const replica = noteReplica(noteDocument());
  const summary = link(replica, "summary");
  const body = link(replica, "body");

  replaceAll(body.view.binding, "Body from its own view.");
  await body.pump();
  await summary.pump();

  assert.equal(replica.currentDocument().body, "Body from its own view.");
  assert.equal(summary.view.binding.read(), noteDocument().summary);
  insert(summary.view.binding, 0, "Short: ");
  await summary.pump();
  assert.equal(replica.currentDocument().summary, summary.view.binding.read());
  summary.view.dispose();
  body.view.dispose();
});

test("a detached view receives nothing more from its replica", async () => {
  const replica = noteReplica(noteDocument());
  const linked = link(replica);
  linked.detach();

  replica.replaceDocument({ ...replica.currentDocument(), body: "After detaching." });
  await linked.pump();

  assert.equal(linked.delivered.toView, 0);
  assert.equal(linked.view.binding.read(), noteDocument().body);
  linked.view.dispose();
});

test("a replica takes nothing from a view that sends only what it holds", async () => {
  const replica = noteReplica(noteDocument());
  const attached = replica.attachView(() => undefined);

  assert.equal(attached.receive(attached.snapshot), false);
  attached.detach();
});

test("a replica built from another's snapshot and linked both ways keeps in step with it", async () => {
  const origin = BOARD_DRAFTS.fromDocument(boardDocument(), peerBlock());
  const toMirror: Uint8Array[] = [];
  const toOrigin: Uint8Array[] = [];
  const fromOrigin = origin.attachView((update) => toMirror.push(update));
  const mirror = BOARD_DRAFTS.fromSnapshot(fromOrigin.snapshot, peerBlock());
  const fromMirror = mirror.attachView((update) => toOrigin.push(update));
  const pump = async () => {
    await Promise.resolve();
    while (toMirror.length > 0 || toOrigin.length > 0) {
      const down = toMirror.shift();
      if (down !== undefined) fromMirror.receive(down);
      const up = toOrigin.shift();
      if (up !== undefined) fromOrigin.receive(up);
      await Promise.resolve();
    }
  };
  const identities = { column_id: "todo", task_id: "task-1" };

  assert.deepEqual(mirror.currentDraft(), origin.currentDraft());
  const renamed = structuredClone(mirror.currentDraft());
  renamed.title = "Renamed on the mirror";
  mirror.replaceDraft(renamed);
  insert(mirror.bindText("columns.*.tasks.*.notes", identities), 0, "Mirror notes. ");
  insert(origin.bindText("columns.*.tasks.*.notes", identities), 0, "Origin notes. ");
  await pump();

  assert.deepEqual(mirror.currentDraft(), origin.currentDraft());
  assert.equal(origin.currentDraft().title, "Renamed on the mirror");
  const notes = origin.currentDraft().columns[0]?.tasks[0]?.notes ?? "";
  assert.ok(notes.includes("Mirror notes. ") && notes.includes("Origin notes. "));
  assert.equal(mirror.acceptedFrontierBase64(), origin.acceptedFrontierBase64());
  mirror.dispose();
  origin.dispose();
});

for (const attached of [false, true]) {
  test(`a replacement resync retains captured frontiers and undo selections in ${attached ? "an attached view" : "a binding"}`, async () => {
    const authority = new LoroDoc();
    authority.import(Buffer.from(noteReplica({ ...noteDocument(), body: "base" }).exportUpdateBase64(), "base64"));
    const older = authority.fork();
    const container = NOTE_PLAN.fields.body.storage.container;
    authority.getText(container).insert(4, "!");
    authority.commit();
    const base = authority.oplogFrontiers();
    const snapshot = () => Buffer.from(authority.export({ mode: "shallow-snapshot", frontiers: base })).toString("base64");
    const writer = noteReplicaFromUpdate(snapshot());
    const linked = attached ? link(writer) : undefined;
    const field = linked?.view.binding ?? writer.bindText("body");
    insert(field, 1, " mine ", "offline");
    await linked?.pump();
    const captured = writer.acceptedFrontierBase64();
    const capturedText = field.read();
    older.getText(container).insert(0, "remote ");
    authority.import(older.export({ mode: "update" }));
    writer.importVersionedUpdateBase64(NOTE_PLAN.schemaVersion, snapshot());
    await linked?.pump();
    assert.equal(field.read(), "remote " + capturedText);
    assert.equal(writer.documentAt(captured).body, capturedText);
    const historical = noteReplicaFromUpdate(writer.exportUpdateBase64(captured));
    assert.equal(historical.acceptedFrontierBase64(), captured);
    assert.equal(historical.currentDocument().body, capturedText);

    const caret = (at: number) => ({ anchor: at, head: at, affinity: 1 as const });
    assert.deepEqual(field.undo(caret(field.read().length)), caret("remote b".length));
    await linked?.pump();
    assert.equal(writer.currentDocument().body, "remote base!");
    assert.deepEqual(field.redo(caret(0)), caret(("remote " + capturedText).length));
    await linked?.pump();
    assert.equal(writer.currentDocument().body, "remote " + capturedText);
    linked?.detach();
  });
}
