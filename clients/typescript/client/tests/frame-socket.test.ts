/** Copyright (c) 2026 Scott A Dixon */
import assert from "node:assert/strict";
import test from "node:test";

import { FrameSocket, RpcSocket, type FrameSession, type FrameTransport } from "@clerkenwell/client";
import { settle } from "./support/fake-socket.js";
import { ManualTimers } from "./support/manual-timers.js";

type Handlers = Parameters<FrameTransport["open"]>[0];

function client(transport: FrameTransport, events: string[] = [], timers?: ManualTimers): RpcSocket {
  return new RpcSocket({
    url: "ipc",
    reconnectOnClose: Boolean(timers),
    timers,
    open: () => {
      const socket = new FrameSocket(transport);
      for (const type of ["open", "error", "close"] as const) {
        socket.addEventListener(type, () => events.push(type));
      }
      return socket;
    }
  });
}

test("RpcSocket receives early frames after open and settles a call from its reply", async () => {
  const events: string[] = [];
  const rpc = client({
    async open({ onFrame, onClose }) {
      onFrame(JSON.stringify({ jsonrpc: "2.0", method: "hello" }));
      return {
        async send(text) {
          const { id, params } = JSON.parse(text);
          onFrame(JSON.stringify({ jsonrpc: "2.0", id, result: params }));
        },
        async close() { onClose(); }
      };
    }
  }, events);
  rpc.addNotificationListener(({ method }) => events.push(method));
  assert.deepEqual(await rpc.call("echo", { value: 7 }), { value: 7 });
  await rpc.disconnect();
  assert.deepEqual(events, ["open", "hello", "close"]);
});

test("disconnect while opening releases the admitted session once and rejects the call", async () => {
  let accept!: (session: FrameSession) => void;
  const events: string[] = [];
  const rpc = client({ open: () => new Promise((resolve) => { accept = resolve; }) }, events);
  const refused = assert.rejects(rpc.call("query"), /connect/i);
  await settle();
  const disconnected = Promise.all([rpc.disconnect(), rpc.disconnect()]);
  let closes = 0;
  accept({ async send() { assert.fail("a closed session sent a frame"); }, async close() { closes++; } });
  await Promise.all([disconnected, refused]);
  assert.equal(closes, 1);
  assert.deepEqual(events, ["close"]);
});

test("open failures reject the waiting call and emit error then close", async () => {
  for (const open of [
    () => { throw new Error("unavailable"); },
    () => Promise.reject(new Error("unavailable"))
  ]) {
    const events: string[] = [];
    const rpc = client({ open }, events);
    await assert.rejects(rpc.call("query"), /connect/i);
    assert.deepEqual(events, ["error", "close"]);
  }
});

test("writes wait for earlier sends and a failed send rejects every pending call", async () => {
  const events: string[] = [];
  const sent: string[] = [];
  let fail!: (reason: Error) => void;
  let closes = 0;
  const rpc = client({
    async open({ onClose }) {
      return {
        send(text) {
          sent.push(JSON.parse(text).method);
          return new Promise((_, reject) => { fail = reject; });
        },
        async close() { closes++; onClose(); }
      };
    }
  }, events);
  const first = assert.rejects(rpc.call("first"), /closed/i);
  const second = assert.rejects(rpc.call("second"), /closed/i);
  await settle();
  assert.deepEqual(sent, ["first"]);
  fail(new Error("send failed"));
  await Promise.all([first, second]);
  await settle();
  assert.deepEqual(sent, ["first"]);
  assert.equal(closes, 1);
  assert.deepEqual(events, ["open", "error", "close"]);
});

test("reconnecting opens a fresh session and ignores late callbacks from its predecessor", async () => {
  const timers = new ManualTimers();
  const events: string[] = [];
  const sessions: Handlers[] = [];
  const rpc = client({
    async open(handlers) {
      sessions.push(handlers);
      return { async send() {}, async close() {} };
    }
  }, events, timers);
  rpc.addNotificationListener(({ method }) => events.push(method));
  const pending = assert.rejects(rpc.call("first"), /closed/i);
  await settle();
  const [old] = sessions;
  assert.ok(old);
  old.onClose();
  await pending;
  timers.runNext();
  await settle();
  assert.equal(sessions.length, 2);
  old.onFrame(JSON.stringify({ jsonrpc: "2.0", method: "stale" }));
  old.onClose();
  assert.deepEqual(events, ["open", "close", "open"]);
  assert.equal(rpc.getConnectionState().status, "connected");
  await rpc.disconnect();
});

test("an orderly close drains accepted writes in order before closing the transport", async () => {
  const events: string[] = [];
  let acceptFirst!: () => void;
  const socket = new FrameSocket({
    async open() {
      return {
        async send(text) {
          events.push(text);
          if (text === "first") await new Promise<void>((resolve) => { acceptFirst = resolve; });
        },
        async close() { events.push("transport closed"); }
      };
    }
  });
  assert.equal(socket.readyState, 0);
  await new Promise<void>((resolve) => socket.addEventListener("open", resolve));
  assert.equal(socket.readyState, 1);
  socket.send("first");
  socket.send("second");
  const closed = new Promise<void>((resolve) => socket.addEventListener("close", resolve));
  socket.close();
  assert.equal(socket.readyState, 2);
  assert.throws(() => socket.send("late"));
  await settle();
  assert.deepEqual(events, ["first"]);
  acceptFirst();
  await closed;
  assert.equal(socket.readyState, 3);
  assert.deepEqual(events, ["first", "second", "transport closed"]);
});
