/**
 * Copyright (c) 2026 Scott A Dixon
 *
 * Checks the TypeScript packages as a consumer receives them. Builds and packs
 * each, lints the tarballs with publint and arethetypeswrong, installs them
 * into an empty project, imports every entry point under plain Node, and
 * typechecks two consumers under NodeNext resolution, checking every
 * declaration file they load: a Node command-line tool using the client, and a
 * web application using every entry point. It also starts a replica, and
 * types in an editor of text fields, in Chromium under Vite's dev server and
 * production build. The tarballs stay in the directory the first argument
 * names; otherwise they are removed.
 */
import { execFileSync } from "node:child_process";
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { checkViteConsumer } from "./vite-check.mjs";

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../..");
const bin = (name) => path.join(root, "node_modules", ".bin", name);
const manifest = (directory) => JSON.parse(readFileSync(path.join(root, directory, "package.json"), "utf8"));

const PACKAGES = [
  "clients/typescript/client",
  "clients/typescript/react",
  "clients/typescript/tauri",
  "clients/typescript/prosemirror"
];
const ENTRY_POINTS = [
  "@clerkenwell/client",
  "@clerkenwell/client/replica",
  "@clerkenwell/react",
  "@clerkenwell/tauri",
  "@clerkenwell/prosemirror"
];

function run(command, args, cwd) {
  execFileSync(command, args, { cwd, stdio: "inherit" });
}

const work = mkdtempSync(path.join(tmpdir(), "clerkenwell-package-check-"));
const packs = process.argv[2] ? path.resolve(process.argv[2]) : work;
mkdirSync(packs, { recursive: true });
try {
  const tarballs = [];
  for (const directory of PACKAGES) {
    run("npm", ["run", "build"], path.join(root, directory));
    const packed = execFileSync(
      "npm",
      ["pack", "--ignore-scripts", "--json", "--pack-destination", packs],
      { cwd: path.join(root, directory), encoding: "utf8" }
    );
    tarballs.push(path.join(packs, JSON.parse(packed)[0].filename));
  }

  for (const tarball of tarballs) {
    run(bin("publint"), ["run", tarball, "--strict"], root);
    run(bin("attw"), [tarball, "--profile", "esm-only"], root);
  }

  // The consumer installs what the packages declare, plus the versions this
  // workspace develops against for React, ProseMirror and the Node and React
  // types.
  const workspace = manifest(".").devDependencies;
  const react = manifest("clients/typescript/react").devDependencies;
  const prosemirror = manifest("clients/typescript/prosemirror").devDependencies;
  const consumer = path.join(work, "consumer");
  mkdirSync(consumer);
  writeFileSync(
    path.join(consumer, "package.json"),
    JSON.stringify({ name: "consumer", private: true, type: "module" }, null, 2)
  );
  run(
    "npm",
    [
      "install",
      "--no-audit",
      "--no-fund",
      "--prefer-offline",
      ...tarballs,
      `react@${react.react}`,
      `react-dom@${react["react-dom"]}`,
      `@types/react@${react["@types/react"]}`,
      `@types/node@${workspace["@types/node"]}`,
      ...Object.entries(prosemirror).map(([name, version]) => `${name}@${version}`)
    ],
    consumer
  );

  for (const entry of ENTRY_POINTS) {
    const names = execFileSync(
      "node",
      ["--input-type=module", "-e", `console.log(Object.keys(await import(${JSON.stringify(entry)})).length)`],
      { cwd: consumer, encoding: "utf8" }
    );
    if (Number(names) === 0) {
      throw new Error(`${entry} imports under Node but exports nothing.`);
    }
  }

  const consumers = {
    cli: { entries: ["@clerkenwell/client", "@clerkenwell/client/replica"], lib: ["ES2023"], types: ["node"] },
    web: { entries: ENTRY_POINTS, lib: ["ES2023", "DOM"], types: [] }
  };
  for (const [name, { entries, lib, types }] of Object.entries(consumers)) {
    const source = entries.map((entry, index) => `import * as entry${index} from ${JSON.stringify(entry)};`);
    source.push(`export const entries = [${entries.map((_, index) => `entry${index}`).join(", ")}];`);
    writeFileSync(path.join(consumer, `${name}.ts`), `${source.join("\n")}\n`);
    writeFileSync(
      path.join(consumer, `tsconfig.${name}.json`),
      JSON.stringify(
        {
          compilerOptions: {
            target: "ES2022",
            module: "NodeNext",
            moduleResolution: "NodeNext",
            lib,
            types,
            strict: true,
            noEmit: true,
            skipLibCheck: false
          },
          files: [`${name}.ts`]
        },
        null,
        2
      )
    );
    run(bin("tsc"), ["-p", `tsconfig.${name}.json`], consumer);
  }
  await checkViteConsumer(consumer);
  console.log(
    "The packages install and typecheck, and the replica and the editor run under Vite development and production."
  );
} finally {
  rmSync(work, { recursive: true, force: true });
}
