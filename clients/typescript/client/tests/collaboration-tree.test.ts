/**
 * Copyright (c) 2026 Scott A Dixon
 *
 * A tree's items: each names its parent, a move takes the items beneath an
 * item with it, and concurrent moves converge on one tree.
 */
import assert from "node:assert/strict";
import test from "node:test";

import {
  outlineDocument,
  outlineItem,
  outlinePlaces,
  type OutlineDocument,
  type OutlineItem
} from "./support/plans.js";
import {
  mergeRewrites,
  outlineReplica,
  outlineReplicaFromUpdate
} from "./support/replicas.js";
import { insert } from "./support/text.js";

type Places = readonly (readonly [string, string?])[];

/** `document` with the item `itemId` beneath `parent`, or a root item. */
function moved(document: OutlineDocument, itemId: string, parent?: string): OutlineDocument {
  return {
    ...document,
    items: document.items.map((item) => {
      if (item.item_id !== itemId) {
        return item;
      }
      const { parent_id: _held, ...rest } = item;
      return parent === undefined ? rest : { ...rest, parent_id: parent };
    })
  };
}

/** `document` without the items `removed` names. */
function without(document: OutlineDocument, removed: readonly string[]): OutlineDocument {
  return { ...document, items: document.items.filter((item) => !removed.includes(item.item_id)) };
}

function itemOf(document: OutlineDocument, itemId: string): OutlineItem {
  const item = document.items.find((candidate) => candidate.item_id === itemId);
  assert.ok(item, `an item ${itemId}`);
  return item;
}

function merge(
  base: OutlineDocument,
  one: (outline: OutlineDocument) => OutlineDocument,
  two: (outline: OutlineDocument) => OutlineDocument
): OutlineDocument {
  const { forward, reverse } = mergeRewrites(outlineReplica(base), [one, two]);
  assert.deepEqual(forward, reverse, "both import orders converge");
  return forward;
}

/**
 * Requires every item of `document` to follow the item it names as its
 * parent, which is the form a tree reads back in and holds no cycle.
 */
function assertParentsFirst(document: OutlineDocument): void {
  const seen = new Set<string>();
  for (const [item, parent] of outlinePlaces(document)) {
    assert.ok(parent === undefined || seen.has(parent), `${item} precedes ${parent}`);
    assert.ok(!seen.has(item), `${item} repeats`);
    seen.add(item);
  }
}

function sorted(places: Places): string[] {
  return places.map(([item, parent]) => `${item}<${parent ?? ""}`).sort();
}

test("a tree reads back each item before the items beneath it", () => {
  const written = outlineDocument([
    ["b1", "b"],
    ["a1", "a"],
    ["a"],
    ["a1x", "a1"],
    ["a2", "a"],
    ["b"]
  ]);

  const replica = outlineReplica(written);

  const expected: Places = [["a"], ["a1", "a"], ["a1x", "a1"], ["a2", "a"], ["b"], ["b1", "b"]];
  const read = replica.currentDocument();
  assert.deepEqual(outlinePlaces(read), expected);
  assert.deepEqual(
    outlinePlaces(outlineReplicaFromUpdate(replica.exportUpdateBase64()).currentDocument()),
    expected
  );
  for (const item of written.items) {
    assert.deepEqual(itemOf(read, item.item_id), item);
  }
});

test("a moved item keeps its identity, its fields and the items beneath it", () => {
  const base = outlineDocument([["a"], ["a1", "a"], ["a1x", "a1"], ["a2", "a"], ["b"], ["b1", "b"]]);
  itemOf(base, "a").done = true;
  const replica = outlineReplica(base);

  const edited = moved(base, "a", "b1");
  replica.replaceDocument(edited);

  const after = replica.currentDocument();
  assert.deepEqual(
    outlinePlaces(after),
    [["b"], ["b1", "b"], ["a", "b1"], ["a1", "a"], ["a1x", "a1"], ["a2", "a"]]
  );
  assert.deepEqual(
    outlineReplicaFromUpdate(replica.exportUpdateBase64()).currentDocument().items,
    after.items
  );
  for (const item of edited.items) {
    assert.deepEqual(itemOf(after, item.item_id), item);
  }
});

test("a concurrent edit to a moved item and to an item beneath it survives the move", () => {
  const edit = (document: OutlineDocument): OutlineDocument => ({
    ...document,
    items: document.items.map((item) =>
      item.item_id === "b" ? item : { ...item, text: `${item.text}, edited` })
  });

  const merged = merge(
    outlineDocument([["a"], ["a1", "a"], ["b"]]),
    (outline) => moved(outline, "a", "b"),
    edit
  );

  assert.deepEqual(outlinePlaces(merged), [["b"], ["a", "b"], ["a1", "a"]]);
  assert.equal(itemOf(merged, "a").text, "Text of a, edited");
  assert.equal(itemOf(merged, "a1").text, "Text of a1, edited");
});

test("concurrent moves of one item beneath different parents converge on one parent", () => {
  const merged = merge(
    outlineDocument([["a"], ["b"], ["c"], ["c1", "c"]]),
    (outline) => moved(outline, "c", "a"),
    (outline) => moved(outline, "c", "b")
  );

  assertParentsFirst(merged);
  assert.equal(merged.items.length, 4);
  assert.ok(["a", "b"].includes(itemOf(merged, "c").parent_id ?? ""), JSON.stringify(merged.items));
  assert.equal(itemOf(merged, "c1").parent_id, "c");
});

test("concurrent moves of two items beneath each other converge without a cycle", () => {
  const base = outlineDocument([["a"], ["a1", "a"], ["b"], ["b1", "b"]]);
  const one = moved(base, "a", "b1");
  const two = moved(base, "b", "a1");

  const merged = merge(base, () => one, () => two);

  assertParentsFirst(merged);
  const held = sorted(outlinePlaces(merged));
  assert.ok(
    [one, two].some((moved) => sorted(outlinePlaces(moved)).join() === held.join()),
    JSON.stringify(merged.items)
  );
  // The merged tree is one a writer can write back.
  outlineReplica(merged);
});

test("concurrent reorderings of different items of one parent both survive", () => {
  const order = (children: readonly string[]): OutlineDocument =>
    outlineDocument([["a"], ...children.map((child) => [child, "a"] as const)]);
  const base = order(["x1", "x2", "x3", "x4", "x5"]);
  const swapped = order(["x1", "x2", "x4", "x3", "x5"]);
  for (const [one, both] of [
    [order(["x5", "x1", "x2", "x3", "x4"]), order(["x5", "x1", "x2", "x4", "x3"])],
    [order(["x2", "x3", "x4", "x5", "x1"]), order(["x2", "x4", "x3", "x5", "x1"])]
  ] as const) {
    const merged = merge(base, () => one, () => swapped);

    assert.deepEqual(outlinePlaces(merged), outlinePlaces(both));
  }
});

test("concurrent additions beneath one parent both survive once", () => {
  const merged = merge(
    outlineDocument([["a"], ["a1", "a"]]),
    (outline) => ({
      ...outline,
      items: [...outline.items, outlineItem("one", "a"), outlineItem("one-child", "one")]
    }),
    (outline) => ({ ...outline, items: [...outline.items, outlineItem("two", "a")] })
  );

  assertParentsFirst(merged);
  assert.deepEqual(
    sorted(outlinePlaces(merged)),
    sorted([["a"], ["a1", "a"], ["one", "a"], ["one-child", "one"], ["two", "a"]])
  );
});

test("removing an item removes the items beneath it that the edit does not move out", () => {
  const base = outlineDocument([["a"], ["a1", "a"], ["a1x", "a1"], ["a2", "a"], ["b"]]);
  const replica = outlineReplica(base);

  replica.replaceDocument(moved(without(base, ["a", "a1", "a2"]), "a1x", "b"));

  const expected: Places = [["b"], ["a1x", "b"]];
  assert.deepEqual(outlinePlaces(replica.currentDocument()), expected);
  assert.deepEqual(
    outlinePlaces(outlineReplicaFromUpdate(replica.exportUpdateBase64()).currentDocument()),
    expected
  );
});

test("an item moved out concurrently survives the removal of its parent", () => {
  const merged = merge(
    outlineDocument([["a"], ["a1", "a"], ["a2", "a"], ["b"]]),
    (outline) => without(outline, ["a", "a1", "a2"]),
    (outline) => moved(outline, "a1", "b")
  );

  assert.deepEqual(outlinePlaces(merged), [["b"], ["a1", "b"]]);
  assert.equal(itemOf(merged, "a1").text, "Text of a1");
});

test("an item added beneath a concurrently removed item is removed with it", () => {
  const merged = merge(
    outlineDocument([["a"], ["b"]]),
    (outline) => without(outline, ["a"]),
    (outline) => ({ ...outline, items: [...outline.items, outlineItem("a1", "a")] })
  );

  assert.deepEqual(outlinePlaces(merged), [["b"]]);
});

test("concurrent additions of one identity read back as one item", () => {
  const base = outlineDocument([["a"]]);
  const added = (child: string) => (outline: OutlineDocument): OutlineDocument => ({
    ...outline,
    items: [...outline.items, outlineItem("x"), outlineItem(child, "x")]
  });
  const seed = outlineReplica(base);
  const frontier = seed.acceptedFrontierBase64();
  const writer = seed.fork();
  for (const add of [added("x-one"), added("x-two")]) {
    const other = seed.fork();
    other.replaceDocument(add(other.currentDocument()));
    writer.importUpdateBase64(other.exportIncrementalUpdateBase64(frontier));
  }

  const merged = merge(base, added("x-one"), added("x-two"));
  assert.deepEqual(writer.currentDocument().items, merged.items);
  assertParentsFirst(merged);
  assert.deepEqual(
    sorted(outlinePlaces(merged)),
    sorted([["a"], ["x"], ["x-one", "x"], ["x-two", "x"]])
  );

  writer.replaceDocument(moved(writer.currentDocument(), "x", "a"));

  const after = writer.currentDocument();
  assert.deepEqual(
    sorted(outlinePlaces(after)),
    sorted([["a"], ["x", "a"], ["x-one", "x"], ["x-two", "x"]])
  );
  assert.deepEqual(
    outlineReplicaFromUpdate(writer.exportUpdateBase64()).currentDocument().items,
    after.items
  );
});

test("a tree with a missing parent or a cycle is refused", () => {
  const base = outlineDocument([["a"], ["a1", "a"], ["b"]]);
  for (const [name, invalid] of [
    ["a missing parent", moved(base, "b", "absent")],
    ["its own parent", moved(base, "b", "b")],
    ["a cycle", moved(base, "a", "a1")]
  ] as const) {
    const replica = outlineReplica(base);
    const before = replica.currentDocument();

    assert.throws(() => replica.replaceDocument(invalid), name);
    assert.deepEqual(replica.currentDocument(), before, name);
    assert.throws(() => outlineReplica(invalid), name);
  }
});

test("a tree item's text binding follows the item through a move and becomes unavailable on removal", () => {
  const seed = outlineReplica(outlineDocument([["a"], ["a1", "a"], ["b"]]));
  const local = seed.fork();
  const remote = seed.fork();
  const text = local.bindText("items.*.text", { item_id: "a1" });
  const availability: boolean[] = [];
  text.subscribe((change) => availability.push(change.available));

  remote.replaceDocument(moved(remote.currentDocument(), "a", "b"));
  local.importUpdateBase64(remote.exportUpdateBase64());
  insert(text, 0, "Still ");

  assert.equal(text.available, true);
  assert.equal(itemOf(local.currentDocument(), "a1").text, "Still Text of a1");
  assert.equal(itemOf(local.currentDocument(), "a1").parent_id, "a");

  remote.importUpdateBase64(local.exportUpdateBase64());
  remote.replaceDocument(without(remote.currentDocument(), ["a", "a1"]));
  local.importUpdateBase64(remote.exportUpdateBase64());

  assert.equal(text.available, false);
  assert.equal(availability.at(-1), false);
  assert.throws(() => insert(text, 0, "too late"), /no longer available/);
  assert.throws(() => local.bindText("items.*.text", { item_id: "absent" }), /missing record/);
});
