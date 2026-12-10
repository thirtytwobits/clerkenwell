/**
 * Copyright (c) 2026 Scott A Dixon
 *
 * The transport against a stand-in for Tauri's API that plays the plugin: it
 * records each command and sends on the channel `open` was given.
 */
import assert from "node:assert/strict";
import test from "node:test";

import { FrameSocket, RpcSocket } from "@clerkenwell/client";
import { tauriFrameTransport, type TauriChannel, type TauriCore } from "@clerkenwell/tauri";

type Call = { readonly command: string; readonly args: Record<string, unknown> };

class Plugin implements TauriCore {
  readonly calls: Call[] = [];
  /** The channel of each open session, by the session's number. */
  readonly channels = new Map<number, TauriChannel<unknown>>();
  /** What `open` is refused with, when it is refused. */
  refusal?: string;
  /** Answers each frame a session sends. */
  answer: (text: string) => string | undefined = () => undefined;

  readonly Channel = class<T> implements TauriChannel<T> {
    onmessage: (message: T) => void = () => assert.fail("a message arrived before its handler");
  };

  async invoke<T>(command: string, args: Record<string, unknown> = {}): Promise<T> {
    this.calls.push({ command, args });
    const session = args.session as number;
    switch (command) {
      case "plugin:clerkenwell-tauri|open": {
        if (this.refusal) throw this.refusal;
        const number = this.channels.size + 1;
        this.channels.set(number, args.onEvent as TauriChannel<unknown>);
        return number as T;
      }
      case "plugin:clerkenwell-tauri|send": {
        const reply = this.answer(args.text as string);
        if (reply !== undefined) this.frame(session, reply);
        return undefined as T;
      }
      case "plugin:clerkenwell-tauri|close":
        this.close(session);
        return undefined as T;
      default:
        throw new Error(`unexpected command ${command}`);
    }
  }

  frame(session: number, data: string): void {
    this.channels.get(session)?.onmessage({ event: "frame", data });
  }

  close(session: number): void {
    const channel = this.channels.get(session);
    this.channels.delete(session);
    channel?.onmessage({ event: "closed" });
  }
}

function client(plugin: Plugin, events: string[] = []): RpcSocket {
  const transport = tauriFrameTransport(plugin);
  return new RpcSocket({
    url: "ipc",
    reconnectOnClose: false,
    open: () => {
      const socket = new FrameSocket(transport);
      for (const type of ["open", "error", "close"] as const) {
        socket.addEventListener(type, () => events.push(type));
      }
      return socket;
    }
  });
}

/** A call opens a session with a channel, sends its request as one frame and settles from the frame the channel carries back. */
test("a call opens a session, sends a frame and settles from the frame its channel carries", async () => {
  const plugin = new Plugin();
  plugin.answer = (text) => {
    const { id, params } = JSON.parse(text);
    return JSON.stringify({ jsonrpc: "2.0", id, result: params });
  };
  const rpc = client(plugin);

  assert.deepEqual(await rpc.call("echo", { value: 7 }), { value: 7 });

  const [open, send] = plugin.calls;
  assert.equal(open?.command, "plugin:clerkenwell-tauri|open");
  assert.equal(open?.args.onEvent, plugin.channels.get(1));
  assert.equal(send?.command, "plugin:clerkenwell-tauri|send");
  assert.equal(send?.args.session, 1);
  assert.equal(JSON.parse(send?.args.text as string).method, "echo");
  await rpc.disconnect();
});

/** Frames the plugin sends on a session's channel reach the client in the order the channel carried them. */
test("frames reach the client in the order the channel carries them", async () => {
  const plugin = new Plugin();
  const events: string[] = [];
  const rpc = client(plugin, events);
  rpc.addNotificationListener(({ method }) => events.push(method));
  plugin.answer = (text) => JSON.stringify({ jsonrpc: "2.0", id: JSON.parse(text).id, result: null });
  await rpc.call("ready");

  for (const method of ["first", "second", "third"]) {
    plugin.frame(1, JSON.stringify({ jsonrpc: "2.0", method }));
  }

  assert.deepEqual(events, ["open", "first", "second", "third"]);
  await rpc.disconnect();
});

/** Disconnecting closes the session by its number, and the socket closes without an error. */
test("disconnecting closes the session by its number", async () => {
  const plugin = new Plugin();
  const events: string[] = [];
  const rpc = client(plugin, events);
  plugin.answer = (text) => JSON.stringify({ jsonrpc: "2.0", id: JSON.parse(text).id, result: null });
  await rpc.call("ready");

  await rpc.disconnect();

  assert.deepEqual(plugin.calls.at(-1), { command: "plugin:clerkenwell-tauri|close", args: { session: 1 } });
  assert.deepEqual(events, ["open", "close"]);
});

/** A session the plugin ends closes its socket, and a call waiting on it is rejected. */
test("a session the plugin ends closes its socket", async () => {
  const plugin = new Plugin();
  const events: string[] = [];
  const rpc = client(plugin, events);
  plugin.answer = (text) => {
    if (JSON.parse(text).method === "ready") return JSON.stringify({ jsonrpc: "2.0", id: JSON.parse(text).id, result: null });
    return undefined;
  };
  await rpc.call("ready");

  const waiting = assert.rejects(rpc.call("unanswered"));
  await new Promise((resolve) => setImmediate(resolve));
  plugin.close(1);

  await waiting;
  assert.deepEqual(events, ["open", "close"]);
});

/** A refused `open` rejects the waiting call, and the socket reports an error and closes. */
test("a refused open rejects the waiting call and closes the socket with an error", async () => {
  const plugin = new Plugin();
  plugin.refusal = "unauthenticated";
  const events: string[] = [];
  const rpc = client(plugin, events);

  await assert.rejects(rpc.call("query"));

  assert.deepEqual(events, ["error", "close"]);
  assert.equal(plugin.channels.size, 0);
});

/** Each socket of one transport opens a session of its own, with a channel of its own. */
test("each socket opens a session of its own", async () => {
  const plugin = new Plugin();
  plugin.answer = (text) => JSON.stringify({ jsonrpc: "2.0", id: JSON.parse(text).id, result: null });
  const [first, second] = [client(plugin), client(plugin)];

  await Promise.all([first.call("ready"), second.call("ready")]);

  assert.equal(plugin.channels.size, 2);
  assert.notEqual(plugin.channels.get(1), plugin.channels.get(2));
  const sessions = plugin.calls.filter(({ command }) => command.endsWith("|send")).map(({ args }) => args.session);
  assert.deepEqual(sessions.sort(), [1, 2]);
  await Promise.all([first.disconnect(), second.disconnect()]);
});
