/**
 * Copyright (c) 2026 Scott A Dixon
 *
 * The typechecker holds Tauri's own module to what the transport calls of it.
 */
import assert from "node:assert/strict";
import test from "node:test";

import type * as tauri from "@tauri-apps/api/core";
import { TAURI_PLUGIN, type TauriCore } from "@clerkenwell/tauri";

/** `true` only while `@tauri-apps/api/core` is a `TauriCore`. */
const fits: typeof tauri extends TauriCore ? true : never = true;

test("the module @tauri-apps/api/core is what the transport calls", () => {
  assert.equal(fits, true);
});

test("the transport names the plugin by the name its crate registers", () => {
  assert.equal(TAURI_PLUGIN, "clerkenwell-tauri");
});
