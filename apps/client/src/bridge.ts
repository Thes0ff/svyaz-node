// Platform bridge: the one place the React UI talks to its host.
//
// On the desktop/Android builds this forwards to Tauri IPC exactly as before.
// In a plain browser it routes the same commands and events to the in-page
// `WebEngine` (IndexedDB + fetch + WebSocket + WASM crypto), so every screen
// works unchanged in the PWA. The browser engine is loaded lazily so the
// native bundle never ships the WASM module.

import { invoke as tauriInvoke } from "@tauri-apps/api/core";
import { listen as tauriListen } from "@tauri-apps/api/event";
import type { WebEngine } from "./web/engine";

export type UnlistenFn = () => void;

type Dispatch = (command: string, args: Record<string, unknown>) => Promise<unknown>;

let webDispatch: Dispatch | null = null;

async function loadDispatch(): Promise<Dispatch> {
  if (!webDispatch) {
    const module = await import("./web/commands");
    webDispatch = module.dispatch;
  }
  return webDispatch;
}

/** True when the page is hosted by the Tauri shell rather than a browser tab. */
export function isTauri(): boolean {
  return (
    typeof window !== "undefined" &&
    ("__TAURI_INTERNALS__" in window || "__TAURI__" in window)
  );
}

/** Browser engine instance (only after the web build has loaded it). */
export async function webEngine(): Promise<WebEngine | null> {
  if (isTauri()) return null;
  const module = await import("./web/commands");
  return module.engine;
}

export async function invoke<T>(
  command: string,
  args?: Record<string, unknown>,
): Promise<T> {
  if (isTauri()) return tauriInvoke<T>(command, args);
  const dispatch = await loadDispatch();
  return (await dispatch(command, args ?? {})) as T;
}

export async function listen<T>(
  event: string,
  handler: (event: { payload: T }) => void,
): Promise<UnlistenFn> {
  if (isTauri()) return tauriListen<T>(event, handler);
  const { subscribeEvent } = await import("./web/events");
  return subscribeEvent(event, handler as (event: { payload: unknown }) => void);
}
