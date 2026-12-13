/**
 * Copyright (c) 2026 Scott A Dixon
 *
 * Field conflict policy evaluation over documents, judging as the Rust
 * evaluator in `clerkenwell-doc` does: `immutable` fields may not change
 * at all, `explicit` fields refuse two different changes to one value, and
 * `merge` and `lastWriterWins` fields always accept. Fields inside a keyed
 * sequence or a tree are judged per item, addressed by the item's identity,
 * and a move of a tree's item is a change to the member that names its
 * parent. A field may judge one kind of writer by another policy than its own.
 *
 * An `immutable` field takes the value its creation sets, with its document or
 * with its keyed item. An edit that adds a keyed item sets the item's
 * `immutable` fields, and is refused only where the accepted document already
 * holds the item with another value. An edit that removes a keyed item changes
 * none of the item's `immutable` fields: the sequence's policy judges the
 * removal. A policy that replaces the field's own
 * for one kind of writer judges a field that kind creates: a kind judged
 * `immutable` may not set the field at all.
 */
import { areJsonValuesEqual } from "./json-value-equality.js";
import { ownMember } from "./members.js";
import {
  holdsKeyedItems,
  type CollaborationEntityPlan,
  type CollaborationFieldPlan,
  type CollaborationWriterKind,
  type CollaborationWriterPolicy
} from "./plans.js";

/**
 * The declared field paths an edit `kind` made from `base` to `client`
 * changes against their conflict policy for `kind`, given that the accepted
 * document has meanwhile become `current`. A keyed item's field is named
 * `sequence[identity].field`. An edit that adds a keyed item sets the item's
 * `immutable` fields, and an edit that removes a keyed item changes none of
 * them.
 */
export function conflictingFieldPaths(
  plan: CollaborationEntityPlan,
  base: unknown,
  client: unknown,
  current: unknown,
  kind: CollaborationWriterKind
): string[] {
  return judgedFieldPaths(plan, base, client, current, kind, false);
}

/**
 * The declared field paths a document `kind` creates sets against the policy
 * that replaces the field's own for `kind`. A field without such a policy is
 * set as its creation chooses.
 */
export function creationConflictingFieldPaths(
  plan: CollaborationEntityPlan,
  created: unknown,
  kind: CollaborationWriterKind
): string[] {
  return judgedFieldPaths(plan, null, created, null, kind, true);
}

/**
 * Judges an edit against its base and the accepted document. A creation has no
 * base and judges only fields with a policy declared for `kind`.
 */
function judgedFieldPaths(
  plan: CollaborationEntityPlan,
  base: unknown,
  client: unknown,
  current: unknown,
  kind: CollaborationWriterKind,
  creation: boolean
): string[] {
  const conflicts = new Set<string>();
  for (const field of Object.values(plan.fields)) {
    const writer: CollaborationWriterPolicy | undefined = field.writers?.[kind];
    const conflict = writer ?? (creation ? undefined : field.conflict);
    const immutable = (writer === undefined || writer === "propose" ? field.conflict : writer) === "immutable";
    if (
      (conflict !== "explicit" && conflict !== "immutable" && conflict !== "propose")
      || field.storage.kind === "derivedIdentity"
      || field.storage.kind === "derivedRevision"
    ) {
      continue;
    }
    const baseValues = fieldValues(plan, field, base);
    const clientValues = fieldValues(plan, field, client);
    const currentValues = fieldValues(plan, field, current);
    const keys = new Set([...baseValues.keys(), ...clientValues.keys(), ...currentValues.keys()]);
    for (const key of keys) {
      // `baseValues` has no entry for a field of a keyed item the base does not hold.
      const held = baseValues.has(key);
      const baseValue = baseValues.get(key) ?? null;
      const clientValue = clientValues.get(key) ?? null;
      const currentValue = currentValues.get(key) ?? null;
      if (areJsonValuesEqual(clientValue, baseValue)) {
        continue;
      }
      // The edit removes the keyed item that holds the field.
      if (immutable && held && !clientValues.has(key)) {
        continue;
      }
      const differs = !areJsonValuesEqual(clientValue, currentValue);
      const refused = conflict === "propose"
        || (conflict === "immutable"
          ? held || writer !== undefined || (currentValues.has(key) && differs)
          : differs && !areJsonValuesEqual(currentValue, baseValue));
      if (refused) {
        conflicts.add(key);
      }
    }
  }
  return [...conflicts].sort();
}

function fieldValues(
  plan: CollaborationEntityPlan,
  field: CollaborationFieldPlan,
  document: unknown
): Map<string, unknown> {
  const values = new Map<string, unknown>();
  collectFieldValues(plan, "", field.path, document, "", values);
  return values;
}

/**
 * Collects the values `relative` addresses in `scope`, whose declared path
 * prefix is `declaredPrefix`, descending through every keyed sequence on the
 * way. Each value is keyed by its field path with every enclosing item named
 * by its identity: `sequence[identity].nested[identity].field`.
 */
function collectFieldValues(
  plan: CollaborationEntityPlan,
  declaredPrefix: string,
  relative: string,
  scope: unknown,
  keyPrefix: string,
  values: Map<string, unknown>
): void {
  const split = relative.indexOf(".*.");
  if (split < 0) {
    values.set(`${keyPrefix}${relative}`, valueAtPath(scope, relative) ?? null);
    return;
  }
  const sequenceRelative = relative.slice(0, split);
  const rest = relative.slice(split + 3);
  const sequencePath = `${declaredPrefix}${sequenceRelative}`;
  const sequence = plan.fields[sequencePath];
  const identityPath = sequence !== undefined && holdsKeyedItems(sequence.storage.kind)
    ? sequence.storage.identityPath
    : undefined;
  const items = valueAtPath(scope, sequenceRelative);
  if (identityPath === undefined || !Array.isArray(items)) {
    return;
  }
  for (const item of items) {
    const identity = valueAtPath(item, identityPath);
    if (typeof identity !== "string") {
      continue;
    }
    collectFieldValues(
      plan,
      `${sequencePath}.*.`,
      rest,
      item,
      `${keyPrefix}${sequenceRelative}[${identity}].`,
      values
    );
  }
}

/** The value at a dotted path in a document. */
function valueAtPath(value: unknown, path: string): unknown {
  let current = value;
  for (const segment of path.split(".").filter((part) => part.length > 0)) {
    if (current === null || typeof current !== "object" || Array.isArray(current)) {
      return undefined;
    }
    current = ownMember(current, segment);
  }
  return current;
}
