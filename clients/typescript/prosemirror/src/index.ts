/**
 * Copyright (c) 2026 Scott A Dixon
 *
 * ProseMirror binding for `@clerkenwell/client`'s text fields.
 */
export type { TextMarksView } from "./marks.js";
export {
  arrangeFields,
  placeOfSelection,
  redo,
  selectionOfPlace,
  textFields,
  undo,
  type FieldPlace,
  type TextFieldsOptions,
  type UndoOrder,
  type UndoStep
} from "./plugin.js";
