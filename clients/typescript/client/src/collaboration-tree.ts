/**
 * Copyright (c) 2026 Scott A Dixon
 *
 * A tree's items, read from and written to a movable tree container.
 *
 * Each node of the container holds one item's identity. An item is the node
 * that holds its identity. Where two writers each created a node for one
 * identity, the item is the first of those nodes, an ancestor before its
 * descendants and siblings in their order, and the item's children are the
 * items whose nodes are children of that node, followed by those of each
 * other node that holds the identity, in the same order.
 */
import type { LoroTree, TreeID } from "loro-crdt";

/** The key of a node's metadata that holds its item's identity. */
const IDENTITY_KEY = "id";

/** An item's identity and the identity of its parent, or none for a root item. */
export interface TreePlace {
  readonly identity: string;
  readonly parent: string | undefined;
}

/** A node as the container's JSON form gives it. */
interface TreeNode {
  readonly id: TreeID;
  readonly meta: Readonly<Record<string, unknown>>;
  readonly children: readonly TreeNode[];
}

/** The items a tree container holds, by identity. */
interface TreeItems {
  /** The node that is each item. */
  readonly node: Map<string, TreeID>;
  /**
   * Every node that holds an identity, with the identity: an ancestor before
   * its descendants and siblings in their order.
   */
  readonly walk: { readonly node: TreeID; readonly identity: string }[];
  /** Every node that holds each item's identity, the item's own first. */
  readonly nodes: Map<string, TreeID[]>;
  /** The node each item's node is a child of, or none for a root node. */
  readonly holder: Map<string, TreeID | undefined>;
  /**
   * The items whose nodes are children of each node, and of no node for the
   * root nodes, in order.
   */
  readonly held: Map<TreeID | undefined, string[]>;
}

function readItems(tree: LoroTree): TreeItems {
  const items: TreeItems = {
    node: new Map(),
    walk: [],
    nodes: new Map(),
    holder: new Map(),
    held: new Map()
  };
  const pending: { readonly node: TreeNode; readonly holder: TreeID | undefined }[] = [];
  const push = (nodes: readonly TreeNode[], holder: TreeID | undefined): void => {
    for (let index = nodes.length - 1; index >= 0; index -= 1) {
      pending.push({ node: nodes[index]!, holder });
    }
  };
  push(tree.toJSON() as readonly TreeNode[], undefined);
  for (let next = pending.pop(); next !== undefined; next = pending.pop()) {
    const { node, holder } = next;
    const identity = node.meta[IDENTITY_KEY];
    // A node that holds no identity is no item, and neither is any node
    // beneath it.
    if (typeof identity !== "string" || identity.length === 0) {
      continue;
    }
    push(node.children, node.id);
    if (!items.node.has(identity)) {
      items.node.set(identity, node.id);
      items.holder.set(identity, holder);
      entry(items.held, holder).push(identity);
    }
    entry(items.nodes, identity).push(node.id);
    items.walk.push({ node: node.id, identity });
  }
  return items;
}

function entry<K, V>(map: Map<K, V[]>, key: K): V[] {
  let values = map.get(key);
  if (values === undefined) {
    values = [];
    map.set(key, values);
  }
  return values;
}

/**
 * The items of `tree`: an item before the items beneath it, and the children
 * of one item in their order.
 */
export function readTreePlaces(tree: LoroTree): TreePlace[] {
  const items = readItems(tree);
  const children = (parent: string | undefined): TreePlace[] =>
    (parent === undefined ? [undefined] : items.nodes.get(parent) ?? [])
      .flatMap((node) => items.held.get(node) ?? [])
      .map((identity) => ({ identity, parent }));
  const places: TreePlace[] = [];
  const pending = children(undefined).reverse();
  for (let place = pending.pop(); place !== undefined; place = pending.pop()) {
    pending.push(...children(place.identity).reverse());
    places.push(place);
  }
  return places;
}

/**
 * Rewrites `tree` to hold the items of `desired`, each beneath the parent it
 * names and the children of one parent in the order `desired` lists them.
 * The caller has checked that every parent `desired` names is an item of it
 * and that no item is its own ancestor.
 *
 * An item whose node is a child of its parent's node, and that keeps its
 * place among the siblings it keeps, is left alone; any other item is created
 * or moved once, with the items beneath it; and every node of an item
 * `desired` leaves out is deleted. A concurrent writer's change to an item
 * this write leaves alone survives the merge.
 */
export function writeTreePlaces(tree: LoroTree, desired: readonly TreePlace[]): void {
  const items = readItems(tree);
  const wanted = new Map<string | undefined, string[]>();
  for (const { identity, parent } of desired) {
    entry(wanted, parent).push(identity);
  }
  const nodeOf = (identity: string): TreeID => {
    const node = items.node.get(identity);
    if (node === undefined) {
      throw new Error(`Tree item ${identity} has no node.`);
    }
    return node;
  };
  const handle = (node: TreeID) => {
    const found = tree.getNodeByID(node);
    if (found === undefined) {
      throw new Error(`Tree node ${node} is not in its container.`);
    }
    return found;
  };

  // A parent before its children. Every item above the parent is then a
  // child of its own parent's node, so the parent's node is beneath no node
  // of an item that is still to move beneath it.
  const parents: (string | undefined)[] = [undefined];
  for (let next = 0; next < parents.length; next += 1) {
    const parent = parents[next];
    const children = wanted.get(parent);
    if (children === undefined) {
      continue;
    }
    parents.push(...children);

    const holder = parent === undefined ? undefined : nodeOf(parent);
    const held = entry(items.held, holder);
    const kept = keptInOrder(held, children);
    let previous: string | undefined;
    for (const identity of children) {
      if (!kept.has(identity)) {
        const first = previous === undefined
          ? held.find((sibling) => sibling !== identity)
          : undefined;
        const existing = items.node.get(identity);
        if (existing !== undefined) {
          if (previous !== undefined) {
            handle(existing).moveAfter(handle(nodeOf(previous)));
          } else if (first !== undefined) {
            handle(existing).moveBefore(handle(nodeOf(first)));
          } else {
            tree.move(existing, holder);
          }
        } else {
          const anchor = previous ?? first;
          const beside = anchor === undefined ? undefined : handle(nodeOf(anchor)).index();
          const created = beside === undefined
            ? tree.createNode(holder)
            : tree.createNode(holder, previous === undefined ? beside : beside + 1);
          created.data.set(IDENTITY_KEY, identity);
          items.node.set(identity, created.id);
        }
        // Record that the item's node follows the node of `previous` among
        // the children of `holder`, or is the first of them.
        const from = items.held.get(items.holder.get(identity));
        if (existing !== undefined && from !== undefined) {
          from.splice(from.indexOf(identity), 1);
        }
        held.splice(previous === undefined ? 0 : held.indexOf(previous) + 1, 0, identity);
        items.holder.set(identity, holder);
      }
      previous = identity;
    }
  }

  const remaining = new Set(desired.map(({ identity }) => identity));
  for (const { node, identity } of items.walk) {
    // A node beneath one this loop has deleted is deleted with it.
    if (!remaining.has(identity) && !tree.isNodeDeleted(node)) {
      tree.delete(node);
    }
  }
}

/**
 * The largest set of the identities in both `current` and `wanted` that are
 * in the same order in each.
 */
function keptInOrder(current: readonly string[], wanted: readonly string[]): Set<string> {
  const position = new Map(current.map((identity, index) => [identity, index]));
  // `wanted`, as the positions its identities hold in `current`. The kept set
  // is a longest increasing run of them.
  const held = wanted.flatMap((identity) => {
    const place = position.get(identity);
    return place === undefined ? [] : [{ place, identity }];
  });
  // `ends[length - 1]` is the index into `held` that ends the increasing run
  // of `length` with the smallest position, and `before[index]` the index
  // that precedes `index` in the run it ends.
  const ends: number[] = [];
  const before: (number | undefined)[] = [];
  held.forEach(({ place }, index) => {
    let length = 0;
    let high = ends.length;
    while (length < high) {
      const middle = (length + high) >> 1;
      if (held[ends[middle]!]!.place < place) {
        length = middle + 1;
      } else {
        high = middle;
      }
    }
    before.push(length === 0 ? undefined : ends[length - 1]);
    ends[length] = index;
  });
  const kept = new Set<string>();
  for (let end = ends.at(-1); end !== undefined; end = before[end]) {
    kept.add(held[end]!.identity);
  }
  return kept;
}
