/**
 * Copyright (c) 2026 Scott A Dixon
 *
 * Hand-written plans for a note and a task board, shaped as a generator emits
 * them, with the documents they describe.
 */
import type { BlobRef, CollaborationEntityPlan } from "@clerkenwell/client";

/** One field of every storage kind and scalar codec a root-level document can hold. */
export const NOTE_PLAN = {
  schemaVersion: 2,
  authoringState: { projection: "notes.authoringState", importMutation: "note.importUpdate" },
  rootContainer: "note",
  fields: {
    note_id: {
      path: "note_id",
      storage: { kind: "scalar", container: "note", key: "note_id" },
      value: { codec: "string" },
      required: true,
      requiredInParent: true,
      conflict: "immutable"
    },
    title: {
      path: "title",
      storage: { kind: "scalar", container: "note", key: "title" },
      value: { codec: "string" },
      required: true,
      requiredInParent: true,
      conflict: "explicit"
    },
    pinned: {
      path: "pinned",
      storage: { kind: "scalar", container: "note", key: "pinned" },
      value: { codec: "boolean" },
      required: true,
      requiredInParent: true,
      conflict: "explicit"
    },
    priority: {
      path: "priority",
      storage: { kind: "scalar", container: "note", key: "priority" },
      value: { codec: "integer" },
      required: true,
      requiredInParent: true,
      conflict: "explicit"
    },
    weight: {
      path: "weight",
      storage: { kind: "scalar", container: "note", key: "weight" },
      value: { codec: "number" },
      required: true,
      requiredInParent: true,
      conflict: "lastWriterWins"
    },
    rating: {
      path: "rating",
      storage: { kind: "scalar", container: "note", key: "rating" },
      value: { codec: "optionalNumber" },
      required: false,
      requiredInParent: false,
      conflict: "explicit"
    },
    subtitle: {
      path: "subtitle",
      storage: { kind: "scalar", container: "note", key: "subtitle" },
      value: { codec: "optionalString" },
      required: false,
      requiredInParent: false,
      conflict: "explicit"
    },
    cover: {
      path: "cover",
      storage: { kind: "scalar", container: "note", key: "cover" },
      value: { codec: "blobRef" },
      required: false,
      requiredInParent: false,
      conflict: "lastWriterWins"
    },
    "style.font_family": {
      path: "style.font_family",
      storage: { kind: "scalar", container: "note", key: "style.font_family" },
      value: { codec: "string" },
      required: true,
      requiredInParent: true,
      conflict: "explicit"
    },
    "style.accent_colour": {
      path: "style.accent_colour",
      storage: { kind: "scalar", container: "note", key: "style.accent_colour" },
      value: { codec: "optionalString" },
      required: false,
      requiredInParent: false,
      conflict: "explicit"
    },
    body: {
      path: "body",
      storage: { kind: "text", container: "body" },
      value: { codec: "string" },
      required: true,
      requiredInParent: true,
      conflict: "merge"
    },
    summary: {
      path: "summary",
      storage: { kind: "text", container: "summary" },
      value: { codec: "optionalString" },
      required: false,
      requiredInParent: false,
      conflict: "merge"
    },
    abstract: {
      path: "abstract",
      storage: {
        kind: "text",
        container: "abstract",
        metadataContainer: "note",
        metadataKey: "abstract.$mime"
      },
      value: { codec: "propertyText" },
      required: true,
      requiredInParent: true,
      conflict: "merge"
    },
    tags: {
      path: "tags",
      storage: { kind: "orderedList", container: "tags" },
      value: { codec: "stringList" },
      required: true,
      requiredInParent: true,
      conflict: "merge"
    },
    links: {
      path: "links",
      storage: { kind: "structuredList", container: "links" },
      value: { codec: "structuredJson", schema: { $ref: "#/$defs/NoteLink" } },
      required: true,
      requiredInParent: true,
      conflict: "merge"
    },
    attributes: {
      path: "attributes",
      storage: { kind: "structuredMap", container: "attributes" },
      value: { codec: "structuredJson" },
      required: false,
      requiredInParent: false,
      conflict: "merge"
    },
    outline: {
      path: "outline",
      storage: { kind: "structuredDocument", container: "outline" },
      value: { codec: "structuredJson" },
      required: false,
      requiredInParent: false,
      conflict: "merge"
    },
    author: {
      path: "author",
      storage: { kind: "scalar", container: "note", key: "author" },
      value: { codec: "string" },
      required: false,
      requiredInParent: false,
      conflict: "explicit"
    },
    footnote: {
      path: "footnote",
      storage: { kind: "text", container: "footnote" },
      value: { codec: "string" },
      required: false,
      requiredInParent: false,
      conflict: "merge"
    },
    caption: {
      path: "caption",
      storage: {
        kind: "text",
        container: "caption",
        metadataContainer: "note",
        metadataKey: "caption.$mime"
      },
      value: { codec: "propertyText" },
      required: false,
      requiredInParent: false,
      conflict: "merge"
    },
    aliases: {
      path: "aliases",
      storage: { kind: "orderedList", container: "aliases" },
      value: { codec: "stringList" },
      required: false,
      requiredInParent: false,
      conflict: "merge"
    },
    references: {
      path: "references",
      storage: { kind: "structuredList", container: "references" },
      value: { codec: "structuredJson", schema: { $ref: "#/$defs/NoteLink" } },
      required: false,
      requiredInParent: false,
      conflict: "merge"
    },
    etag: {
      path: "etag",
      storage: { kind: "derivedRevision" },
      value: { codec: "string" },
      required: true,
      requiredInParent: true,
      conflict: "immutable"
    }
  }
} as const satisfies CollaborationEntityPlan<"notes.authoringState", "note.importUpdate">;

export interface NoteLink {
  target_id: string;
  link_label: string;
}

export interface NoteDocument {
  note_id: string;
  title: string;
  pinned: boolean;
  priority: number;
  weight: number;
  rating?: number;
  subtitle?: string;
  cover?: BlobRef;
  style: { font_family: string; accent_colour?: string };
  body: string;
  summary?: string;
  abstract: { "$mime": string; value: string };
  tags: string[];
  links: NoteLink[];
  attributes?: Record<string, unknown>;
  outline?: Record<string, unknown>;
  author?: string;
  footnote?: string;
  caption?: { "$mime": string; value: string };
  aliases?: string[];
  references?: NoteLink[];
  etag?: string;
}

export function noteDocument(): NoteDocument {
  return {
    note_id: "note-1",
    title: "Minutes",
    pinned: true,
    priority: 3,
    weight: 0.75,
    rating: 4.5,
    subtitle: "Weekly",
    cover: `picture/${"a".repeat(64)}`,
    style: { font_family: "Serif", accent_colour: "teal" },
    body: "Agreed to move the stand-up. 🦊 Everyone nodded.",
    summary: "Stand-up moves.",
    abstract: { "$mime": "text/markdown", value: "# Minutes\nShort." },
    tags: ["meeting", "weekly"],
    links: [{ target_id: "note-0", link_label: "Previous" }],
    attributes: { owner: "iris", reviewed: false, counts: { open: 2 } },
    outline: {
      heading: "Agenda",
      items: [{ id: "item-1", text: "Stand-up" }, { id: "item-2", text: "Retro" }]
    },
    author: "Iris",
    footnote: "Minuted by Iris.",
    caption: { "$mime": "text/plain", value: "Friday's minutes" },
    aliases: ["stand-up notes"],
    references: [{ target_id: "note-9", link_label: "Background" }]
  };
}

/**
 * Nested keyed sequences: columns keyed by `column_id`, and inside each a
 * task sequence keyed by `id` under its own identity variable.
 */
export const BOARD_PLAN = {
  schemaVersion: 1,
  authoringState: { projection: "boards.authoringState", importMutation: "board.importUpdate" },
  rootContainer: "board",
  fields: {
    board_id: {
      path: "board_id",
      storage: { kind: "scalar", container: "board", key: "board_id" },
      value: { codec: "string" },
      required: true,
      requiredInParent: true,
      conflict: "immutable"
    },
    title: {
      path: "title",
      storage: { kind: "scalar", container: "board", key: "title" },
      value: { codec: "string" },
      required: true,
      requiredInParent: true,
      conflict: "explicit"
    },
    description: {
      path: "description",
      storage: { kind: "text", container: "board.description" },
      value: { codec: "optionalString" },
      required: false,
      requiredInParent: false,
      conflict: "merge"
    },
    columns: {
      path: "columns",
      storage: {
        kind: "keyedSequence",
        identityPath: "column_id",
        orderContainer: "board.column_order",
        itemContainerTemplate: "board.column.{column_id}"
      },
      value: { codec: "keyedSequence" },
      required: true,
      requiredInParent: true,
      conflict: "merge"
    },
    "columns.*.column_id": {
      path: "columns.*.column_id",
      storage: { kind: "derivedIdentity", identityPath: "column_id" },
      value: { codec: "identity" },
      required: true,
      requiredInParent: true,
      conflict: "immutable"
    },
    "columns.*.name": {
      path: "columns.*.name",
      storage: { kind: "scalar", containerTemplate: "board.column.{column_id}", key: "name" },
      value: { codec: "string" },
      required: true,
      requiredInParent: true,
      conflict: "explicit"
    },
    "columns.*.brief": {
      path: "columns.*.brief",
      storage: { kind: "text", containerTemplate: "board.column.{column_id}.brief" },
      value: { codec: "string" },
      required: true,
      requiredInParent: true,
      conflict: "merge"
    },
    "columns.*.tasks": {
      path: "columns.*.tasks",
      storage: {
        kind: "keyedSequence",
        identityPath: "id",
        identityVariable: "task_id",
        orderContainer: "board.column.{column_id}.task_order",
        itemContainerTemplate: "board.column.{column_id}.task.{task_id}"
      },
      value: { codec: "keyedSequence" },
      required: true,
      requiredInParent: true,
      conflict: "merge"
    },
    "columns.*.tasks.*.id": {
      path: "columns.*.tasks.*.id",
      storage: { kind: "derivedIdentity", identityPath: "id", identityVariable: "task_id" },
      value: { codec: "identity" },
      required: true,
      requiredInParent: true,
      conflict: "immutable"
    },
    "columns.*.tasks.*.title": {
      path: "columns.*.tasks.*.title",
      storage: {
        kind: "scalar",
        containerTemplate: "board.column.{column_id}.task.{task_id}",
        key: "title"
      },
      value: { codec: "string" },
      required: true,
      requiredInParent: true,
      conflict: "explicit"
    },
    "columns.*.tasks.*.estimate_hours": {
      path: "columns.*.tasks.*.estimate_hours",
      storage: {
        kind: "scalar",
        containerTemplate: "board.column.{column_id}.task.{task_id}",
        key: "estimate_hours"
      },
      value: { codec: "optionalNumber" },
      required: false,
      requiredInParent: false,
      conflict: "explicit"
    },
    "columns.*.tasks.*.notes": {
      path: "columns.*.tasks.*.notes",
      storage: {
        kind: "text",
        containerTemplate: "board.column.{column_id}.task.{task_id}.notes"
      },
      value: { codec: "string" },
      required: true,
      requiredInParent: true,
      conflict: "merge"
    },
    "columns.*.tasks.*.labels": {
      path: "columns.*.tasks.*.labels",
      storage: {
        kind: "orderedList",
        containerTemplate: "board.column.{column_id}.task.{task_id}.labels"
      },
      value: { codec: "stringList" },
      required: true,
      requiredInParent: true,
      conflict: "merge"
    },
    archive: {
      path: "archive",
      storage: {
        kind: "keyedSequence",
        identityPath: "id",
        identityVariable: "archived_id",
        orderContainer: "board.archive_order",
        itemContainerTemplate: "board.archived.{archived_id}"
      },
      value: { codec: "keyedSequence" },
      required: false,
      requiredInParent: false,
      conflict: "merge"
    },
    "archive.*.id": {
      path: "archive.*.id",
      storage: { kind: "derivedIdentity", identityPath: "id", identityVariable: "archived_id" },
      value: { codec: "identity" },
      required: false,
      requiredInParent: true,
      conflict: "immutable"
    },
    "archive.*.title": {
      path: "archive.*.title",
      storage: { kind: "scalar", containerTemplate: "board.archived.{archived_id}", key: "title" },
      value: { codec: "string" },
      required: true,
      requiredInParent: true,
      conflict: "explicit"
    },
    etag: {
      path: "etag",
      storage: { kind: "derivedRevision" },
      value: { codec: "string" },
      required: true,
      requiredInParent: true,
      conflict: "immutable"
    }
  }
} as const satisfies CollaborationEntityPlan<"boards.authoringState", "board.importUpdate">;

export interface BoardTask {
  id: string;
  title: string;
  estimate_hours?: number;
  notes: string;
  labels: string[];
}

export interface BoardColumn {
  column_id: string;
  name: string;
  brief: string;
  tasks: BoardTask[];
}

export interface BoardDocument {
  board_id: string;
  title: string;
  description?: string;
  columns: BoardColumn[];
  archive?: { id: string; title: string }[];
  etag?: string;
}

export function boardDocument(): BoardDocument {
  return {
    board_id: "board-1",
    title: "Launch",
    description: "Everything before the launch.",
    columns: [
      {
        column_id: "todo",
        name: "To do",
        brief: "Not started.",
        tasks: [
          { id: "task-1", title: "Write copy", estimate_hours: 3, notes: "Draft first.", labels: ["copy"] },
          { id: "task-2", title: "Book venue", notes: "Near the station.", labels: [] }
        ]
      },
      {
        column_id: "done",
        name: "Done",
        brief: "Shipped.",
        tasks: [{ id: "task-3", title: "Pick a date", notes: "Friday.", labels: ["planning"] }]
      }
    ]
  };
}

export const OUTLINE_PLAN = {
  schemaVersion: 1,
  authoringState: { projection: "outlines.authoringState", importMutation: "outline.importUpdate" },
  rootContainer: "outline",
  fields: {
    outline_id: {
      path: "outline_id",
      storage: { kind: "derivedIdentity" },
      value: { codec: "identity" },
      required: true,
      requiredInParent: true,
      conflict: "immutable"
    },
    title: {
      path: "title",
      storage: { kind: "scalar", container: "outline", key: "title" },
      value: { codec: "string" },
      required: true,
      requiredInParent: true,
      conflict: "explicit"
    },
    items: {
      path: "items",
      storage: {
        kind: "tree",
        identityPath: "item_id",
        orderContainer: "outline.item_tree",
        itemContainerTemplate: "outline.item.{item_id}"
      },
      value: { codec: "keyedSequence" },
      required: true,
      requiredInParent: true,
      conflict: "merge"
    },
    "items.*.item_id": {
      path: "items.*.item_id",
      storage: { kind: "derivedIdentity", identityPath: "item_id" },
      value: { codec: "identity" },
      required: true,
      requiredInParent: true,
      conflict: "immutable"
    },
    "items.*.parent_id": {
      path: "items.*.parent_id",
      storage: { kind: "treeParent" },
      value: { codec: "identity" },
      required: false,
      requiredInParent: false,
      conflict: "explicit"
    },
    "items.*.text": {
      path: "items.*.text",
      storage: { kind: "text", containerTemplate: "outline.item.{item_id}.text" },
      value: { codec: "string" },
      required: true,
      requiredInParent: true,
      conflict: "merge"
    },
    "items.*.done": {
      path: "items.*.done",
      storage: { kind: "scalar", containerTemplate: "outline.item.{item_id}", key: "done" },
      value: { codec: "boolean" },
      required: true,
      requiredInParent: true,
      conflict: "lastWriterWins"
    },
    etag: {
      path: "etag",
      storage: { kind: "derivedRevision" },
      value: { codec: "string" },
      required: true,
      requiredInParent: true,
      conflict: "immutable"
    }
  }
} as const satisfies CollaborationEntityPlan<"outlines.authoringState", "outline.importUpdate">;

export interface OutlineItem {
  item_id: string;
  parent_id?: string;
  text: string;
  done: boolean;
}

export interface OutlineDocument {
  outline_id: string;
  title: string;
  items: OutlineItem[];
  etag?: string;
}

/** An outline item beneath `parent`, or a root item. */
export function outlineItem(itemId: string, parent?: string): OutlineItem {
  return {
    item_id: itemId,
    ...(parent === undefined ? {} : { parent_id: parent }),
    text: `Text of ${itemId}`,
    done: false
  };
}

/** An outline of `items`, each an identity and, beneath a parent, the parent's identity. */
export function outlineDocument(items: readonly (readonly [string, string?])[]): OutlineDocument {
  return {
    outline_id: "outline-1",
    title: "Plan",
    items: items.map(([itemId, parent]) => outlineItem(itemId, parent))
  };
}

/**
 * Each item of an outline as its identity and, beneath a parent, the parent's
 * identity, in the order the outline lists them.
 */
export function outlinePlaces(document: OutlineDocument): (readonly [string, string?])[] {
  return document.items.map((item) =>
    item.parent_id === undefined ? [item.item_id] : [item.item_id, item.parent_id]);
}

/** The value a document holds at a dotted path without `*`. */
export function valueAt(document: unknown, path: string): unknown {
  let current: unknown = document;
  for (const segment of path.split(".")) {
    if (current === null || typeof current !== "object") {
      return undefined;
    }
    current = (current as Record<string, unknown>)[segment];
  }
  return current;
}

/** A note whose body is a rich text: ranges of two names, a line value and an embedded value. */
export const RICH_NOTE_PLAN = {
  schemaVersion: 1,
  authoringState: { projection: "notes.authoringState", importMutation: "note.importUpdate" },
  rootContainer: "note",
  fields: {
    note_id: {
      path: "note_id",
      storage: { kind: "scalar", container: "note", key: "note_id" },
      value: { codec: "string" },
      required: true,
      requiredInParent: true,
      conflict: "immutable"
    },
    body: {
      path: "body",
      storage: { kind: "text", container: "body" },
      value: {
        codec: "richText",
        schema: { $ref: "#/$defs/NoteBody" },
        ranges: {
          class: { value: { type: "string" }, expand: "end" },
          link: { value: { type: "string" }, expand: "none" }
        },
        lines: { kind: { value: { type: "string" } } },
        embeds: { figure: { value: {} } }
      },
      required: true,
      requiredInParent: true,
      conflict: "merge"
    }
  }
} as const satisfies CollaborationEntityPlan;

export interface RichNoteBody {
  readonly text: string;
  readonly ranges?: readonly { name: string; value: string; from: number; to: number }[];
  readonly lines?: readonly { name: string; line: number; value: unknown }[];
  readonly embeds?: readonly { name: string; at: number; value: unknown }[];
}

export interface RichNote {
  readonly note_id: string;
  readonly body: RichNoteBody;
}
