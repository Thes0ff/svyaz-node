// Tiny in-page event bus used by the browser `listen()` bridge.
//
// The Tauri shell forwards Rust `EngineEvent`s over the IPC event channel; in
// the browser the same events are produced by `WebEngine` and delivered here so
// every existing React screen keeps working unchanged.

export type WebEventHandler = (event: { payload: unknown }) => void;

const handlers = new Map<string, Set<WebEventHandler>>();

export function emitEvent(name: string, payload: unknown): void {
  const set = handlers.get(name);
  if (!set) return;
  for (const handler of [...set]) {
    try {
      handler({ payload });
    } catch (error) {
      // A throwing listener must never break message ingest.
      console.error(`[events] ${name} handler failed`, error);
    }
  }
}

/** Subscribe to a bridged event; returns an unlisten function. */
export function subscribeEvent(name: string, handler: WebEventHandler): () => void {
  let set = handlers.get(name);
  if (!set) {
    set = new Set();
    handlers.set(name, set);
  }
  set.add(handler);
  return () => {
    set?.delete(handler);
  };
}
