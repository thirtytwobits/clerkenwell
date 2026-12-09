/**
 * Copyright (c) 2026 Scott A Dixon
 *
 * Container templates resolve against the identities of the enclosing items.
 */
import assert from "node:assert/strict";
import test from "node:test";

import { resolveCollaborationContainer } from "@clerkenwell/client";

import { BOARD_PLAN } from "./support/plans.js";

test("a container template takes each placeholder from the identities it is given", () => {
  const identities = { column_id: "todo", task_id: "task-1" };
  const template = BOARD_PLAN.fields["columns.*.tasks.*.notes"].storage.containerTemplate;

  const container = resolveCollaborationContainer(template, identities);

  assert.equal(
    container,
    template.replace("{column_id}", identities.column_id).replace("{task_id}", identities.task_id)
  );
});

test("a template without placeholders names its container directly", () => {
  const container = BOARD_PLAN.fields.columns.storage.orderContainer;

  assert.equal(resolveCollaborationContainer(container, {}), container);
});

test("a missing or empty identity refuses to resolve", () => {
  const template = BOARD_PLAN.fields["columns.*.tasks.*.notes"].storage.containerTemplate;

  assert.throws(() => resolveCollaborationContainer(template, { column_id: "todo" }), /task_id/);
  assert.throws(
    () => resolveCollaborationContainer(template, { column_id: "", task_id: "task-1" }),
    /column_id/
  );
});

test("a brace that fills no whole segment refuses to resolve", () => {
  const template = BOARD_PLAN.fields["columns.*.tasks.*.notes"].storage.containerTemplate;
  const identities = { column_id: "todo", task_id: "task-1" };

  for (const malformed of [
    `{${template}`,
    `${template}{`,
    "{".repeat(100_000),
    "board.column-{column_id}",
    "board.{column_id}{task_id}"
  ]) {
    assert.throws(() => resolveCollaborationContainer(malformed, identities), /whole segment/);
  }
});

/** Identities that hold each character a container's name gives a meaning or cannot hold. */
const IDENTITIES = ["a.b", "a%2Eb", "a%b", "a/b", "a\u0000b", "a{b", "a}b", "{column_id}", "{task_id}"];

test("an identity fills one segment of its container's name, whatever it holds", () => {
  const template = BOARD_PLAN.fields["columns.*.tasks"].storage.itemContainerTemplate;
  const segments = template.split(".").length;

  for (const identity of IDENTITIES) {
    const container = resolveCollaborationContainer(template, { column_id: identity, task_id: identity });

    assert.equal(container.split(".").length, segments, identity);
    assert.doesNotMatch(container, /[/\u0000]/, identity);
  }
});

test("items whose identities differ name different containers", () => {
  const template = BOARD_PLAN.fields["columns.*.tasks"].storage.itemContainerTemplate;
  const items = [
    ...IDENTITIES.map((identity) => ({ column_id: identity, task_id: "task-1" })),
    ...IDENTITIES.map((identity) => ({ column_id: "todo", task_id: identity })),
    // Joined by the template's own text, these two spell the same name.
    { column_id: "todo", task_id: "review.task.notes" },
    { column_id: "todo.task.review", task_id: "notes" }
  ];

  const containers = new Set(items.map((identities) => resolveCollaborationContainer(template, identities)));

  assert.equal(containers.size, items.length);
});
