/**
 * Copyright (c) 2026 Scott A Dixon
 *
 * An editor with no DOM, the document of two notes it shows, and the gestures
 * of a person at its keyboard.
 */
import type { TextBinding, Timers } from "@clerkenwell/client";
import { textFields } from "@clerkenwell/prosemirror";
import { deleteSelection, joinBackward, splitBlock } from "prosemirror-commands";
import { Fragment, type Node, Schema, Slice } from "prosemirror-model";
import { EditorState, type Plugin, type PluginView, TextSelection, type Transaction } from "prosemirror-state";
import type { EditorView } from "prosemirror-view";

import { noteDocument } from "../../../client/tests/support/plans.js";
import { noteReplica, type NoteReplica } from "../../../client/tests/support/replicas.js";

/**
 * A document of headings and field nodes. A field node holds a paragraph for
 * each line of its field. A paragraph holds text, which may be strong, and
 * mentions, which are no text.
 */
export const schema = new Schema({
  nodes: {
    doc: { content: "(heading | field)+" },
    heading: { content: "text*" },
    field: { content: "paragraph+", attrs: { key: {} } },
    paragraph: { content: "inline*" },
    mention: { group: "inline", inline: true },
    text: { group: "inline" }
  },
  marks: { strong: {} }
});

export const fieldKey = (node: Node): string | null =>
  node.type.name === "field" ? (node.attrs.key as string) : null;

export function paragraph(text: string): Node {
  return schema.node("paragraph", null, text ? schema.text(text) : []);
}

/** A field node that shows `key`, holding `lines`. */
export function fieldNode(key: string, ...lines: string[]): Node {
  return schema.node("field", { key }, lines.map(paragraph));
}

export function heading(text: string): Node {
  return schema.node("heading", null, schema.text(text));
}

/**
 * The part of ProseMirror's `EditorView` a plugin sees, over a real
 * `EditorState`. `dispatch` does what the view's does: it applies the
 * transaction, with the transactions plugins append, and calls each plugin
 * view's `update` with the state before. `event` hands a DOM event to the
 * plugins' handlers.
 */
export class Editor {
  state: EditorState;
  /** Whether the view is composing, as `EditorView.composing` reports. */
  composing = false;
  readonly editable = true;
  private readonly views: PluginView[] = [];

  constructor(doc: Node, plugins: readonly Plugin[]) {
    this.state = EditorState.create({ doc, plugins: [...plugins] });
    for (const plugin of plugins) {
      const view = plugin.spec.view?.(this.view);
      if (view) this.views.push(view);
    }
  }

  get view(): EditorView {
    return this as unknown as EditorView;
  }

  readonly dispatch = (tr: Transaction): void => {
    const before = this.state;
    this.state = this.state.apply(tr);
    for (const view of this.views) view.update?.(this.view, before);
  };

  event(name: "compositionstart" | "compositionend" | "beforeinput", event: object = {}): void {
    for (const plugin of this.state.plugins) {
      const handlers = plugin.props.handleDOMEvents as
        | Record<string, ((view: EditorView, event: object) => boolean | void) | undefined>
        | undefined;
      handlers?.[name]?.call(plugin, this.view, event);
    }
  }

  destroy(): void {
    for (const view of this.views) view.destroy?.();
  }

  private field(key: string): { node: Node; at: number } {
    let found: { node: Node; at: number } | null = null;
    this.state.doc.descendants((node, at) => {
      if (fieldKey(node) === key) found = { node, at };
      return found === null;
    });
    if (found === null) throw new Error(`The document shows no field ${key}.`);
    return found;
  }

  /** The keys of the field nodes the document holds, in order. */
  fields(): string[] {
    const keys: string[] = [];
    this.state.doc.descendants((node) => {
      const key = fieldKey(node);
      if (key !== null) keys.push(key);
      return key === null;
    });
    return keys;
  }

  /** The text the field node of `key` shows: its paragraphs, joined by newlines. */
  shown(key: string): string {
    const lines: string[] = [];
    this.field(key).node.forEach((line) => lines.push(line.textContent));
    return lines.join("\n");
  }

  /** The document position of `offset` in the text the field node of `key` shows. */
  position(key: string, offset: number): number {
    const { node, at } = this.field(key);
    let remaining = offset;
    let start = at + 1;
    for (let index = 0; index < node.childCount; index++) {
      const line = node.child(index);
      if (remaining <= line.content.size) return start + 1 + remaining;
      remaining -= line.content.size + 1;
      start += line.nodeSize;
    }
    throw new Error(`${key} shows no offset ${offset}.`);
  }

  /** Where the selection's ends are in the text the field node of `key` shows. */
  selection(key: string): { anchor: number; head: number } {
    const { node, at } = this.field(key);
    const offset = (position: number): number =>
      node.textBetween(0, Math.min(Math.max(position - at - 1, 0), node.content.size), "\n").length;
    return { anchor: offset(this.state.selection.anchor), head: offset(this.state.selection.head) };
  }

  /** Puts the caret at `anchor` in the field of `key`, or selects from there to `head` in the field of `headKey`. */
  select(key: string, anchor: number, head = anchor, headKey = key): void {
    this.dispatch(this.state.tr.setSelection(
      TextSelection.create(this.state.doc, this.position(key, anchor), this.position(headKey, head))
    ));
  }

  /** Types `text` a character at a time, each as the view's text input does. */
  type(text: string): void {
    for (const character of text) {
      const { from, to } = this.state.selection;
      this.dispatch(this.state.tr.insertText(character, from, to));
    }
  }

  /** Backspace: removes the selection, the character before the caret, or the break before the caret's paragraph. */
  backspace(): void {
    if (deleteSelection(this.state, this.dispatch) || joinBackward(this.state, this.dispatch)) return;
    const { from } = this.state.selection;
    this.dispatch(this.state.tr.delete(from - 1, from));
  }

  /** Enter. */
  enter(): void {
    splitBlock(this.state, this.dispatch);
  }

  /** Pastes `lines` as paragraphs over the selection, as the view's paste does. */
  paste(...lines: string[]): void {
    const { schema } = this.state;
    const paragraphs = lines.map((text) => schema.node("paragraph", null, text === "" ? [] : [schema.text(text)]));
    let slice = new Slice(Fragment.fromArray(paragraphs), 1, 1);
    for (const plugin of this.state.plugins) slice = plugin.props.transformPasted?.call(plugin, slice, this.view, false) ?? slice;
    this.dispatch(this.state.tr.replaceSelection(slice).setMeta("paste", true).setMeta("uiEvent", "paste"));
  }
}

/** Two writers of one note: the replica an editor edits and another writer's replica. */
export interface Writers {
  readonly local: NoteReplica;
  readonly remote: NoteReplica;
}

export function writers(body: string, summary = "Summary"): Writers {
  const seed = noteReplica({ ...noteDocument(), body, summary });
  return { local: seed.fork(), remote: seed.fork() };
}

/** Each writer takes what the other holds. */
export function exchange({ local, remote }: Writers): void {
  remote.importUpdateBase64(local.exportUpdateBase64());
  local.importUpdateBase64(remote.exportUpdateBase64());
}

/** An editor of `doc` whose field nodes show `bindings` by key, and which waits by `timers`. */
export function editorOf(doc: Node, bindings: Readonly<Record<string, TextBinding>>, timers?: Timers): Editor {
  return new Editor(doc, [
    textFields({
      field: fieldKey,
      binding: (key) => {
        const binding = bindings[key];
        if (!binding) throw new Error(`No binding for ${key}.`);
        return binding;
      },
      ...(timers ? { timers } : {})
    })
  ]);
}

/** A document of `nodes`. */
export function docOf(...nodes: Node[]): Node {
  return schema.node("doc", null, nodes);
}
