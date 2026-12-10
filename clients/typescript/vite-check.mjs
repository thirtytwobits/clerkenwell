/**
 * Exercises the installed packages in Chromium with Vite's default client
 * configuration: a replica, and an editor a person types in.
 */
import assert from "node:assert/strict";
import { copyFile } from "node:fs/promises";
import path from "node:path";
import { chromium } from "playwright-core";
import { build, createServer, preview } from "vite";

const PAGES = ["index.html", "editor.html"];

/**
 * Types, pastes, undoes and composes in a ProseMirror editor that shows the
 * bodies of two notes through `@clerkenwell/prosemirror`. After each gesture
 * the editor and the notes' text fields hold the same text.
 */
async function checkEditor(page) {
  const agree = async (key, expected) => {
    assert.deepEqual(await page.evaluate((field) => window.editor.read(field), key), {
      shown: expected,
      held: expected
    });
  };
  const select = (...selection) => page.evaluate((args) => window.editor.select(...args), selection);
  const arrive = (...arrival) => page.evaluate((args) => window.editor.arrive(...args), arrival);
  await agree("one", "Hello world");
  await agree("two", "Second note");

  await select("one", 11);
  await page.keyboard.type("!");
  await page.keyboard.press("Enter");
  await page.keyboard.type("Next");
  await agree("one", "Hello world!\nNext");
  await select("one", 13);
  await page.keyboard.press("Backspace");
  await agree("one", "Hello world!Next");
  await page.evaluate(() => window.editor.paste("a\nb"));
  await agree("one", "Hello world!a\nbNext");

  // Another writer's text arrives before the caret, which stays after "b".
  await arrive("one", 0, "Dear ");
  await agree("one", "Dear Hello world!a\nbNext");
  await page.keyboard.type("??");
  await agree("one", "Dear Hello world!a\nb??Next");
  await page.keyboard.press("ControlOrMeta+z");
  await agree("one", "Dear Hello world!a\nbNext");
  await page.keyboard.press("ControlOrMeta+Shift+z");
  await agree("one", "Dear Hello world!a\nb??Next");

  // An input method composes at the caret. Text that arrives meanwhile waits
  // for the composition to end.
  const input = await page.context().newCDPSession(page);
  await input.send("Input.imeSetComposition", { text: "に", selectionStart: 1, selectionEnd: 1 });
  await arrive("one", 0, "> ");
  await agree("one", "Dear Hello world!a\nb??にNext");
  await input.send("Input.insertText", { text: "日本" });
  await page.waitForFunction(() => window.editor.read("one").shown.startsWith("> "));
  await agree("one", "> Dear Hello world!a\nb??日本Next");

  // A selection from one note's body into the other's, typed over.
  await select("one", 6, "two", 7);
  await page.keyboard.type("x");
  await agree("one", "> Dearx");
  await agree("two", "note");
  await page.keyboard.press("ControlOrMeta+z");
  await agree("one", "> Dear Hello world!a\nb??日本Next");
  await agree("two", "Second note");
}

export async function checkViteConsumer(root) {
  for (const page of PAGES) {
    await copyFile(new URL(`./vite-consumer/${page}`, import.meta.url), path.join(root, page));
  }
  await copyFile(
    new URL("../../examples/notes/generated/typescript/index.ts", import.meta.url),
    path.join(root, "plans.ts")
  );
  const browser = await chromium.launch();
  const address = { host: "127.0.0.1", port: 0 };
  async function check(server, body) {
    try {
      const page = await browser.newPage();
      await page.goto(server.resolvedUrls.local[0]);
      assert.equal(await page.evaluate((text) => window.readNote(text), body), body);
      await page.goto(new URL("editor.html", server.resolvedUrls.local[0]).href);
      await checkEditor(page);
      await page.close();
    } finally {
      await server.close();
    }
  }
  try {
    const dev = await createServer({ root, server: address });
    await dev.listen();
    await check(dev, "Development note");
    await build({ root, build: { rollupOptions: { input: PAGES.map((page) => path.join(root, page)) } } });
    await check(await preview({ root, preview: address }), "Production note");
  } finally {
    await browser.close();
  }
}
