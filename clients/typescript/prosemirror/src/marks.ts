/**
 * Copyright (c) 2026 Scott A Dixon
 *
 * The marks of a rich text field in a field node: the ranges its marks show,
 * the line values its textblocks show and the values its inline nodes embed.
 * Offsets and runs count UTF-16 code units of the field node's text.
 */
import type { TextEdit, TextLineValue, TextMarkEdit, TextMarks, TextRange } from "@clerkenwell/client";
import type { Attrs, Mark, Node, NodeType, Schema } from "prosemirror-model";
import type { Transform } from "prosemirror-transform";

import { EMBED, type FieldTexts } from "./field.js";

/**
 * How an editor shows the ranges, line values and embedded values of rich
 * text fields. `range` and `mark` are inverses, as are `embedded` and
 * `embed`, and `lineValues` reads the values `line` shows.
 */
export interface TextMarksView {
  /** The range a mark shows, or `null` for a mark that shows none. */
  range(mark: Mark): { readonly name: string; readonly value: string } | null;
  /** The mark that shows the range of `name` and `value`, or `null` for a range the editor does not show. */
  mark(schema: Schema, name: string, value: string): Mark | null;
  /** The values a textblock shows its line holds, by name. */
  lineValues(line: Node): Readonly<Record<string, unknown>>;
  /** The type and attributes of the textblock that shows a line holding `values`, by name. */
  line(schema: Schema, values: Readonly<Record<string, unknown>>): {
    readonly type: NodeType;
    readonly attrs?: Attrs | null;
  };
  /** The embedded value an inline node shows, or `null` for a node that shows none. */
  embedded(node: Node): { readonly name: string; readonly value: unknown } | null;
  /** The inline node that shows the value of `name` and `value` embedded. */
  embed(schema: Schema, name: string, value: unknown): Node;
}

/** A run of characters: its first offset and the offset after its last. */
type Run = readonly [number, number];

/** A range's runs, which neither overlap nor touch, by `[name, value]`. */
type Runs = Map<string, { readonly name: string; readonly value: string; runs: Run[] }>;

/** The marks the field node `field` shows. */
export function shownMarks(texts: FieldTexts, view: TextMarksView, field: Node): TextMarks {
  const runs: Runs = new Map();
  const embeds: { name: string; at: number; value: unknown }[] = [];
  texts.characters(field, (node, offset, width) => {
    for (const mark of node.marks) {
      const range = view.range(mark);
      if (range !== null) addRun(runs, range.name, range.value, [offset, offset + width]);
    }
    const embedded = node.isText ? null : view.embedded(node);
    if (embedded !== null) embeds.push({ name: embedded.name, at: offset, value: embedded.value });
  });
  const lines: TextLineValue[] = [];
  field.forEach((line, _offset, index) => {
    for (const [name, value] of Object.entries(view.lineValues(line))) {
      if (value !== null && value !== undefined) lines.push({ name, line: index, value });
    }
  });
  return { ranges: rangesOf(runs), lines, embeds };
}

/** Whether `left` and `right` are the same marks. */
export function sameMarks(left: TextMarks, right: TextMarks): boolean {
  return JSON.stringify(canonical(left)) === JSON.stringify(canonical(right));
}

/**
 * The marks of `wasText` that `was` holds, at their places in the text
 * `change` leaves, as a binding holds them after the change and before any
 * mark edit: a character the change keeps keeps its ranges and embedded
 * value, a line whose newline the change keeps keeps its values, and the
 * line the change begins in keeps its own. The characters the change inserts
 * are taken to hold each range of `was` that `is` does not give them, and no
 * other: the edits from these marks to `is` then set and clear on those
 * characters each range a binding may have expanded into them.
 */
export function predictedMarks(wasText: string, was: TextMarks, change: TextEdit | null, is: TextMarks): TextMarks {
  if (change === null) return was;
  const { from, to, insert } = change;
  const shift = insert.length - (to - from);
  const runs: Runs = new Map();
  for (const range of was.ranges) {
    if (range.from < from) addRun(runs, range.name, range.value, [range.from, Math.min(range.to, from)]);
    if (range.to > to) addRun(runs, range.name, range.value, [Math.max(range.from, to) + shift, range.to + shift]);
  }
  const given: Runs = new Map();
  for (const range of is.ranges) addRun(given, range.name, range.value, [range.from, range.to]);
  const inserted: Run = [from, from + insert.length];
  for (const range of was.ranges) {
    const key = JSON.stringify([range.name, range.value]);
    for (const run of subtracted([inserted], given.get(key)?.runs ?? [])) {
      addRun(runs, range.name, range.value, run);
    }
  }
  const newlines = (text: string): number => text.split("\n").length - 1;
  const first = newlines(wasText.slice(0, from));
  const joined = newlines(wasText.slice(from, to));
  const split = newlines(insert);
  const lines = was.lines.flatMap((line) =>
    line.line <= first ? [line]
    : line.line <= first + joined ? []
    : [{ ...line, line: line.line - joined + split }]);
  const embeds = was.embeds.flatMap((embed) =>
    embed.at < from ? [embed] : embed.at >= to ? [{ ...embed, at: embed.at + shift }] : []);
  return { ranges: rangesOf(runs), lines, embeds };
}

/**
 * The mark edits that take the marks `from` of `text` to the marks `to`.
 * Ranges are compared on the characters of lines: a range edit covers no
 * newline, and a newline a range covers keeps the range.
 */
export function markEdits(text: string, from: TextMarks, to: TextMarks): TextMarkEdit[] {
  const edits: TextMarkEdit[] = [];
  const had = lineRuns(text, from.ranges);
  const wanted = lineRuns(text, to.ranges);
  for (const key of new Set([...had.keys(), ...wanted.keys()])) {
    const { name, value } = (wanted.get(key) ?? had.get(key))!;
    const hadRuns = had.get(key)?.runs ?? [];
    const wantedRuns = wanted.get(key)?.runs ?? [];
    for (const [start, end] of subtracted(hadRuns, wantedRuns)) {
      edits.push({ kind: "range", name, value, from: start, to: end, set: false });
    }
    for (const [start, end] of subtracted(wantedRuns, hadRuns)) {
      edits.push({ kind: "range", name, value, from: start, to: end, set: true });
    }
  }
  const lineKey = (line: TextLineValue): string => JSON.stringify([line.line, line.name]);
  const hadLines = new Map(from.lines.map((line) => [lineKey(line), line]));
  const wantedLines = new Map(to.lines.map((line) => [lineKey(line), line]));
  for (const [key, line] of wantedLines) {
    const previous = hadLines.get(key);
    if (previous === undefined || !sameValue(previous.value, line.value)) {
      edits.push({ kind: "line", name: line.name, line: line.line, value: line.value });
    }
  }
  for (const [key, line] of hadLines) {
    if (!wantedLines.has(key)) edits.push({ kind: "line", name: line.name, line: line.line, value: null });
  }
  const hadEmbeds = new Map(from.embeds.map((embed) => [embed.at, embed]));
  for (const embed of to.embeds) {
    const previous = hadEmbeds.get(embed.at);
    if (previous === undefined || previous.name !== embed.name || !sameValue(previous.value, embed.value)) {
      edits.push({ kind: "embed", name: embed.name, at: embed.at, value: embed.value });
    }
  }
  return edits;
}

/**
 * Makes the field node at document position `at` show `marks`, the marks of
 * its text: each embedded value, as the node that shows it; each line's
 * values, as its textblock's type and attributes; and each range the editor
 * shows, as its mark. The text keeps its length, so no position moves.
 */
export function showMarks(tr: Transform, at: number, texts: FieldTexts, view: TextMarksView, marks: TextMarks): void {
  const fieldAt = (): Node => tr.doc.nodeAt(at)!;
  const { schema } = fieldAt().type;
  const embeds = new Map(marks.embeds.map((embed) => [embed.at, embed]));
  const replaced: { position: number; node: Node }[] = [];
  const show = (node: Node, offset: number, position: number): void => {
    const embed = embeds.get(offset);
    if (embed === undefined) return;
    const shown = node.isText ? null : view.embedded(node);
    if (shown !== null && shown.name === embed.name && sameValue(shown.value, embed.value)) return;
    replaced.push({ position: at + 1 + position, node: view.embed(schema, embed.name, embed.value).mark(node.marks) });
  };
  texts.characters(fieldAt(), (node, offset, _width, position) => {
    if (!node.isText) {
      show(node, offset, position);
      return;
    }
    for (let index = node.text!.indexOf(EMBED); index >= 0; index = node.text!.indexOf(EMBED, index + 1)) {
      show(node, offset + index, position + index);
    }
  });
  for (const { position, node } of replaced) tr.replaceWith(position, position + 1, node);

  const values = new Map<number, Record<string, unknown>>();
  for (const line of marks.lines) {
    values.set(line.line, { ...values.get(line.line), [line.name]: line.value });
  }
  fieldAt().forEach((line, offset, index) => {
    const { type, attrs } = view.line(schema, values.get(index) ?? {});
    const probe = type.create(attrs ?? null);
    if (!line.hasMarkup(probe.type, probe.attrs, line.marks)) {
      tr.setNodeMarkup(at + 1 + offset, probe.type, probe.attrs, line.marks);
    }
  });

  const field = fieldAt();
  const text = texts.shownText(field);
  const had = lineRuns(text, shownMarks(texts, view, field).ranges);
  const wanted = lineRuns(text, marks.ranges.filter(({ name, value }) => view.mark(schema, name, value) !== null));
  const position = (offset: number): number => at + 1 + texts.positionAt(field, offset);
  for (const key of new Set([...had.keys(), ...wanted.keys()])) {
    const { name, value } = (wanted.get(key) ?? had.get(key))!;
    const mark = view.mark(schema, name, value)!;
    const hadRuns = had.get(key)?.runs ?? [];
    const wantedRuns = wanted.get(key)?.runs ?? [];
    for (const [start, end] of subtracted(hadRuns, wantedRuns)) tr.removeMark(position(start), position(end), mark);
    for (const [start, end] of subtracted(wantedRuns, hadRuns)) tr.addMark(position(start), position(end), mark);
  }
}

function addRun(runs: Runs, name: string, value: string, run: Run): void {
  if (run[0] >= run[1]) return;
  const key = JSON.stringify([name, value]);
  const entry = runs.get(key) ?? { name, value, runs: [] };
  entry.runs = merged([...entry.runs, run]);
  runs.set(key, entry);
}

function rangesOf(runs: Runs): TextRange[] {
  return [...runs.values()]
    .flatMap(({ name, value, runs }) => runs.map(([from, to]) => ({ name, value, from, to })))
    .sort((left, right) => left.from - right.from || left.to - right.to
      || (left.name < right.name ? -1 : left.name > right.name ? 1 : 0)
      || (left.value < right.value ? -1 : left.value > right.value ? 1 : 0));
}

/** The runs of `ranges` over the characters of `text` that are no newline, by `[name, value]`. */
function lineRuns(text: string, ranges: readonly TextRange[]): Runs {
  const runs: Runs = new Map();
  for (const range of ranges) {
    let start = range.from;
    for (let at = text.indexOf("\n", start); at >= 0 && at < range.to; at = text.indexOf("\n", at + 1)) {
      addRun(runs, range.name, range.value, [start, at]);
      start = at + 1;
    }
    addRun(runs, range.name, range.value, [start, range.to]);
  }
  return runs;
}

/** `runs` ordered, with runs that overlap or touch joined. */
function merged(runs: readonly Run[]): Run[] {
  const joined: Run[] = [];
  for (const run of [...runs].sort((left, right) => left[0] - right[0] || left[1] - right[1])) {
    const last = joined[joined.length - 1];
    if (last !== undefined && run[0] <= last[1]) joined[joined.length - 1] = [last[0], Math.max(last[1], run[1])];
    else joined.push(run);
  }
  return joined;
}

/** The parts of the ordered runs `from` that no run of the ordered runs `without` covers. */
function subtracted(from: readonly Run[], without: readonly Run[]): Run[] {
  const parts: Run[] = [];
  for (const [runStart, runEnd] of from) {
    let start = runStart;
    for (const [cutStart, cutEnd] of without) {
      if (cutEnd <= start || cutStart >= runEnd) continue;
      if (cutStart > start) parts.push([start, cutStart]);
      start = Math.max(start, cutEnd);
    }
    if (start < runEnd) parts.push([start, runEnd]);
  }
  return parts;
}

function sameValue(left: unknown, right: unknown): boolean {
  return JSON.stringify(canonical(left)) === JSON.stringify(canonical(right));
}

/** `value` with each object's members in the order of their names. */
function canonical(value: unknown): unknown {
  if (Array.isArray(value)) return value.map(canonical);
  if (typeof value === "object" && value !== null) {
    return Object.fromEntries(Object.keys(value).sort()
      .map((key) => [key, canonical((value as Record<string, unknown>)[key])]));
  }
  return value;
}
