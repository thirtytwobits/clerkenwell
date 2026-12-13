/** Document watch records over WebSocket and text frames, and the reversal of the changes they name. */
import type { CollaborationWriterKind } from "./plans.js";

export interface ChangeCursor {
  readonly store: string;
  readonly entity: string;
  readonly resource_id: string;
  readonly incarnation: string;
  readonly generation: number;
}

export type ChangeSegment = { field: string } | { index: number } | { item: string };
export type ChangeDelta = { path: readonly ChangeSegment[] } & (
  | { op: "set"; value: unknown }
  | { op: "remove" }
  | { op: "text"; start: number; delete: number; insert: string }
  | { op: "splice"; length: number; start: number; delete: number; insert: readonly unknown[] }
  /**
   * Adds the item the path names. `index` is the item's place in its keyed
   * sequence or, in a tree, among the items of the parent `value` names.
   */
  | { op: "insert_item"; index: number; value: unknown }
  /**
   * Moves the item the path names. `index` is the item's place in its keyed
   * sequence or, in a tree, among the items of its parent, which an earlier
   * edit of the item's parent member names when the move is beneath another
   * parent.
   */
  | { op: "move_item"; index: number }
);

export interface DocumentChange {
  readonly specversion: "1.0";
  readonly id: string;
  readonly source: string;
  readonly type: "clerkenwell.document.committed" | "clerkenwell.document.deleted" | "clerkenwell.document.baseline";
  readonly subject: string;
  readonly time: string;
  readonly datacontenttype: "application/json";
  readonly generation: number;
  readonly actorid: string;
  readonly actorkind: CollaborationWriterKind;
  readonly intent?: string;
  readonly proposalstate?: string;
  readonly traceparent?: string;
  readonly data: {
    readonly accepted_by?: { readonly id: string; readonly kind: CollaborationWriterKind };
    entity: string; resource_id: string; incarnation: string; sequence: number;
    etag_before: string | null; etag_after: string | null;
    frontier_before: string | null; frontier_after: string | null; operation_id: string | null;
    diff: readonly ChangeDelta[];
  };
}

export function changeCursor(change: DocumentChange): ChangeCursor {
  const { entity, resource_id, incarnation } = change.data;
  return { store: change.source, entity, resource_id, incarnation, generation: change.generation };
}

export interface DocumentWatchRequest {
  entity: string;
  id: string;
  store?: Record<string, string>;
  after?: ChangeCursor;
}

export type DocumentWatchUpdate =
  | { kind: "record"; subscription_id: number; event: DocumentChange }
  | { kind: "end"; subscription_id: number }
  | { kind: "error"; subscription_id: number; message: string; details: unknown };

/** A journalled change, and the parameters that choose the store keeping its document. */
export interface DocumentRevertTarget {
  change: ChangeCursor;
  store?: Record<string, string>;
}

export interface DocumentRevertRequest {
  /** The changes to reverse, in the order they were made. */
  changes: readonly DocumentRevertTarget[];
  /** Names the request: a retry under it is answered with the changes the first was journalled as. */
  operation_id: string;
  /** Why the changes are reversed. */
  intent?: string;
}

/** What became of one change a reversal names. */
export type DocumentReversal =
  /** The store journalled the reversal of `change` as the change `by`. */
  | { readonly outcome: "reversed"; readonly change: ChangeCursor; readonly by: ChangeCursor }
  /** The document already stood as the reversal of `change` leaves it. */
  | { readonly outcome: "unchanged"; readonly change: ChangeCursor }
  | { readonly outcome: "refused"; readonly change: ChangeCursor; readonly code: string; readonly message: string; readonly details?: unknown };

/** What became of each change a reversal names, in the order it names them. */
export interface DocumentReversals {
  readonly reversals: readonly DocumentReversal[];
}

/** A document to create, and the parameters that choose the store that keeps it. */
export interface DocumentCreateRequest {
  entity: string;
  /** The id the document is kept under. */
  id: string;
  store?: Record<string, string>;
  /** Names the creation: a retry under it is answered as a duplicate. */
  operation_id: string;
  /** The document as its first version holds it. */
  document: unknown;
  /** Why the document is made. */
  intent?: string;
}

/** A document to delete, and the parameters that choose the store keeping it. */
export interface DocumentDeleteRequest {
  entity: string;
  id: string;
  store?: Record<string, string>;
  /** Names the deletion: a retry under it is answered as a duplicate. */
  operation_id: string;
  /** Why the document is deleted. */
  intent?: string;
}

/** The change a creation or a deletion journalled. */
export interface DocumentChanged {
  /** The change the store journalled, as a reversal names it. */
  readonly change?: ChangeCursor;
  /** Whether the request was a retry of one the store already made. */
  readonly duplicate: boolean;
}
