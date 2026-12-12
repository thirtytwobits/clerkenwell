/**
 * Copyright (c) 2026 Scott A Dixon
 *
 * A rich text field: a text, the ranges over it, the values of its lines and
 * the values embedded in it.
 *
 * The text's container holds all of them. A range is a mark of its characters
 * under a key naming the range's name and value, so ranges of one name and
 * different values overlap, and ranges of one name and one value that overlap
 * or touch are one range. A line's value is a mark of the newline that begins
 * the line; the first line's value is an entry of a map the document
 * reserves, under the text's container and the value's name. An embedded
 * value is a mark of the U+FFFC at its place.
 *
 * Offsets count UTF-16 code units, as an editor's do.
 */
import type { LoroDoc, LoroText } from "loro-crdt";
import type { CollaborationFieldPlan, RichTextRangeExpand } from "./plans.js";
import { areJsonValuesEqual } from "./json-value-equality.js";
import type { TextEmbed, TextLineValue, TextMarkEdit, TextMarks, TextRange } from "./text-binding.js";

/** The character at the place of an embedded value. */
export const EMBED = "￼";

/**
 * The prefix of a range's key: `range/{name}/{value}`, the value with `%25`
 * and `%3A` in place of `%` and `:`, which no key holds.
 */
const RANGE = "range/";
/** The prefix of a line value's key: `line/{name}`. */
const LINE = "line/";
/** The key of an embedded value, whose mark holds `{"name", "value"}`. */
const EMBED_KEY = "embed";
/**
 * The map of each rich text's first line values, keyed by the text's
 * container and the value's name, joined by a NUL.
 */
const FIRST_LINE_VALUES = "collaboration.first_line_values";

/** A rich text field's value. */
export interface RichTextValue {
  readonly text: string;
  readonly ranges?: readonly TextRange[];
  readonly lines?: readonly TextLineValue[];
  readonly embeds?: readonly TextEmbed[];
}

/** The names a rich text field declares, and how each range expands. */
export interface RichTextDeclarations {
  readonly ranges: ReadonlyMap<string, RichTextRangeExpand>;
  readonly lines: ReadonlySet<string>;
  readonly embeds: ReadonlySet<string>;
}

/** A run of characters: its first offset and the offset after its last. */
type Run = readonly [number, number];

/** A rich text as a replica works with it. */
interface RichText {
  readonly text: string;
  /** Each range's ordered runs, which neither overlap nor touch, by its key. */
  readonly ranges: Map<string, { readonly name: string; readonly value: string; runs: Run[] }>;
  /** Each line value, by `{line}\0{name}`. */
  readonly lines: Map<string, TextLineValue>;
  /** Each embedded value's name and value, by its offset. */
  readonly embeds: Map<number, { readonly name: string; readonly value: unknown }>;
}

/** The names `field` declares, or none when it is no rich text. */
export function richTextDeclarations(
  field: CollaborationFieldPlan
): RichTextDeclarations | undefined {
  if (field.value.codec !== "richText") {
    return undefined;
  }
  return {
    ranges: new Map(
      Object.entries(field.value.ranges ?? {}).map(([name, range]) => [name, range.expand])
    ),
    lines: new Set(Object.keys(field.value.lines ?? {})),
    embeds: new Set(Object.keys(field.value.embeds ?? {}))
  };
}

function declarationsOf(field: CollaborationFieldPlan): RichTextDeclarations {
  const declarations = richTextDeclarations(field);
  if (declarations === undefined) {
    throw new Error(`Collaboration field ${field.path} is no rich text.`);
  }
  return declarations;
}

function refuse(field: CollaborationFieldPlan, expected: string): never {
  throw new Error(`Collaboration field ${field.path} must be ${expected}.`);
}

/**
 * The rich text `value` gives, refused unless `field` declares every name it
 * holds and every place it names is in its text.
 */
function parse(field: CollaborationFieldPlan, value: unknown): RichText {
  const declarations = declarationsOf(field);
  if (typeof value !== "object" || value === null || Array.isArray(value)) {
    refuse(field, "a rich text object");
  }
  const object = value as Record<string, unknown>;
  if (Object.keys(object).some((key) =>
    object[key] !== undefined && !["text", "ranges", "lines", "embeds"].includes(key))) {
    refuse(field, "a rich text of text, ranges, lines and embeds");
  }
  if (typeof object.text !== "string") {
    refuse(field, "a rich text whose text is a string");
  }
  const layout = layoutOf(object.text);
  const rich: RichText = {
    text: object.text,
    ranges: new Map(),
    lines: new Map(),
    embeds: new Map()
  };
  for (const range of entries(field, object, "ranges")) {
    const name = declared(field, range, declarations.ranges);
    if (typeof range.value !== "string") {
      refuse(field, "a rich text whose range values are strings");
    }
    const from = offset(field, range, "from");
    const to = offset(field, range, "to");
    if (from >= to || !layout.boundary(from) || !layout.boundary(to)) {
      refuse(field, "a rich text whose ranges cover characters of its text");
    }
    const key = rangeKey(name, range.value);
    const entry = rich.ranges.get(key) ?? { name, value: range.value, runs: [] };
    entry.runs.push([from, to]);
    rich.ranges.set(key, entry);
  }
  for (const entry of rich.ranges.values()) {
    entry.runs = merged(entry.runs);
  }
  for (const line of entries(field, object, "lines")) {
    const name = declared(field, line, declarations.lines);
    const index = offset(field, line, "line");
    const key = lineKey(index, name);
    if (index > layout.newlines.length || rich.lines.has(key)) {
      refuse(field, "a rich text with at most one value of a name for each of its lines");
    }
    rich.lines.set(key, { name, line: index, value: line.value ?? null });
  }
  for (const embed of entries(field, object, "embeds")) {
    const name = declared(field, embed, declarations.embeds);
    const at = offset(field, embed, "at");
    if (!layout.embeds.has(at) || rich.embeds.has(at)) {
      refuse(field, "a rich text with one embedded value at each U+FFFC");
    }
    rich.embeds.set(at, { name, value: embed.value ?? null });
  }
  if (declarations.embeds.size > 0 && rich.embeds.size !== layout.embeds.size) {
    refuse(field, "a rich text with one embedded value at each U+FFFC");
  }
  return rich;
}

/** Refuses `value` unless it is a rich text `field` holds. */
export function validateRichText(field: CollaborationFieldPlan, value: unknown): void {
  parse(field, value);
}

/** The characters of the rich text `value`, which `field` holds. */
export function richTextCharacters(field: CollaborationFieldPlan, value: unknown): string {
  return parse(field, value).text;
}

/** The ranges, line values and embedded values of `rich`, each in the order of its place. */
function marksOf(rich: RichText): TextMarks {
  const ranges = [...rich.ranges.values()]
    .flatMap(({ name, value, runs }) => runs.map(([from, to]) => ({ name, value, from, to })))
    .sort((left, right) =>
      left.from - right.from
      || left.to - right.to
      || codePointOrder(left.name, right.name)
      || codePointOrder(left.value, right.value));
  const lines = [...rich.lines.values()].sort((left, right) =>
    left.line - right.line || codePointOrder(left.name, right.name));
  const embeds = [...rich.embeds.entries()]
    .sort(([left], [right]) => left - right)
    .map(([at, { name, value }]) => ({ name, at, value }));
  return { ranges, lines, embeds };
}

/** The field's value: the text, and the marks it holds. */
function toValue(rich: RichText): RichTextValue {
  const { ranges, lines, embeds } = marksOf(rich);
  return {
    text: rich.text,
    ...(ranges.length > 0 ? { ranges } : {}),
    ...(lines.length > 0 ? { lines } : {}),
    ...(embeds.length > 0 ? { embeds } : {})
  };
}

/** The marks of the rich text the document holds in `text`, whose container is named `container`. */
export function readMarks(
  doc: LoroDoc,
  text: LoroText,
  container: string,
  field: CollaborationFieldPlan
): TextMarks {
  return marksOf(held(doc, text, container, field, true));
}

/**
 * The rich text the document holds in `text`, whose container is named
 * `container`, or none when `field` is optional and the text holds no
 * character and no line value. A mark whose key `field` does not declare, a
 * line value on a character that is no newline, and an embedded value on a
 * character that is no U+FFFC are corruption.
 */
export function readRichText(
  doc: LoroDoc,
  text: LoroText,
  container: string,
  field: CollaborationFieldPlan
): RichTextValue | undefined {
  const rich = held(doc, text, container, field, true);
  if (!field.required && rich.text.length === 0 && rich.lines.size === 0) {
    return undefined;
  }
  return toValue(rich);
}

/**
 * The rich text the document holds, as {@link readRichText} reads it. Unless
 * `whole`, a U+FFFC may stand where no value is embedded: a write has inserted
 * the character and not yet embedded its value.
 */
function held(
  doc: LoroDoc,
  text: LoroText,
  container: string,
  field: CollaborationFieldPlan,
  whole: boolean
): RichText {
  const declarations = declarationsOf(field);
  const corrupt = (): never => refuse(field, "a stored rich text of the marks its field declares");
  const rich: RichText = {
    text: text.toString(),
    ranges: new Map(),
    lines: new Map(),
    embeds: new Map()
  };
  let at = 0;
  let line = 0;
  for (const part of text.toDelta()) {
    // A text's state is insertions alone.
    if (part.insert === undefined) {
      corrupt();
    }
    const attributes = Object.entries(part.attributes ?? {})
      .filter(([, value]) => value !== null && value !== undefined);
    for (const character of part.insert as string) {
      const width = character.length;
      if (character === "\n") {
        line += 1;
      }
      if (
        whole
        && character === EMBED
        && declarations.embeds.size > 0
        && !attributes.some(([key]) => key === EMBED_KEY)
      ) {
        corrupt();
      }
      for (const [key, value] of attributes) {
        if (key.startsWith(RANGE)) {
          const rest = key.slice(RANGE.length);
          const separator = rest.indexOf("/");
          if (separator < 0) {
            corrupt();
          }
          const name = rest.slice(0, separator);
          const rangeValue = unescape(rest.slice(separator + 1));
          if (!declarations.ranges.has(name) || rangeValue === undefined) {
            corrupt();
          }
          const entry = rich.ranges.get(key) ?? { name, value: rangeValue as string, runs: [] };
          const last = entry.runs[entry.runs.length - 1];
          if (last !== undefined && last[1] === at) {
            entry.runs[entry.runs.length - 1] = [last[0], at + width];
          } else {
            entry.runs.push([at, at + width]);
          }
          rich.ranges.set(key, entry);
        } else if (key.startsWith(LINE)) {
          const name = key.slice(LINE.length);
          if (character !== "\n" || !declarations.lines.has(name)) {
            corrupt();
          }
          rich.lines.set(lineKey(line, name), { name, line, value });
        } else if (key === EMBED_KEY) {
          const embed = value as { readonly name?: unknown; readonly value?: unknown };
          if (
            typeof embed !== "object"
            || typeof embed.name !== "string"
            || !declarations.embeds.has(embed.name)
            || character !== EMBED
          ) {
            corrupt();
          }
          rich.embeds.set(at, { name: embed.name as string, value: embed.value ?? null });
        } else {
          corrupt();
        }
      }
      at += width;
    }
  }
  const first = doc.getMap(FIRST_LINE_VALUES);
  for (const name of declarations.lines) {
    const value = first.get(firstLineKey(container, name));
    if (value !== undefined) {
      rich.lines.set(lineKey(0, name), {
        name,
        line: 0,
        value: typeof value === "object" && value !== null && "toJSON" in value
          ? (value as { toJSON(): unknown }).toJSON()
          : value
      });
    }
  }
  return rich;
}

/**
 * Writes `value`, which `field` holds, to `text`, whose container is named
 * `container`, as the edits between the rich text the document holds and
 * `value`: an unchanged character keeps its marks, and a concurrent edit to an
 * unchanged run merges. Absent, the field's text is emptied and its first
 * line's values removed.
 */
export function writeRichText(
  doc: LoroDoc,
  text: LoroText,
  container: string,
  field: CollaborationFieldPlan,
  value: unknown
): void {
  const wanted = value === undefined || value === null
    ? { text: "", ranges: new Map(), lines: new Map(), embeds: new Map() } satisfies RichText
    : parse(field, value);
  text.update(wanted.text);
  writeMarks(doc, text, container, field, wanted);
}

/**
 * Gives the document `to` the marks the document `from` holds in its text
 * `container`, as the marks and unmarks between them. Both texts hold the same
 * characters.
 */
export function copyMarks(
  from: LoroDoc,
  to: LoroDoc,
  container: string,
  field: CollaborationFieldPlan
): void {
  writeMarks(to, to.getText(container), container, field,
    held(from, from.getText(container), container, field, false));
}

/** Writes the marks of `wanted`, whose text `text` holds, as the changes from the marks it holds. */
function writeMarks(
  doc: LoroDoc,
  text: LoroText,
  container: string,
  field: CollaborationFieldPlan,
  wanted: RichText,
  had: RichText = held(doc, text, container, field, false)
): void {
  const layout = layoutOf(wanted.text);
  const declarations = declarationsOf(field);
  configure(doc, declarations, [...wanted.ranges.values(), ...had.ranges.values()]);
  for (const key of new Set([...wanted.ranges.keys(), ...had.ranges.keys()])) {
    const wantedRuns = wanted.ranges.get(key)?.runs ?? [];
    const hadRuns = had.ranges.get(key)?.runs ?? [];
    for (const [start, end] of subtract(hadRuns, wantedRuns)) {
      text.unmark({ start, end }, key);
    }
    for (const [start, end] of subtract(wantedRuns, hadRuns)) {
      text.mark({ start, end }, key, true);
    }
  }
  const first = doc.getMap(FIRST_LINE_VALUES);
  for (const key of new Set([...wanted.lines.keys(), ...had.lines.keys()])) {
    const next = wanted.lines.get(key);
    const previous = had.lines.get(key);
    if (next !== undefined && previous !== undefined && areJsonValuesEqual(next.value, previous.value)) {
      continue;
    }
    const { line, name } = (next ?? previous) as TextLineValue;
    if (line === 0) {
      const entry = firstLineKey(container, name);
      if (next === undefined) {
        first.delete(entry);
      } else {
        first.set(entry, next.value);
      }
      continue;
    }
    const newline = layout.newlines[line - 1] as number;
    if (next === undefined) {
      text.unmark({ start: newline, end: newline + 1 }, `${LINE}${name}`);
    } else {
      text.mark({ start: newline, end: newline + 1 }, `${LINE}${name}`, next.value);
    }
  }
  for (const [at, embed] of wanted.embeds) {
    const previous = had.embeds.get(at);
    if (
      previous === undefined
      || previous.name !== embed.name
      || !areJsonValuesEqual(previous.value, embed.value)
    ) {
      text.mark({ start: at, end: at + 1 }, EMBED_KEY, { name: embed.name, value: embed.value });
    }
  }
}

/**
 * Refuses `edits` unless `field` declares each name they hold and each place
 * they name is in `text`, the text they apply to, and unless each offset of
 * `inserted` holds a U+FFFC an edit embeds a value at, in a field that embeds
 * values.
 */
export function validateMarkEdits(
  field: CollaborationFieldPlan,
  text: string,
  edits: readonly TextMarkEdit[],
  inserted: readonly number[]
): void {
  const declarations = declarationsOf(field);
  const layout = layoutOf(text);
  const embedded = new Set<number>();
  for (const edit of edits) {
    switch (edit.kind) {
      case "range":
        if (!declarations.ranges.has(edit.name) || typeof edit.value !== "string") {
          refuse(field, "marked with the ranges it declares");
        }
        if (
          !Number.isSafeInteger(edit.from) || !Number.isSafeInteger(edit.to)
          || edit.from < 0 || edit.from >= edit.to
          || !layout.boundary(edit.from) || !layout.boundary(edit.to)
        ) {
          refuse(field, "marked with ranges over characters of its text");
        }
        break;
      case "line":
        if (!declarations.lines.has(edit.name)) {
          refuse(field, "given the line values it declares");
        }
        if (!Number.isSafeInteger(edit.line) || edit.line < 0 || edit.line > layout.newlines.length) {
          refuse(field, "given values of its lines");
        }
        break;
      case "embed":
        if (!declarations.embeds.has(edit.name)) {
          refuse(field, "given the embedded values it declares");
        }
        if (!layout.embeds.has(edit.at)) {
          refuse(field, "given embedded values at its U+FFFC characters");
        }
        embedded.add(edit.at);
        break;
    }
  }
  if (declarations.embeds.size > 0 && inserted.some((at) => !embedded.has(at))) {
    refuse(field, "given an embedded value at each U+FFFC an edit inserts");
  }
}

/**
 * Makes `edits`, which {@link validateMarkEdits} has accepted, to `text`,
 * whose container is named `container`, as the marks and unmarks that change
 * what the text holds: an edit of what the text already holds writes nothing.
 */
export function applyMarkEdits(
  doc: LoroDoc,
  text: LoroText,
  container: string,
  field: CollaborationFieldPlan,
  edits: readonly TextMarkEdit[]
): void {
  const had = held(doc, text, container, field, false);
  const wanted: RichText = {
    text: had.text,
    ranges: new Map([...had.ranges].map(([key, entry]) => [key, { ...entry, runs: [...entry.runs] }])),
    lines: new Map(had.lines),
    embeds: new Map(had.embeds)
  };
  for (const edit of edits) {
    switch (edit.kind) {
      case "range": {
        const key = rangeKey(edit.name, edit.value);
        const entry = wanted.ranges.get(key) ?? { name: edit.name, value: edit.value, runs: [] };
        const run: Run = [edit.from, edit.to];
        entry.runs = edit.set ? merged([...entry.runs, run]) : subtract(entry.runs, [run]);
        wanted.ranges.set(key, entry);
        break;
      }
      case "line":
        if (edit.value === undefined || edit.value === null) {
          wanted.lines.delete(lineKey(edit.line, edit.name));
        } else {
          wanted.lines.set(lineKey(edit.line, edit.name), { name: edit.name, line: edit.line, value: edit.value });
        }
        break;
      case "embed":
        wanted.embeds.set(edit.at, { name: edit.name, value: edit.value });
        break;
    }
  }
  writeMarks(doc, text, container, field, wanted, had);
}

/** The id of the map that holds each rich text's first line values. */
export function firstLineValuesId(doc: LoroDoc): string {
  return doc.getMap(FIRST_LINE_VALUES).id;
}

/** Whether `key`, a key of the first line values map, holds a first line value of the text `container`. */
export function isFirstLineValueOf(key: string, container: string): boolean {
  return key.startsWith(`${container}\0`);
}

/** The places in a text an offset may name. */
interface Layout {
  /** The offset of each newline. */
  readonly newlines: readonly number[];
  /** The offset of each U+FFFC. */
  readonly embeds: ReadonlySet<number>;
  /** Whether `offset` is a place between two characters of the text. */
  boundary(offset: number): boolean;
}

function layoutOf(text: string): Layout {
  const newlines: number[] = [];
  const embeds = new Set<number>();
  const inside = new Set<number>();
  let length = 0;
  for (const character of text) {
    if (character === "\n") {
      newlines.push(length);
    } else if (character === EMBED) {
      embeds.add(length);
    }
    if (character.length === 2) {
      inside.add(length + 1);
    }
    length += character.length;
  }
  return {
    newlines,
    embeds,
    boundary: (offset) => offset <= length && !inside.has(offset)
  };
}

/** The entries of the array `member` of a rich text, as objects. */
function entries(
  field: CollaborationFieldPlan,
  object: Record<string, unknown>,
  member: string
): Record<string, unknown>[] {
  const value = object[member];
  if (value === undefined) {
    return [];
  }
  if (!Array.isArray(value)) {
    refuse(field, "a rich text whose entries are arrays");
  }
  return value.map((entry: unknown) => {
    if (typeof entry !== "object" || entry === null || Array.isArray(entry)) {
      refuse(field, "a rich text whose entries are objects");
    }
    return entry as Record<string, unknown>;
  });
}

/** The name of `entry`, refused unless `names` holds it. */
function declared(
  field: CollaborationFieldPlan,
  entry: Record<string, unknown>,
  names: ReadonlySet<string> | ReadonlyMap<string, unknown>
): string {
  const name = entry.name;
  if (typeof name !== "string" || !names.has(name)) {
    refuse(field, "a rich text of the names its field declares");
  }
  return name;
}

function offset(field: CollaborationFieldPlan, entry: Record<string, unknown>, member: string): number {
  const value = entry[member];
  if (typeof value !== "number" || !Number.isSafeInteger(value) || value < 0) {
    refuse(field, "a rich text whose places are offsets");
  }
  return value;
}

/** `runs` ordered, with runs that overlap or touch joined. */
function merged(runs: readonly Run[]): Run[] {
  const sorted = [...runs].sort((left, right) => left[0] - right[0] || left[1] - right[1]);
  const joined: Run[] = [];
  for (const run of sorted) {
    const last = joined[joined.length - 1];
    if (last !== undefined && run[0] <= last[1]) {
      joined[joined.length - 1] = [last[0], Math.max(last[1], run[1])];
    } else {
      joined.push(run);
    }
  }
  return joined;
}

/** The parts of the ordered runs `from` that no run of `without` covers. */
function subtract(from: readonly Run[], without: readonly Run[]): Run[] {
  const parts: Run[] = [];
  for (const [runStart, runEnd] of from) {
    let start = runStart;
    for (const [cutStart, cutEnd] of without) {
      if (cutEnd <= start || cutStart >= runEnd) {
        continue;
      }
      if (cutStart > start) {
        parts.push([start, cutStart]);
      }
      start = Math.max(start, cutEnd);
    }
    if (start < runEnd) {
      parts.push([start, runEnd]);
    }
  }
  return parts;
}

function rangeKey(name: string, value: string): string {
  return `${RANGE}${name}/${value.replaceAll("%", "%25").replaceAll(":", "%3A")}`;
}

/** The value a range's key holds escaped, or none where no value escapes to it. */
function unescape(escaped: string): string | undefined {
  let value = "";
  let rest = escaped;
  for (let at = rest.indexOf("%"); at >= 0; at = rest.indexOf("%")) {
    value += rest.slice(0, at);
    const escape = rest.slice(at, at + 3);
    if (escape === "%25") {
      value += "%";
    } else if (escape === "%3A") {
      value += ":";
    } else {
      return undefined;
    }
    rest = rest.slice(at + 3);
  }
  return value + rest;
}

function lineKey(line: number, name: string): string {
  return `${line}\0${name}`;
}

function firstLineKey(container: string, name: string): string {
  return `${container}\0${name}`;
}

/** Orders strings by their code points, as Rust orders them. */
function codePointOrder(left: string, right: string): number {
  const leftPoints = [...left];
  const rightPoints = [...right];
  for (let index = 0; index < Math.min(leftPoints.length, rightPoints.length); index++) {
    const difference = (leftPoints[index] as string).codePointAt(0)! - (rightPoints[index] as string).codePointAt(0)!;
    if (difference !== 0) {
      return difference;
    }
  }
  return leftPoints.length - rightPoints.length;
}

const EXPANSIONS: Readonly<Record<RichTextRangeExpand, "none" | "before" | "after" | "both">> = {
  none: "none",
  start: "before",
  end: "after",
  both: "both"
};

/** The expansion of each key a document's writes have marked or unmarked. */
const configured = new WeakMap<LoroDoc, Record<string, { expand: "none" | "before" | "after" | "both" }>>();

/**
 * Gives `doc` the expansion of each key a write marks or unmarks: a range's
 * as its name declares, and a line value's and an embedded value's none. The
 * document keeps the expansion of every key it has been given, which undoing
 * a mark needs.
 */
export function configure(
  doc: LoroDoc,
  declarations: RichTextDeclarations,
  ranges: Iterable<{ readonly name: string; readonly value: string }>
): void {
  const styles = { ...configured.get(doc) };
  for (const { name, value } of ranges) {
    styles[rangeKey(name, value)] = { expand: EXPANSIONS[declarations.ranges.get(name) ?? "none"] };
  }
  for (const name of declarations.lines) {
    styles[`${LINE}${name}`] = { expand: "none" };
  }
  styles[EMBED_KEY] = { expand: "none" };
  configured.set(doc, styles);
  doc.configTextStyle(styles);
  // A key no write here has marked, such as another writer's range in text
  // an undo restores, keeps the expansion its operations hold.
  doc.configDefaultTextStyle({ expand: "none" });
}
