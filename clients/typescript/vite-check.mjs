/** Exercises the installed replica in Chromium with Vite's default client configuration. */
import assert from "node:assert/strict";
import { copyFile } from "node:fs/promises";
import path from "node:path";
import { chromium } from "playwright-core";
import { build, createServer, preview } from "vite";

export async function checkViteConsumer(root) {
  await copyFile(new URL("./vite-consumer/index.html", import.meta.url), path.join(root, "index.html"));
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
      await page.close();
    } finally {
      await server.close();
    }
  }
  try {
    const dev = await createServer({ root, server: address });
    await dev.listen();
    await check(dev, "Development note");
    await build({ root });
    await check(await preview({ root, preview: address }), "Production note");
  } finally {
    await browser.close();
  }
}
