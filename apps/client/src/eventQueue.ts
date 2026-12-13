// Engine-event batching for the UI (Tauri IPC and the web/PWA store alike).
//
// Rust emits one `engine-event` per engine event. During catch-up that can be
// hundreds of frames in a burst (message → chats → message → chats …), and each
// IPC callback used to be its own task, so React committed once per frame. The
// queue drains the burst on the next animation frame: state updates inside one
// task are batched by React 18, and full-snapshot events (`chats`, `storage`)
// collapse to their last value because only the final snapshot matters.

export interface QueuedEvent {
  type: string;
}

export interface EventQueueOptions {
  /** Event types where only the last occurrence in a batch is applied. */
  coalesce?: readonly string[];
  /** Scheduler used to defer a flush; injectable for tests. */
  schedule?: (flush: () => void) => () => void;
}

function defaultSchedule(flush: () => void): () => void {
  if (typeof requestAnimationFrame === "function") {
    const id = requestAnimationFrame(() => flush());
    return () => cancelAnimationFrame(id);
  }
  const id = setTimeout(flush, 0);
  return () => clearTimeout(id);
}

export interface EventQueue<T extends QueuedEvent> {
  push: (event: T) => void;
  /** Apply everything queued right now (used by tests and on teardown). */
  flush: () => void;
  /** Drop the scheduled frame and pending events. */
  dispose: () => void;
  readonly pending: number;
}

export function createEventQueue<T extends QueuedEvent>(
  handle: (event: T) => void,
  options: EventQueueOptions = {},
): EventQueue<T> {
  const coalesce = new Set(options.coalesce ?? []);
  const schedule = options.schedule ?? defaultSchedule;
  let pending: T[] = [];
  let cancelScheduled: (() => void) | null = null;

  function flush() {
    cancelScheduled = null;
    if (pending.length === 0) return;
    const batch = pending;
    pending = [];
    if (coalesce.size === 0) {
      for (const event of batch) handle(event);
      return;
    }
    const lastIndex = new Map<string, number>();
    for (let i = 0; i < batch.length; i += 1) {
      if (coalesce.has(batch[i].type)) lastIndex.set(batch[i].type, i);
    }
    for (let i = 0; i < batch.length; i += 1) {
      const event = batch[i];
      if (coalesce.has(event.type) && lastIndex.get(event.type) !== i) continue;
      handle(event);
    }
  }

  return {
    push(event: T) {
      pending.push(event);
      if (!cancelScheduled) cancelScheduled = schedule(flush);
    },
    flush,
    dispose() {
      if (cancelScheduled) cancelScheduled();
      cancelScheduled = null;
      pending = [];
    },
    get pending() {
      return pending.length;
    },
  };
}
