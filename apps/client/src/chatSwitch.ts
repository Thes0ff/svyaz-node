/**
 * Latest-wins helpers for switching chats.
 *
 * The desktop bug was a click that waited for the network: `open_chat` ran a
 * relay pass before handing the local window to the UI, so five quick clicks
 * queued five round-trips and the feed only changed after all of them. Three
 * small DOM-free primitives fix that at the React layer:
 *
 * 1. {@link createSwitchGuard} — a monotonic token. Every `open_chat` takes a
 *    new generation; a reply from an older generation is dropped instead of
 *    overwriting the chat the user is looking at now.
 * 2. {@link createDebouncer} — coalesces heavy secondary effects (re-reading the
 *    feed after catch-up, the media storm of intermediate chats) so five clicks
 *    cost one reload, not five.
 * 3. {@link createSwitchQueue} — bounded, cancellable batch loader for decrypted
 *    media. Visible rows win, at most `limit` files are in flight, and switching
 *    the chat discards everything the previous chat still had queued.
 *
 * All three are covered by Node tests (`tests/chatSwitch.test.mjs`) and are also
 * used by the browser engine through the same UI, so WebView2, Android WebView,
 * iOS Safari and the PWA behave identically.
 */

/** How long after the last change a heavy secondary reload may start. */
export const CHAT_SWITCH_DEBOUNCE_MS = 120;

/** Distance from the top of the feed that starts “load older messages”. */
export const OLDER_PAGE_TRIGGER_PX = 240;

export interface SwitchGuard {
  /** Newest generation. */
  current(): number;
  /** Start a new switch and return its generation. */
  begin(): number;
  /** Whether a reply carrying `token` still belongs to the visible chat. */
  isCurrent(token: number): boolean;
}

/** Monotonic generation counter shared by `open_chat` and its background work. */
export function createSwitchGuard(initial = 0): SwitchGuard {
  let generation = initial;
  return {
    current: () => generation,
    begin: () => {
      generation += 1;
      return generation;
    },
    isCurrent: (token: number) => token === generation,
  };
}

export interface TimerApi {
  setTimeout: (handler: () => void, ms: number) => unknown;
  clearTimeout: (handle: unknown) => void;
}

const defaultTimers: TimerApi = {
  setTimeout: (handler, ms) => setTimeout(handler, ms),
  clearTimeout: (handle) => clearTimeout(handle as ReturnType<typeof setTimeout>),
};

export interface Debouncer<T> {
  /** (Re)start the timer for `key`; only the last value reaches `handler`. */
  schedule(key: string, value: T, handler: (value: T) => void): void;
  /** Drop one pending key. */
  cancel(key: string): void;
  /** Drop every pending key (chat switch, logout). */
  cancelAll(): void;
  pending(key: string): boolean;
  /** Number of keys waiting for their timer. */
  size(): number;
}

/**
 * One timer per key with a last-value-wins payload. `handler` is passed on every
 * call so a callback captured by an old render cannot run after a chat switch.
 */
export function createDebouncer<T>(
  delayMs: number = CHAT_SWITCH_DEBOUNCE_MS,
  timers: TimerApi = defaultTimers,
): Debouncer<T> {
  const entries = new Map<string, { handle: unknown; value: T; handler: (value: T) => void }>();
  return {
    schedule(key, value, handler) {
      const existing = entries.get(key);
      if (existing) timers.clearTimeout(existing.handle);
      const handle = timers.setTimeout(() => {
        const entry = entries.get(key);
        if (!entry || entry.handle !== handle) return;
        entries.delete(key);
        entry.handler(entry.value);
      }, delayMs);
      entries.set(key, { handle, value, handler });
    },
    cancel(key) {
      const existing = entries.get(key);
      if (!existing) return;
      timers.clearTimeout(existing.handle);
      entries.delete(key);
    },
    cancelAll() {
      for (const entry of entries.values()) timers.clearTimeout(entry.handle);
      entries.clear();
    },
    pending: (key) => entries.has(key),
    size: () => entries.size,
  };
}

export interface SwitchQueueOptions<T> {
  /** Maximum number of concurrent `load` calls. */
  limit: number;
  load: (id: string) => Promise<T>;
  /** Called once per microtask with every result that finished together. */
  onBatch: (loaded: Record<string, T>) => void;
}

export interface SwitchQueue {
  /**
   * Queue ids in feed order. `prioritized` (the rows that are actually visible)
   * are moved ahead of the rest without being loaded twice.
   */
  enqueue(ids: string[], prioritized?: string[]): void;
  /** Stop the current chat: pending ids are dropped and in-flight results ignored. */
  cancel(): void;
  /** Ids still waiting. */
  size(): number;
  /** `load` calls currently in flight (old generations included). */
  active(): number;
}

/**
 * Bounded batch queue for `media_payload_meta` + `media_bytes`.
 *
 * A chat switch calls `cancel()`; whatever the previous chat had queued is gone,
 * and results that resolve after the cancel are dropped by generation instead of
 * being inserted into the LRU (which would evict the new chat's photos).
 */
export function createSwitchQueue<T>(options: SwitchQueueOptions<T>): SwitchQueue {
  const limit = Math.max(1, options.limit);
  let generation = 0;
  let want: string[] = [];
  let active = 0;
  /** Ids of the current generation that have a `load` in flight. */
  const inflight = new Set<string>();
  let flushScheduled = false;
  let results: Record<string, T> = {};

  const flush = () => {
    flushScheduled = false;
    if (Object.keys(results).length === 0) return;
    const batch = results;
    results = {};
    options.onBatch(batch);
  };

  const scheduleFlush = () => {
    if (flushScheduled) return;
    flushScheduled = true;
    queueMicrotask(flush);
  };

  const pump = () => {
    while (active < limit && want.length > 0) {
      const id = want.shift() as string;
      const epoch = generation;
      active += 1;
      inflight.add(id);
      options.load(id).then(
        (value) => {
          active -= 1;
          if (epoch === generation) {
            inflight.delete(id);
            results[id] = value;
            scheduleFlush();
          }
          pump();
        },
        () => {
          active -= 1;
          if (epoch === generation) inflight.delete(id);
          pump();
        },
      );
    }
  };

  return {
    enqueue(ids, prioritized) {
      // Never start the same file twice: an id may still be queued or in
      // flight from an earlier batch of the same chat.
      const known = new Set([...want, ...inflight]);
      const fresh = ids.filter((id) => !known.has(id));
      if (prioritized && prioritized.length > 0) {
        const first = prioritized.filter((id) => fresh.includes(id));
        const rest = fresh.filter((id) => !first.includes(id));
        want = [...first, ...rest, ...want];
      } else {
        want = [...want, ...fresh];
      }
      pump();
    },
    cancel() {
      // A new generation drops the queue of the chat the user just left; the
      // old promises settle later and are ignored by the epoch check.
      generation += 1;
      want = [];
      inflight.clear();
      results = {};
    },
    size: () => want.length,
    active: () => active,
  };
}

export interface FeedMetricsLike {
  scrollTop: number;
  scrollHeight: number;
}

/**
 * Scroll offset that keeps the previously visible rows in place after a page of
 * older messages was prepended. Prepending grows `scrollHeight` by exactly the
 * inserted height, so shifting `scrollTop` by the same delta is a no-op visually
 * and the feed never jumps to the top.
 */
export function scrollTopAfterPrepend(
  before: FeedMetricsLike,
  scrollHeightAfter: number,
): number {
  const growth = scrollHeightAfter - before.scrollHeight;
  return before.scrollTop + Math.max(0, growth);
}

/** Whether the feed is close enough to the top to request an older page. */
export function shouldLoadOlder(
  metrics: FeedMetricsLike & { clientHeight?: number },
  threshold: number = OLDER_PAGE_TRIGGER_PX,
): boolean {
  return metrics.scrollTop <= threshold;
}
