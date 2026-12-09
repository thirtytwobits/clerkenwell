/**
 * Copyright (c) 2026 Scott A Dixon
 *
 * A keyed item's identity is data: whatever an identity holds, its item has
 * containers of its own.
 */
import assert from "node:assert/strict";
import test from "node:test";

import { boardDocument, type BoardDocument } from "./support/plans.js";
import { roundTripBoard } from "./support/replicas.js";

/** A board holding `columns` and nothing else of its own. */
function boardOf(columns: BoardDocument["columns"]): BoardDocument {
  return { ...boardDocument(), columns };
}

test("tasks whose identities differ only by dots read back as written", () => {
  // Joined by the separator of the board's container templates, each task's
  // column and task identities spell the same name.
  const board = boardOf([
    {
      column_id: "todo",
      name: "To do",
      brief: "Not started.",
      tasks: [{ id: "review.task.notes", title: "Review the notes", notes: "Read twice.", labels: ["review"] }]
    },
    {
      column_id: "todo.task.review",
      name: "In review",
      brief: "Being read.",
      tasks: [{ id: "notes", title: "Write the notes", notes: "Draft first.", labels: [] }]
    }
  ]);

  assert.deepEqual(roundTripBoard(board), board);
});

test("an identity holds any character", () => {
  // Each character a container's name gives a meaning or cannot hold, and
  // identities that spell an escape of another.
  const identities = [
    "a.b",
    "a%2Eb",
    "a%b",
    "a/b",
    "a\u0000b",
    "a{b",
    "a}b",
    "{column_id}",
    "{task_id}",
    "péché mignon"
  ];
  const board = boardOf(
    identities.map((column) => ({
      column_id: column,
      name: `Column ${column}`,
      brief: `About ${column}.`,
      tasks: identities.map((task) => ({
        id: task,
        title: `${column} holds ${task}`,
        notes: `Notes of ${task} in ${column}.`,
        labels: [task]
      }))
    }))
  );

  assert.deepEqual(roundTripBoard(board), board);
});
