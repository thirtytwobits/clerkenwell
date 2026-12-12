/**
 * Copyright (c) 2026 Scott A Dixon
 *
 * The text of a field node. A field node holds one textblock for each line of
 * its field's text, and the text is the lines joined by a newline. A node
 * that shows an embedded value is a U+FFFC of the text. An offset counts
 * UTF-16 code units of that text. A position counts from the start of the
 * field node's content.
 */
import type { TextEdit } from "@clerkenwell/client";
import { type ContentMatch, Fragment, type Node, type NodeType, Slice } from "prosemirror-model";
import type { Transform } from "prosemirror-transform";

/** The character an embedded value is in a field's text. */
export const EMBED = "\uFFFC";

/** `slice` without a U+FFFC in its text. */
export function withoutEmbedCharacters(slice: Slice): Slice {
  const content = withoutEmbeds(slice.content);
  return content === slice.content ? slice : new Slice(content, slice.openStart, slice.openEnd);
}

function withoutEmbeds(fragment: Fragment): Fragment {
  let changed = false;
  const nodes: Node[] = [];
  fragment.forEach((node) => {
    if (node.isText) {
      const text = node.text!.split(EMBED).join("");
      if (text !== node.text) changed = true;
      if (text !== "") nodes.push(text === node.text ? node : node.type.schema.text(text, node.marks));
      return;
    }
    const content = withoutEmbeds(node.content);
    if (content !== node.content) changed = true;
    nodes.push(content === node.content ? node : node.copy(content));
  });
  return changed ? Fragment.fromArray(nodes) : fragment;
}

interface Line {
  /** The position of the line's node. */
  readonly at: number;
  /** The offset of the line's first character. */
  readonly offset: number;
  readonly length: number;
}

interface FieldText {
  readonly text: string;
  readonly lines: readonly Line[];
}

const lineHolders = new WeakSet<NodeType>();

/** Refuses a node type whose content admits a node that is no textblock. */
export function requireLines(type: NodeType): void {
  if (lineHolders.has(type)) return;
  const seen = new Set<ContentMatch>();
  const pending = [type.contentMatch];
  for (let match = pending.pop(); match !== undefined; match = pending.pop()) {
    if (seen.has(match)) continue;
    seen.add(match);
    for (let index = 0; index < match.edgeCount; index++) {
      const edge = match.edge(index);
      if (!edge.type.isTextblock) {
        throw new Error(
          `A text field's node holds textblocks alone, and ${type.name} admits ${edge.type.name}.`
        );
      }
      pending.push(edge.next);
    }
  }
  lineHolders.add(type);
}

/** The index of the last line whose `measure` is at most `limit`. */
function lineAt(lines: readonly Line[], measure: "at" | "offset", limit: number): number {
  let low = 0;
  let high = lines.length - 1;
  while (low < high) {
    const middle = (low + high + 1) >> 1;
    if (lines[middle]![measure] <= limit) low = middle;
    else high = middle - 1;
  }
  return low;
}

const isHighSurrogate = (unit: number): boolean => unit >= 0xd800 && unit <= 0xdbff;
const isLowSurrogate = (unit: number): boolean => unit >= 0xdc00 && unit <= 0xdfff;

function splitsCharacter(text: string, index: number): boolean {
  return index > 0 && index < text.length
    && isHighSurrogate(text.charCodeAt(index - 1)) && isLowSurrogate(text.charCodeAt(index));
}

/**
 * The text of field nodes, where `embeds` says which inline nodes show an
 * embedded value.
 */
export class FieldTexts {
  private readonly texts = new WeakMap<Node, FieldText>();

  constructor(readonly embeds: (node: Node) => boolean) {}

  /** The length `node`, an inline node, takes of a line's text. */
  private width(node: Node): number {
    return node.isText ? node.nodeSize : this.embeds(node) ? 1 : 0;
  }

  private lineText(line: Node): string {
    let text = "";
    line.descendants((node) => {
      if (node.isText) text += node.text;
      else if (this.embeds(node)) text += EMBED;
    });
    return text;
  }

  private textOf(field: Node): FieldText {
    let held = this.texts.get(field);
    if (held === undefined) {
      const lines: Line[] = [];
      const parts: string[] = [];
      let offset = 0;
      field.forEach((line, at) => {
        const text = this.lineText(line);
        lines.push({ at, offset, length: text.length });
        parts.push(text);
        offset += text.length + 1;
      });
      held = { text: parts.join("\n"), lines };
      this.texts.set(field, held);
    }
    return held;
  }

  /** The text a field node shows. */
  shownText(field: Node): string {
    return this.textOf(field).text;
  }

  /**
   * Calls `visit` with each inline node of `field` that takes part of its
   * text: a text node, or a node that shows an embedded value. `offset` is
   * the offset of the node's first character, `width` the length the node
   * takes of the text and `position` the node's position in the field node's
   * content.
   */
  characters(field: Node, visit: (node: Node, offset: number, width: number, position: number) => void): void {
    for (const [index, line] of this.textOf(field).lines.entries()) {
      let offset = line.offset;
      field.child(index).descendants((node, start) => {
        const width = this.width(node);
        if (width > 0) {
          visit(node, offset, width, line.at + 1 + start);
          offset += width;
        }
      });
    }
  }

  /**
   * The offset of `position` in the text of `field`. A position between two
   * lines is the end of the line before it where `side` is negative, and the
   * start of the line after it otherwise. A position outside the field node's
   * content is the nearer end of the text.
   */
  offsetAt(field: Node, position: number, side: -1 | 1): number {
    const { text, lines } = this.textOf(field);
    if (position <= 0 || lines.length === 0) return 0;
    if (position >= field.content.size) return text.length;
    const index = lineAt(lines, "at", position);
    const line = lines[index]!;
    if (position === line.at) return side < 0 ? line.offset - 1 : line.offset;
    const node = field.child(index);
    const inner = Math.min(position - line.at - 1, node.content.size);
    let count = 0;
    node.nodesBetween(0, inner, (child, start) => {
      count += Math.min(this.width(child), inner - start);
    });
    return line.offset + count;
  }

  /** The position of `offset` in the text of `field`: the first of the positions that share the offset. */
  positionAt(field: Node, offset: number): number {
    const { lines } = this.textOf(field);
    if (lines.length === 0) return 0;
    const index = lineAt(lines, "offset", offset);
    const line = lines[index]!;
    const node = field.child(index);
    let remaining = Math.min(Math.max(offset - line.offset, 0), line.length);
    let inner = 0;
    if (remaining > 0) {
      let found = false;
      node.descendants((child, start) => {
        if (found) return false;
        const width = this.width(child);
        if (width > 0) {
          if (remaining <= width) {
            inner = start + remaining;
            found = true;
          } else {
            remaining -= width;
          }
        }
        return !found;
      });
    }
    return line.at + 1 + inner;
  }

  /**
   * Makes `changes` in the field node at document position `at`. The changes
   * are ordered ranges of the text the node shows that do not overlap. A
   * newline a change inserts splits a line, and a newline a change removes
   * joins two. Inserted text takes the marks at its place where `inherit`,
   * and none otherwise; a U+FFFC it holds is text.
   */
  change(transform: Transform, at: number, changes: readonly TextEdit[], inherit = true): void {
    for (let index = changes.length - 1; index >= 0; index--) {
      const { from, to, insert } = changes[index]!;
      if (to > from) {
        const field = fieldAt(transform, at);
        transform.delete(at + 1 + this.positionAt(field, from), at + 1 + this.positionAt(field, to));
      }
      if (insert.length > 0) this.insertText(transform, at, from, insert, inherit);
    }
  }

  private insertText(transform: Transform, at: number, offset: number, text: string, inherit: boolean): void {
    const field = fieldAt(transform, at);
    const { schema } = field.type;
    const lines = text.split("\n");
    if (field.childCount === 0) {
      const type = field.type.contentMatch.defaultType;
      if (!type) throw new Error(`A ${field.type.name} node holds no line.`);
      transform.insert(
        at + 1,
        Fragment.fromArray(lines.map((line) => type.create(null, line ? schema.text(line) : null)))
      );
      return;
    }
    let position = at + 1 + this.positionAt(field, offset);
    lines.forEach((line, index) => {
      if (index > 0) {
        transform.split(position);
        position += 2;
      }
      if (line) {
        transform.insert(
          position,
          schema.text(line, inherit ? transform.doc.resolve(position).marks() : null)
        );
        position += line.length;
      }
    });
  }
}

/**
 * The edit that takes `before` to `after`, or `null` where they are equal.
 * The caller knows the change left the first `head` and the last `tail` code
 * units of `before` alone: the edit keeps those and, between them, whatever
 * else the two texts share at either end. The edit splits no character.
 */
export function difference(before: string, after: string, head: number, tail: number): TextEdit | null {
  if (before === after) return null;
  const shared = Math.min(before.length, after.length);
  const sameAtStart = (index: number): boolean => before.charCodeAt(index) === after.charCodeAt(index);
  const sameAtEnd = (index: number): boolean =>
    before.charCodeAt(before.length - 1 - index) === after.charCodeAt(after.length - 1 - index);
  let prefix = 0;
  let suffix = 0;
  while (prefix < Math.min(head, shared) && sameAtStart(prefix)) prefix++;
  while (suffix < Math.min(tail, shared - prefix) && sameAtEnd(suffix)) suffix++;
  while (prefix + suffix < shared && sameAtStart(prefix)) prefix++;
  while (prefix + suffix < shared && sameAtEnd(suffix)) suffix++;
  while (prefix > 0 && (splitsCharacter(before, prefix) || splitsCharacter(after, prefix))) prefix--;
  while (
    suffix > 0
    && (splitsCharacter(before, before.length - suffix) || splitsCharacter(after, after.length - suffix))
  ) suffix--;
  return { from: prefix, to: before.length - suffix, insert: after.slice(prefix, after.length - suffix) };
}

function fieldAt(transform: Transform, at: number): Node {
  const field = transform.doc.nodeAt(at);
  if (field === null) throw new Error(`The document holds no node at ${at}.`);
  return field;
}
