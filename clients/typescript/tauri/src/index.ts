/**
 * Copyright (c) 2026 Scott A Dixon
 *
 * A frame transport over the commands of the `clerkenwell-tauri` plugin.
 */
import type { FrameSession, FrameTransport } from "@clerkenwell/client";

/** The plugin whose commands the transport calls. */
export const TAURI_PLUGIN = "clerkenwell-tauri";

/** A channel the plugin sends a session's messages on. */
export interface TauriChannel<T> {
  onmessage: (message: T) => void;
}

/** What the transport calls of Tauri's API. The module `@tauri-apps/api/core` is one. */
export interface TauriCore {
  invoke<T>(command: string, args?: Record<string, unknown>): Promise<T>;
  Channel: new <T>() => TauriChannel<T>;
}

/** What the plugin sends on a session's channel. */
type SessionEvent =
  | { readonly event: "frame"; readonly data: string }
  | { readonly event: "closed" };

/**
 * Opens each session through `core`, as the webview the script runs in. Supply
 * `open: () => new FrameSocket(tauriFrameTransport(core))` to RpcSocket.
 */
export function tauriFrameTransport(core: TauriCore): FrameTransport {
  const call = <T>(command: string, args: Record<string, unknown>): Promise<T> =>
    core.invoke<T>(`plugin:${TAURI_PLUGIN}|${command}`, args);
  return {
    async open({ onFrame, onClose }): Promise<FrameSession> {
      const channel = new core.Channel<SessionEvent>();
      channel.onmessage = (message) => {
        if (message.event === "frame") onFrame(message.data);
        else onClose();
      };
      const session = await call<number>("open", { onEvent: channel });
      return {
        send: (text) => call<void>("send", { session, text }),
        close: () => call<void>("close", { session })
      };
    }
  };
}
