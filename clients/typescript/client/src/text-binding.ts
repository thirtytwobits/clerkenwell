/**
 * Copyright (c) 2026 Scott A Dixon
 *
 * Editor-facing text transactions. Positions are UTF-16 offsets in the base view.
 */
export interface TextEdit {
  readonly from: number;
  readonly to: number;
  readonly insert: string;
}

export interface TextSelection {
  readonly anchor: number;
  readonly head: number;
  readonly affinity?: -1 | 1;
}

/** A range over a rich text: a run of its characters that carries a value. */
export interface TextRange {
  readonly name: string;
  readonly value: string;
  readonly from: number;
  readonly to: number;
}

/** A value of one line of a rich text, the first line's 0. */
export interface TextLineValue {
  readonly name: string;
  readonly line: number;
  readonly value: unknown;
}

/** A value embedded in a rich text, at the place of a U+FFFC. */
export interface TextEmbed {
  readonly name: string;
  readonly at: number;
  readonly value: unknown;
}

/**
 * The ranges, line values and embedded values of a rich text, each in the
 * order of its place.
 */
export interface TextMarks {
  readonly ranges: readonly TextRange[];
  readonly lines: readonly TextLineValue[];
  readonly embeds: readonly TextEmbed[];
}

/**
 * A change to a rich text's marks, at places in the text an edit leaves:
 * setting or clearing a range over a run of characters, giving a line a value
 * or removing it with `null`, or embedding a value at a U+FFFC.
 */
export type TextMarkEdit =
  | {
    readonly kind: "range";
    readonly name: string;
    readonly value: string;
    readonly from: number;
    readonly to: number;
    readonly set: boolean;
  }
  | { readonly kind: "line"; readonly name: string; readonly line: number; readonly value: unknown }
  | { readonly kind: "embed"; readonly name: string; readonly at: number; readonly value: unknown };

/** The place an anchor names in its text now. */
export interface TextPlace {
  /** The place's UTF-16 offset. */
  readonly offset: number;
  /**
   * Whether the character the anchor holds to is deleted. The place is then
   * where the character was.
   */
  readonly deleted: boolean;
}

export interface TextBindingChange {
  readonly revision: number;
  readonly changes: readonly TextEdit[];
  readonly origin: "local" | "remote" | "history";
  readonly available: boolean;
  /** Whether the text's marks may have changed; {@link TextBinding.readMarks} reads them. */
  readonly marksChanged: boolean;
}

export interface TextBinding {
  readonly revision: number;
  readonly available: boolean;
  /** Whether the field holds marks: whether it is a rich text field. */
  readonly holdsMarks: boolean;
  /**
   * The undo group an edit joins by naming it. `null` where the next edit
   * starts an undo group whatever it names.
   */
  readonly group: string | null;
  /** Initial attachment and explicit capture only; edits are delivered as ranges. */
  read(): string;
  /** The marks of a rich text field; a plain text field has none. */
  readMarks(): TextMarks;
  subscribe(listener: (change: TextBindingChange) => void): () => void;
  edit(input: {
    baseRevision: number;
    changes: readonly TextEdit[];
    selectionBefore: TextSelection;
    selectionAfter: TextSelection;
    /** Consecutive typing shares a group; paste/composition use distinct groups. */
    group: string;
    /**
     * Changes to a rich text's marks, made after `changes` and at places in
     * the text they leave. Each U+FFFC `changes` insert into a field that
     * embeds values needs an embedded value.
     */
    marks?: readonly TextMarkEdit[];
  }): void;
  undo(selection: TextSelection): TextSelection | null;
  redo(selection: TextSelection): TextSelection | null;
  /** Imports wait until the composing view has committed or cancelled its edit. */
  beginComposition(): () => void;
  /**
   * An anchor at `offset`, holding to the character before the place (`-1`)
   * or after it (`1`). Text inserted at the place goes on the other side of
   * the anchor. At the start of the text an anchor that holds before stays at
   * the start, and at the end one that holds after stays at the end. The
   * anchor resolves after edits before it, in any replica of the document's
   * history, in either language.
   */
  anchor(offset: number, affinity: -1 | 1): string;
  /**
   * The place `anchor` names now, or `null` when the document's history holds
   * no character the anchor holds to: an anchor made in another incarnation
   * of the document. An anchor of another text is refused.
   */
  resolve(anchor: string): TextPlace | null;
}

/** Validate the complete transaction before mutating the replica. */
export function validateTextEdits(
  length: number,
  changes: readonly TextEdit[],
  selectionBefore: TextSelection,
  selectionAfter: TextSelection
): void {
  let previousEnd = 0;
  let nextLength = length;
  for (const change of changes) {
    if (!Number.isInteger(change.from) || !Number.isInteger(change.to)
      || change.from < previousEnd || change.to < change.from || change.to > length) {
      throw new Error("Text edits must be ordered, non-overlapping ranges in the base view.");
    }
    previousEnd = change.to;
    nextLength += change.insert.length - (change.to - change.from);
  }
  for (const [selection, size] of [[selectionBefore, length], [selectionAfter, nextLength]] as const) {
    if (![selection.anchor, selection.head].every((offset) =>
      Number.isInteger(offset) && offset >= 0 && offset <= size)) {
      throw new Error("Text selection is outside the document.");
    }
  }
}
