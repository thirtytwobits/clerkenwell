/**
 * Copyright (c) 2026 Scott A Dixon
 *
 * The Tauri transport's entry point exports exactly the names its record
 * declares, names nothing after Loro, and exports no Loro type.
 */
import assert from "node:assert/strict";
import test from "node:test";
import path from "node:path";
import { fileURLToPath } from "node:url";

import {
  assertRecordedPublicApi,
  namesAfterLoro,
  packagesNamedByExports
} from "../../client/tests/support/public-api.js";

test("the Tauri transport exports exactly what public-api.json records", () => {
  assertRecordedPublicApi(path.resolve(path.dirname(fileURLToPath(import.meta.url)), ".."));
});

test("no type the Tauri transport exports names a loro-crdt type", () => {
  const named = packagesNamedByExports(path.resolve(path.dirname(fileURLToPath(import.meta.url)), ".."));
  assert.equal(named.has("loro-crdt"), false, [...named].join(", "));
});

test("nothing the Tauri transport exports is named after Loro", () => {
  assert.deepEqual(namesAfterLoro(path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..")), []);
});
