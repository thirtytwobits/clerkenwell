/**
 * Copyright (c) 2026 Scott A Dixon
 *
 * The ProseMirror binding's entry point exports exactly the names its record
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

const directory = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");

test("the ProseMirror binding exports exactly what public-api.json records", () => {
  assertRecordedPublicApi(directory);
});

test("no type the ProseMirror binding exports names a loro-crdt type", () => {
  const named = packagesNamedByExports(directory);
  assert.equal(named.has("loro-crdt"), false, [...named].join(", "));
});

test("nothing the ProseMirror binding exports is named after Loro", () => {
  assert.deepEqual(namesAfterLoro(directory), []);
});
