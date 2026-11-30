/** Copyright (c) 2026 Scott A Dixon */
import type { WebSocketLike } from "./rpc-socket.js";

/** One ordered text-frame connection to the projection server. */
export interface FrameSession {
  send(text: string): Promise<void>;
  close(): Promise<void>;
}

/** Delivers server frames to onFrame in wire order and calls onClose when the session ends. */
export interface FrameTransport {
  open(handlers: { onFrame(text: string): void; onClose(): void }): Promise<FrameSession>;
}

const CONNECTING = 0;
const OPEN = 1;
const CLOSING = 2;
const CLOSED = 3;

/** Supply `open: () => new FrameSocket(transport)` to RpcSocket to use a host's frame transport. */
export class FrameSocket implements WebSocketLike {
  private state = CONNECTING;
  private session?: FrameSession;
  private readonly events = new EventTarget();
  private readonly earlyFrames: string[] = [];
  private sending = Promise.resolve();

  constructor(transport: FrameTransport) {
    // RpcSocket attaches its listeners after the constructor returns.
    queueMicrotask(() => { void this.open(transport); });
  }

  get readyState(): number {
    return this.state;
  }

  addEventListener(type: "open" | "close" | "error", listener: () => void, options?: { once?: boolean }): void;
  addEventListener(type: "message", listener: (event: { readonly data: unknown }) => void): void;
  addEventListener(
    type: "open" | "close" | "error" | "message",
    listener: (() => void) | ((event: { readonly data: unknown }) => void),
    options?: { once?: boolean }
  ): void {
    this.events.addEventListener(type, listener as EventListener, options);
  }

  private async open(transport: FrameTransport): Promise<void> {
    if (this.state === CLOSING) {
      this.finish();
      return;
    }
    try {
      const session = await transport.open({
        onFrame: (text) => this.receive(text),
        onClose: () => this.finish()
      });
      if (this.state !== CONNECTING) {
        if (this.state !== CLOSED) await this.release(session);
        return;
      }
      this.session = session;
      this.state = OPEN;
      this.events.dispatchEvent(new Event("open"));
      for (const text of this.earlyFrames.splice(0)) this.receive(text);
    } catch {
      this.finish(true);
    }
  }

  private receive(data: string): void {
    if (this.state === CONNECTING) this.earlyFrames.push(data);
    if (this.state === OPEN) this.events.dispatchEvent(Object.assign(new Event("message"), { data }));
  }

  send(text: string): void {
    if (this.state !== OPEN) throw new Error("The session is not open.");
    this.sending = this.sending.then(async () => {
      await this.session?.send(text);
    }).catch(() => {
      const session = this.session;
      this.finish(true);
      if (session) void this.release(session);
    });
  }

  close(): void {
    if (this.state >= CLOSING) return;
    this.state = CLOSING;
    const session = this.session;
    if (session) {
      // Finish writes accepted before close, in the order send accepted them.
      void this.sending.then(() => {
        if (this.session === session) return this.release(session);
      });
    }
  }

  private async release(session: FrameSession): Promise<void> {
    try {
      await session.close();
      this.finish();
    } catch {
      this.finish(true);
    }
  }

  private finish(failed = false): void {
    if (this.state === CLOSED) return;
    this.state = CLOSED;
    this.session = undefined;
    this.earlyFrames.length = 0;
    if (failed) this.events.dispatchEvent(new Event("error"));
    this.events.dispatchEvent(new Event("close"));
  }
}
