/**
 * Copyright (c) 2026 Scott A Dixon
 *
 * Text fields in a ProseMirror document. The application names the nodes that
 * show a text field. The plugin sends each edit of such a node to the field's
 * `TextBinding`, makes each change a binding reports in the node, and gives
 * each undo step of the editor to the order that keeps it.
 */
import {
  PLATFORM_TIMERS,
  type TextBinding,
  type TextBindingChange,
  type TextEdit,
  type TextMarkEdit,
  type TextSelection as FieldSelection,
  type Timers
} from "@clerkenwell/client";
import type { Node } from "prosemirror-model";
import {
  type Command,
  type EditorState,
  Plugin,
  PluginKey,
  type Selection,
  TextSelection,
  type Transaction
} from "prosemirror-state";
import { Mapping, ReplaceStep, Transform } from "prosemirror-transform";
import type { EditorView } from "prosemirror-view";

import { difference, FieldTexts, requireLines, withoutEmbedCharacters } from "./field.js";
import { markEdits, predictedMarks, sameMarks, showMarks, shownMarks, type TextMarksView } from "./marks.js";

export interface TextFieldsOptions {
  /**
   * The key of the text field `node` shows, or `null` for a node that shows
   * none. A node that shows a text field holds one textblock for each line of
   * the field's text, and holds no node that shows another field.
   */
  readonly field: (node: Node) => string | null;
  /**
   * The binding of the text field `key` names. The plugin asks once for each
   * field the document comes to show.
   */
  readonly binding: (key: string) => TextBinding;
  /** The timers the plugin waits for a composition's text by; the platform's when absent. */
  readonly timers?: Timers;
  /**
   * The order that keeps the editor's undo steps. Absent, the editor keeps
   * its steps in an order of its own. An application gives the order it keeps
   * its other changes in, so that one undo sequence runs across them.
   */
  readonly order?: UndoOrder;
  /**
   * How the editor shows the ranges, line values and embedded values of a
   * rich text field. Absent, a field node shows its field's text alone.
   */
  readonly marks?: TextMarksView;
}

/**
 * A place in a text field an editor shows: the key of the field, and the
 * anchors of a point or of a run's start and end, which keep to the place as
 * the field's text changes before it.
 */
export interface FieldPlace {
  readonly key: string;
  readonly start: string;
  readonly end?: string;
}

/** One undo step of an editor: the edits of one gesture, in every text field the gesture changed. */
export interface UndoStep {
  /**
   * Undoes the step's edits in each field the editor shows. Returns whether
   * the step had an edit to undo.
   */
  undo(): boolean;
  /** Redoes the edits `undo` took back. Returns whether the step had an edit to redo. */
  redo(): boolean;
}

/**
 * An order of changes that holds an editor's undo steps. The order undoes
 * the steps it holds newest first, and redoes a step before any step it undid
 * earlier.
 */
export interface UndoOrder {
  /** Takes a step the editor recorded as the newest change of the order, which leaves the order nothing to redo. */
  record(step: UndoStep): void;
  /** Whether `step` is the newest change of the order. Typing joins the step it goes on from only while it is. */
  newest(step: UndoStep): boolean;
  /** Whether the order holds a change to undo. */
  canUndo(): boolean;
  /** Whether the order holds a change to redo. */
  canRedo(): boolean;
  /** Undoes the newest change of the order. Returns whether the order had a change to undo. */
  undo(): boolean;
  /** Redoes the change the order last undid. Returns whether the order had a change to redo. */
  redo(): boolean;
}

/** A node that shows a text field, and the position of the node in its document. */
interface Shown {
  readonly key: string;
  readonly at: number;
  readonly node: Node;
}

interface FieldEdit {
  readonly key: string;
  /** The change to the field's text, or `null` for a change to its marks alone. */
  readonly change: TextEdit | null;
  /** Whether the change adds or removes a line. */
  readonly lines: boolean;
  readonly before: FieldSelection;
  readonly after: FieldSelection;
  /** The field node before the edit, and after it. */
  readonly was: Node;
  readonly is: Node;
}

/** The edits one change to the document makes to its fields. */
interface Entry {
  readonly edits: readonly FieldEdit[];
  /** The fields that held the ends of the selection before the change. */
  readonly anchor: string | null;
  readonly head: string | null;
  /** The user-interface event ProseMirror names for the change. */
  readonly event: string | undefined;
}

/**
 * A change that left the document without the field nodes it held, from the
 * document before the change to the document as it stands.
 */
interface Broken {
  readonly base: Node;
  readonly fields: readonly Shown[];
  /** The part of `base` the change replaced. */
  readonly from: number;
  readonly to: number;
  /** From positions in `base` to positions in the document as it stands. */
  readonly mapping: Mapping;
  readonly selection: Selection;
  readonly event: string | undefined;
}

interface Handle {
  owner: Owner | null;
  /** The entries the owner has sent to their bindings. */
  readonly sent: WeakSet<Entry>;
}

interface Value {
  readonly handle: Handle;
  readonly fields: readonly Shown[];
  /** Replaced whenever the application arranges the document's fields. */
  readonly arrangement: object;
  readonly entries: readonly Entry[];
  readonly broken: Broken | null;
}

/** What a transaction of the plugin's own, or one the application marks, does. */
type Meta = "arrange" | "show" | "repair";

/** What one plugin knows of the documents it serves. */
interface Fields {
  readonly texts: FieldTexts;
  readonly marks: TextMarksView | null;
  /** The nodes a document shows text fields in. */
  readonly shown: (doc: Node) => Shown[];
}

const KEY = new PluginKey<Value>("clerkenwell-text-fields");

/**
 * The place of `selection`, the state's own by default, in the text field
 * that holds both its ends, or `null` where no one field holds them. An empty
 * selection is a point, which holds to the character after it. A run's start
 * holds to the run's first character and its end to the run's last, so text
 * written at either end of the run goes outside it.
 */
export function placeOfSelection(state: EditorState, selection: Selection = state.selection): FieldPlace | null {
  const value = KEY.getState(state);
  return value?.handle.owner?.place(value, selection) ?? null;
}

/**
 * The selection of `place` in `state`, and whether a character an anchor of
 * the place holds to is deleted, in which case the selection is where the
 * character was. `null` where the editor shows no field of the place's key,
 * or where the field's history holds no character the place holds to.
 */
export function selectionOfPlace(
  state: EditorState,
  place: FieldPlace
): { readonly selection: Selection; readonly deleted: boolean } | null {
  const value = KEY.getState(state);
  return value?.handle.owner?.selection(value, state.doc, place) ?? null;
}

/** Names the undo groups of one plugin apart from every other writer's. */
const GROUP = "clerkenwell-prosemirror:";

function shownFields(doc: Node, keyOf: TextFieldsOptions["field"]): Shown[] {
  const fields: Shown[] = [];
  doc.descendants((node, at) => {
    if (!node.isBlock) return false;
    const key = keyOf(node);
    if (key === null) return true;
    requireLines(node.type);
    fields.push({ key, at, node });
    return false;
  });
  return fields;
}

function distinct(fields: Shown[]): Shown[] {
  const keys = new Set<string>();
  for (const { key } of fields) {
    if (keys.has(key)) throw new Error(`The document shows the text field ${key} twice.`);
    keys.add(key);
  }
  return fields;
}

function sameKeys(left: readonly Shown[], right: readonly Shown[]): boolean {
  return left.length === right.length && left.every((field, index) => field.key === right[index]!.key);
}

/** The key of the field whose node holds `position`. */
function holder(fields: readonly Shown[], position: number): string | null {
  const field = fields.find(({ at, node }) => at < position && position < at + node.nodeSize);
  return field?.key ?? null;
}

/** A selection of the document as a selection of the text of `field`. */
function within(texts: FieldTexts, field: Shown, selection: { anchor: number; head: number }): FieldSelection {
  return {
    anchor: texts.offsetAt(field.node, selection.anchor - field.at - 1, -1),
    head: texts.offsetAt(field.node, selection.head - field.at - 1, -1)
  };
}

/**
 * The edit of one field that takes the node `was` to the node `is`, where the
 * change to the document lies between `from` and `to` in the document of `was`.
 * `null` where the nodes show the same text and the same marks.
 */
function fieldEdit(
  fields: Fields,
  was: Shown,
  is: Shown,
  from: number,
  to: number,
  before: { anchor: number; head: number },
  after: { anchor: number; head: number }
): FieldEdit | null {
  if (was.node === is.node) return null;
  const { texts, marks } = fields;
  const text = texts.shownText(was.node);
  const next = texts.shownText(is.node);
  const edit = difference(
    text,
    next,
    texts.offsetAt(was.node, from - was.at - 1, -1),
    text.length - texts.offsetAt(was.node, to - was.at - 1, 1)
  );
  if (edit === null && (marks === null || sameMarks(shownMarks(texts, marks, was.node), shownMarks(texts, marks, is.node)))) {
    return null;
  }
  return {
    key: was.key,
    change: edit,
    lines: edit !== null && (edit.insert.includes("\n") || text.slice(edit.from, edit.to).includes("\n")),
    before: within(texts, was, before),
    after: within(texts, is, after),
    was: was.node,
    is: is.node
  };
}

/**
 * The edits of a transaction, step by step, so text between two steps stays
 * as it is. `null` where a step leaves the document without the fields of
 * `base`.
 */
function stepwise(
  tr: Transaction,
  base: readonly Shown[],
  fields: Fields,
  before: Selection,
  after: Selection
): FieldEdit[] | null {
  const edits: FieldEdit[] = [];
  let shown = base;
  let selection = { anchor: before.anchor, head: before.head };
  for (let index = 0; index < tr.steps.length; index++) {
    const last = index + 1 === tr.steps.length;
    const map = tr.mapping.maps[index]!;
    const next = fields.shown(last ? tr.doc : tr.docs[index + 1]!);
    if (!sameKeys(next, base)) return null;
    const moved = last
      ? { anchor: after.anchor, head: after.head }
      : { anchor: map.map(selection.anchor), head: map.map(selection.head) };
    let from = Infinity;
    let to = -Infinity;
    map.forEach((start, end) => {
      from = Math.min(from, start);
      to = Math.max(to, end);
    });
    if (from > to) {
      // A step that replaces nothing, such as one that changes marks or a
      // node's attributes, keeps every character and may change any field's
      // marks.
      from = 0;
      to = tr.docs[index]!.content.size;
    }
    shown.forEach((was, place) => {
      const edit = fieldEdit(fields, was, next[place]!, from, to, selection, moved);
      if (edit) edits.push(edit);
    });
    shown = next;
    selection = moved;
  }
  return edits;
}

/** The edits that take the fields of a broken document's base to `shown`. */
function whole(fields: Fields, broken: Broken, shown: readonly Shown[], after: Selection): FieldEdit[] {
  const edits: FieldEdit[] = [];
  if (broken.from > broken.to) return edits;
  broken.fields.forEach((was, place) => {
    const edit = fieldEdit(fields, was, shown[place]!, broken.from, broken.to, broken.selection, after);
    if (edit) edits.push(edit);
  });
  return edits;
}

function applied(
  tr: Transaction,
  value: Value,
  before: EditorState,
  after: EditorState,
  context: Fields
): Value {
  const unsent = value.entries.filter((entry) => !value.handle.sent.has(entry));
  const entries = unsent.length === value.entries.length ? value.entries : unsent;
  if (!tr.docChanged) return entries === value.entries ? value : { ...value, entries };
  const fields = context.shown(tr.doc);
  const meta = tr.getMeta(KEY) as Meta | undefined;
  if (meta === "arrange") {
    return { ...value, fields: distinct(fields), arrangement: {}, entries, broken: null };
  }
  if (meta === "show") return { ...value, fields, entries, broken: null };

  const start: Broken = value.broken ?? {
    base: tr.before,
    fields: value.fields,
    from: Infinity,
    to: -Infinity,
    mapping: new Mapping(),
    selection: before.selection,
    event: tr.getMeta("uiEvent") as string | undefined
  };
  const mapping = new Mapping([...start.mapping.maps]);
  let { from, to } = start;
  for (const map of tr.mapping.maps) {
    const back = mapping.invert();
    map.forEach((oldStart, oldEnd) => {
      from = Math.min(from, back.map(oldStart, -1));
      to = Math.max(to, back.map(oldEnd, 1));
    });
    mapping.appendMap(map);
  }
  const broken: Broken = { ...start, from, to, mapping };
  if (!sameKeys(fields, start.fields)) {
    if (meta === "repair") throw new Error("The document's field nodes could not be returned to their places.");
    return { ...value, fields, entries, broken };
  }
  const edits = (value.broken === null ? stepwise(tr, start.fields, context, before.selection, after.selection) : null)
    ?? whole(context, broken, fields, after.selection);
  if (edits.length === 0) return { ...value, fields, entries, broken: null };
  const entry: Entry = {
    edits,
    anchor: holder(start.fields, start.selection.anchor),
    head: holder(start.fields, start.selection.head),
    event: start.event
  };
  return { ...value, fields, entries: [...entries, entry], broken: null };
}

/**
 * The transaction that returns a broken document's field nodes to their
 * places. Each field keeps the text it held outside the part the change
 * replaced, and the first field the change reached takes the text the change
 * put in that part. Everything else the part held returns. The caret follows
 * the text the first field took; a change that leaves every field's text as
 * it was leaves the selection as it was.
 */
function repaired(texts: FieldTexts, state: EditorState, broken: Broken): Transaction {
  const { base, fields, from, to, mapping } = broken;
  const inserted = state.doc.textBetween(mapping.map(from, -1), mapping.map(to, 1), "\n", () => "");
  const touched = fields.filter((field) => field.at < to && field.at + field.node.nodeSize > from);
  const target = new Transform(base);
  let caret: number | null = null;
  for (let index = touched.length - 1; index >= 0; index--) {
    const field = touched[index]!;
    const text = texts.shownText(field.node);
    const head = index === 0 ? texts.offsetAt(field.node, from - field.at - 1, -1) : 0;
    const tail = index === touched.length - 1 ? text.length - texts.offsetAt(field.node, to - field.at - 1, 1) : 0;
    const next = text.slice(0, head) + (index === 0 ? inserted : "") + text.slice(text.length - tail);
    const edit = difference(text, next, head, tail);
    if (edit) texts.change(target, field.at, [edit]);
    if (index === 0 && target.docChanged) {
      caret = field.at + 1 + texts.positionAt(target.doc.nodeAt(field.at)!, head + inserted.length);
    }
  }
  const tr = state.tr.setMeta(KEY, "repair" satisfies Meta);
  const start = state.doc.content.findDiffStart(target.doc.content);
  if (start !== null) {
    let { a, b } = state.doc.content.findDiffEnd(target.doc.content)!;
    const overlap = start - Math.min(a, b);
    if (overlap > 0) {
      a += overlap;
      b += overlap;
    }
    tr.step(new ReplaceStep(start, a, target.doc.slice(start, b)));
  }
  tr.setSelection(
    caret === null ? broken.selection.map(tr.doc, new Mapping()) : TextSelection.near(tr.doc.resolve(caret))
  );
  return tr;
}

/**
 * Leaves a text selection on the text it was on: text a change puts at a
 * caret follows the caret, and text a change puts at either end of a selected
 * range stays outside the range.
 */
function keepSelection(tr: Transaction, selection: Selection): void {
  if (!(selection instanceof TextSelection)) return;
  const { from, to } = selection;
  const start = tr.mapping.map(from, from === to ? -1 : 1);
  const end = Math.max(start, tr.mapping.map(to, -1));
  const forward = selection.anchor <= selection.head;
  tr.setSelection(
    TextSelection.between(tr.doc.resolve(forward ? start : end), tr.doc.resolve(forward ? end : start))
  );
}

/** One undo step: an undo group of each binding it names. */
interface Step {
  readonly group: string;
  readonly keys: readonly string[];
  readonly anchor: string | null;
  readonly head: string | null;
  /** The step as the order holds it. */
  readonly held: UndoStep;
}

/** Moves the newest step of `from` that `revert` finds an edit in to `to`, and drops each newer step. */
function moved(from: UndoStep[], to: UndoStep[], revert: (step: UndoStep) => boolean): boolean {
  for (let step = from.pop(); step !== undefined; step = from.pop()) {
    if (!revert(step)) continue;
    to.push(step);
    return true;
  }
  return false;
}

/** The order an editor keeps its undo steps in when the application gives none. */
class Steps implements UndoOrder {
  private readonly done: UndoStep[] = [];
  private readonly undone: UndoStep[] = [];

  record(step: UndoStep): void {
    this.done.push(step);
    this.undone.length = 0;
  }

  newest(step: UndoStep): boolean {
    return this.done.at(-1) === step;
  }

  canUndo(): boolean {
    return this.done.length > 0;
  }

  canRedo(): boolean {
    return this.undone.length > 0;
  }

  undo(): boolean {
    return moved(this.done, this.undone, (step) => step.undo());
  }

  redo(): boolean {
    return moved(this.undone, this.done, (step) => step.redo());
  }
}

/** The typing that the next edit may join. */
interface Run {
  readonly step: Step;
  readonly key: string;
  readonly kind: "insert" | "delete" | "composition";
  /** Where the next edit of the run begins. */
  readonly caret: number;
}

interface Attached {
  readonly binding: TextBinding;
  readonly stop: () => void;
  /** Ends the composition the binding is held in. */
  release: (() => void) | null;
}

/** The plugin's side of one editor view: its bindings and the order of its undo steps. */
class Owner {
  private readonly attached = new Map<string, Attached>();
  private readonly order: UndoOrder;
  private run: Run | null = null;
  private arrangement: object | null = null;
  private groups = 0;
  /** The field whose binding is taking an edit of the editor's. */
  private sending: string | null = null;
  /** The transaction that takes what bindings report while it is set. */
  private collecting: Transaction | null = null;
  private composing = false;
  private readonly timers: Timers;
  /** The scheduled end of the hold a composition puts on the bindings. */
  private release: unknown;

  constructor(
    private readonly view: EditorView,
    private readonly options: TextFieldsOptions,
    private readonly fields: Fields,
    private readonly handle: Handle
  ) {
    this.timers = options.timers ?? PLATFORM_TIMERS;
    this.order = options.order ?? new Steps();
    this.arrange(this.value());
  }

  update(): void {
    const value = this.value();
    for (const entry of value.entries) {
      if (this.handle.sent.has(entry)) continue;
      this.handle.sent.add(entry);
      this.send(entry);
    }
    if (value.arrangement !== this.arrangement) this.arrange(value);
  }

  /** The place of `selection` in the one field of `value` that holds both its ends. */
  place(value: Value, selection: Selection): FieldPlace | null {
    const key = holder(value.fields, selection.from);
    const attached = key === null ? undefined : this.attached.get(key);
    if (key === null || holder(value.fields, selection.to) !== key || attached === undefined) return null;
    const field = value.fields.find((shown) => shown.key === key)!;
    const offset = (position: number, side: -1 | 1): number =>
      this.fields.texts.offsetAt(field.node, position - field.at - 1, side);
    const from = offset(selection.from, 1);
    const to = offset(selection.to, -1);
    const start = attached.binding.anchor(from, 1);
    return to > from ? { key, start, end: attached.binding.anchor(to, -1) } : { key, start };
  }

  /** The selection of `place` in `doc`, whose fields `value` holds. */
  selection(value: Value, doc: Node, place: FieldPlace): { selection: Selection; deleted: boolean } | null {
    const field = value.fields.find((shown) => shown.key === place.key);
    const attached = this.attached.get(place.key);
    if (field === undefined || attached === undefined) return null;
    const start = attached.binding.resolve(place.start);
    const end = place.end === undefined ? start : attached.binding.resolve(place.end);
    if (start === null || end === null) return null;
    const position = (offset: number): number => field.at + 1 + this.fields.texts.positionAt(field.node, offset);
    return {
      selection: TextSelection.create(doc, position(start.offset), position(Math.max(start.offset, end.offset))),
      deleted: start.deleted || end.deleted
    };
  }

  destroy(): void {
    this.timers.cancel(this.release);
    for (const key of [...this.attached.keys()]) this.detach(key);
    this.handle.owner = null;
  }

  /** Whether the order holds a change to undo, or to redo. */
  reverts(redo: boolean): boolean {
    return redo ? this.order.canRedo() : this.order.canUndo();
  }

  /** Has the order undo its newest change, or redo the change it last undid. */
  revert(redo: boolean): boolean {
    return redo ? this.order.redo() : this.order.undo();
  }

  /**
   * Undoes, or redoes, the edits of `step` in each field the document shows,
   * and puts the selection where the step's gesture had it. Returns whether
   * a field had an edit of the step to revert.
   */
  private reverted(step: Step, redo: boolean): boolean {
    this.run = null;
    const tr = this.view.state.tr;
    const selections = new Map<string, FieldSelection>();
    this.collecting = tr;
    try {
      for (const key of redo ? step.keys : [...step.keys].reverse()) {
        const attached = this.attached.get(key);
        const field = this.shown(tr, key);
        if (!attached || !field) continue;
        const selection = within(this.fields.texts, field, tr.selection);
        const restored = redo ? attached.binding.redo(selection) : attached.binding.undo(selection);
        if (restored) selections.set(key, restored);
      }
    } finally {
      this.collecting = null;
    }
    if (selections.size === 0) return false;
    const first = selections.keys().next().value!;
    const anchor = step.anchor !== null && selections.has(step.anchor) ? step.anchor : first;
    const head = step.head !== null && selections.has(step.head) ? step.head : first;
    tr.setSelection(TextSelection.between(
      tr.doc.resolve(this.position(tr, anchor, selections.get(anchor)!.anchor)),
      tr.doc.resolve(this.position(tr, head, selections.get(head)!.head))
    ));
    this.view.dispatch(tr.setMeta(KEY, "show" satisfies Meta).setMeta("addToHistory", false).scrollIntoView());
    return true;
  }

  /** Holds every binding's imports until the composition ends. */
  compositionStarted(): void {
    this.timers.cancel(this.release);
    if (this.composing) return;
    this.composing = true;
    this.run = null;
    for (const attached of this.attached.values()) attached.release = attached.binding.beginComposition();
  }

  /**
   * Lets the bindings import once the view has read the composed text, which
   * it does after the event that ends the composition.
   */
  compositionEnded(): void {
    this.timers.cancel(this.release);
    this.release = this.timers.schedule(() => {
      this.composing = false;
      this.run = null;
      for (const attached of this.attached.values()) {
        attached.release?.();
        attached.release = null;
      }
    }, 0);
  }

  private value(): Value {
    return KEY.getState(this.view.state)!;
  }

  /** The node that shows `key` in the document of `tr`, which changes field nodes' content alone. */
  private shown(tr: Transaction, key: string): Shown | null {
    const field = this.value().fields.find((candidate) => candidate.key === key);
    if (!field) return null;
    const at = tr.mapping.map(field.at);
    return { key, at, node: tr.doc.nodeAt(at)! };
  }

  private position(tr: Transaction, key: string, offset: number): number {
    const field = this.shown(tr, key)!;
    return field.at + 1 + this.fields.texts.positionAt(field.node, offset);
  }

  /** Attaches the fields the document shows, and brings each field node to its field's text. */
  private arrange(value: Value): void {
    this.arrangement = value.arrangement;
    const keys = new Set(value.fields.map((field) => field.key));
    for (const key of [...this.attached.keys()]) {
      if (!keys.has(key)) this.detach(key);
    }
    for (const { key } of value.fields) {
      if (!this.attached.has(key)) this.attach(key);
    }
    const tr = this.view.state.tr;
    for (let index = value.fields.length - 1; index >= 0; index--) {
      const field = value.fields[index]!;
      const { binding } = this.attached.get(field.key)!;
      const shown = this.fields.texts.shownText(field.node);
      const edit = difference(shown, binding.read(), shown.length, shown.length);
      const marks = this.marks(binding);
      if (edit) this.fields.texts.change(tr, field.at, [edit], marks === null);
      if (marks !== null) showMarks(tr, field.at, this.fields.texts, marks, binding.readMarks());
    }
    this.show(tr);
  }

  /** How the editor shows the marks of the field `binding` edits, or `null` where it shows its text alone. */
  private marks(binding: TextBinding): TextMarksView | null {
    return binding.holdsMarks ? this.fields.marks : null;
  }

  private attach(key: string): void {
    const binding = this.options.binding(key);
    const stop = binding.subscribe((reported) => this.changed(key, reported));
    this.attached.set(key, { binding, stop, release: this.composing ? binding.beginComposition() : null });
  }

  private detach(key: string): void {
    const attached = this.attached.get(key)!;
    attached.stop();
    attached.release?.();
    this.attached.delete(key);
    if (this.run?.key === key) this.run = null;
  }

  /**
   * Makes a change a binding reports in the binding's field node: its text,
   * and the marks of a rich text field.
   */
  private changed(key: string, reported: TextBindingChange): void {
    if (this.sending === key && reported.origin === "local") return;
    const attached = this.attached.get(key);
    const marks = attached === undefined ? null : this.marks(attached.binding);
    if (reported.changes.length === 0 && !(marks !== null && reported.marksChanged)) return;
    if (this.run?.key === key) this.run = null;
    const tr = this.collecting ?? this.view.state.tr;
    const field = this.shown(tr, key);
    if (!field) return;
    this.fields.texts.change(tr, field.at, reported.changes, marks === null);
    if (marks !== null) showMarks(tr, field.at, this.fields.texts, marks, attached!.binding.readMarks());
    if (tr !== this.collecting) this.show(tr);
  }

  private show(tr: Transaction): void {
    if (!tr.docChanged) return;
    keepSelection(tr, this.view.state.selection);
    this.view.dispatch(tr.setMeta(KEY, "show" satisfies Meta).setMeta("addToHistory", false));
  }

  /**
   * Sends an entry's edits to their bindings as one undo step. Typing that
   * goes on from the caret of the last edit joins that edit's step while the
   * binding still holds the step's group and the step is the newest change of
   * the order; so does every edit of one composition.
   */
  private send(entry: Entry): void {
    const edits = entry.edits.flatMap((edit) => {
      const attached = this.attached.get(edit.key);
      if (!attached) return [];
      const marks = this.markEdits(edit, attached.binding);
      return edit.change === null && marks.length === 0 ? [] : [{ ...edit, binding: attached.binding, marks }];
    });
    if (edits.length === 0) return;
    const only = edits.length === 1 ? edits[0]! : null;
    const change = only?.change ?? null;
    const kind = only === null || change === null ? null
      : this.composing ? "composition"
      : entry.event !== undefined || only.lines ? null
      : change.from === change.to ? "insert"
      : change.insert === "" ? "delete"
      : null;
    const run = this.run;
    const joins = run !== null && only !== null && change !== null && kind !== null
      && run.key === only.key && run.kind === kind
      && only.binding.group === run.step.group
      && this.order.newest(run.step.held)
      && (kind === "composition" || change.from === run.caret || (kind === "delete" && change.to === run.caret));
    let step: Step;
    if (joins) {
      step = run.step;
    } else {
      const recorded: Step = {
        group: `${GROUP}${this.groups++}`,
        keys: [...new Set(edits.map((edit) => edit.key))],
        anchor: entry.anchor,
        head: entry.head,
        held: {
          undo: () => this.reverted(recorded, false),
          redo: () => this.reverted(recorded, true)
        }
      };
      step = recorded;
      this.order.record(step.held);
    }
    this.run = null;
    for (const edit of edits) {
      this.sending = edit.key;
      try {
        edit.binding.edit({
          baseRevision: edit.binding.revision,
          changes: edit.change === null ? [] : [edit.change],
          selectionBefore: edit.before,
          selectionAfter: edit.after,
          group: step.group,
          ...(edit.marks.length > 0 ? { marks: edit.marks } : {})
        });
      } finally {
        this.sending = null;
      }
    }
    if (only !== null && change !== null && kind !== null) {
      const caret = kind === "delete" ? change.from : change.from + change.insert.length;
      this.run = { step, key: only.key, kind, caret };
    }
  }

  /**
   * The mark edits that make the binding of a rich text field hold the marks
   * the edit's field node shows, after the edit's change to the text.
   */
  private markEdits(edit: FieldEdit, binding: TextBinding): TextMarkEdit[] {
    const view = this.marks(binding);
    if (view === null) return [];
    const { texts } = this.fields;
    const is = shownMarks(texts, view, edit.is);
    return markEdits(
      texts.shownText(edit.is),
      predictedMarks(texts.shownText(edit.was), shownMarks(texts, view, edit.was), edit.change, is),
      is
    );
  }
}

function reverting(redo: boolean): Command {
  return (state, dispatch) => {
    const owner = KEY.getState(state)?.handle.owner;
    if (!owner) return false;
    return dispatch ? owner.revert(redo) : owner.reverts(redo);
  };
}

/**
 * Undoes the newest change of the order that keeps the editor's undo steps.
 * In the editor's own order that change is the editor's newest undo step that
 * still has an edit to undo: the local writer's last group of edits, in every
 * text field the step changed. Another writer's changes stay.
 *
 * An editor of text fields binds its undo and redo keys to `undo` and `redo`.
 * The fields take an undo of `prosemirror-history` as a new edit.
 */
export const undo: Command = reverting(false);

/** Redoes the change the order last undid. */
export const redo: Command = reverting(true);

/**
 * Marks `tr` as the application's arrangement of the document's field nodes.
 * Such a transaction adds, removes and moves field nodes. The plugin sends no
 * change of the transaction to a text field, binds each field the document
 * comes to show, and brings every field node to the text its field holds.
 *
 * A transaction without the mark changes the text of the fields the document
 * shows and leaves each field node in its place.
 */
export function arrangeFields(tr: Transaction): Transaction {
  return tr.setMeta(KEY, "arrange" satisfies Meta);
}

/**
 * A plugin that shows text fields in an editor's document. One plugin serves
 * one editor view.
 *
 * A node the application names shows a text field: each line of the field's
 * text is a textblock in the node. The plugin sends the editor's edits of the
 * node to the field's binding, and makes the changes the binding reports in
 * the node, leaving the selection on the text it was on. One document shows
 * any number of fields, of one replica or of several. A field takes the
 * text of its node's lines. A rich text field also takes the ranges, line
 * values and embedded values its node shows by `marks`, and its node shows
 * those the field holds; a node that shows an embedded value is a U+FFFC of
 * the text. Any other mark or inline node reaches no field. A paste drops
 * each U+FFFC of the text it inserts, which stands for an object the
 * clipboard does not carry.
 *
 * An edit that reaches into several field nodes changes each field: each
 * keeps the text the edit left it, and the first takes the text the edit
 * inserted. The field nodes stay in their places, as does everything between
 * them.
 *
 * Consecutive typing is one undo step, and so is one composition, one paste
 * and one edit of several fields. The browser's undo and redo input run
 * `undo` and `redo`. While the editor composes text, the bindings of its
 * fields hold their imports.
 *
 * The plugin dispatches a transaction while the editor view is constructed,
 * which brings each field node to its field's text. A `dispatchTransaction`
 * prop reaches the view as its `this` for that transaction.
 */
export function textFields(options: TextFieldsOptions): Plugin {
  const handle: Handle = { owner: null, sent: new WeakSet() };
  const marks = options.marks ?? null;
  const fields: Fields = {
    texts: new FieldTexts((node) => marks !== null && !node.isText && marks.embedded(node) !== null),
    marks,
    shown: (doc: Node): Shown[] => shownFields(doc, options.field)
  };
  return new Plugin<Value>({
    key: KEY,
    state: {
      init: (_config, state) => ({
        handle,
        fields: distinct(fields.shown(state.doc)),
        arrangement: {},
        entries: [],
        broken: null
      }),
      apply: (tr, value, before, after) => applied(tr, value, before, after, fields)
    },
    appendTransaction: (_transactions, _before, state) => {
      const broken = KEY.getState(state)?.broken;
      return broken ? repaired(fields.texts, state, broken) : null;
    },
    view: (view) => {
      if (handle.owner) throw new Error("A text fields plugin serves one editor view.");
      const owner = new Owner(view, options, fields, handle);
      handle.owner = owner;
      return { update: () => owner.update(), destroy: () => owner.destroy() };
    },
    props: {
      transformPasted: withoutEmbedCharacters,
      handleDOMEvents: {
        compositionstart: () => {
          handle.owner?.compositionStarted();
          return false;
        },
        compositionend: () => {
          handle.owner?.compositionEnded();
          return false;
        },
        beforeinput: (view, event) => {
          const command = event.inputType === "historyUndo" ? undo
            : event.inputType === "historyRedo" ? redo
            : null;
          if (!command || !view.editable) return false;
          event.preventDefault();
          return command(view.state, view.dispatch);
        }
      }
    }
  });
}
