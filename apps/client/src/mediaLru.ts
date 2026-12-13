// Bounded cache for decrypted media (`blob:` URLs) in the renderer.
//
// Why: every `media_payload` result used to be revoked the moment the chat was
// switched, so returning to a chat re-read and re-decoded the same photos from
// disk. Keeping a small LRU makes backtracking instant, but an unbounded cache
// would hold every video ever opened. The cache therefore has a hard byte
// budget, an entry ceiling, and a "pinned" set for whatever is on screen right
// now (open chat, comment thread, lightbox) — evicting those would revoke the
// URL of a player the user is looking at.
//
// The module is DOM-free so the rules are covered by Node tests; the caller
// supplies `dispose` (usually `URL.revokeObjectURL`).

import type { LoadedMedia } from "./types";

export const MEDIA_LRU_LIMIT_BYTES = 96 * 1024 * 1024;
export const MEDIA_LRU_MAX_ENTRIES = 160;

export interface MediaLruOptions {
  /** Soft budget for cached bytes; `0` disables byte-based eviction. */
  limitBytes?: number;
  /** Maximum number of cached messages. */
  maxEntries?: number;
  /** Called once per evicted/replaced entry (revoke the object URL here). */
  dispose?: (entry: LoadedMedia) => void;
}

export interface MediaLruStats {
  entries: number;
  bytes: number;
}

export class MediaLru {
  limitBytes: number;
  maxEntries: number;
  dispose: (entry: LoadedMedia) => void;
  entries: Map<string, LoadedMedia>;
  pinned: Set<string>;
  bytes: number;

  constructor(options: MediaLruOptions = {}) {
    this.limitBytes = options.limitBytes ?? MEDIA_LRU_LIMIT_BYTES;
    this.maxEntries = options.maxEntries ?? MEDIA_LRU_MAX_ENTRIES;
    this.dispose = options.dispose ?? (() => undefined);
    this.entries = new Map();
    this.pinned = new Set();
    this.bytes = 0;
  }

  /** Cached entry, refreshed as "most recently used". */
  get(id: string): LoadedMedia | undefined {
    const entry = this.entries.get(id);
    if (!entry) return undefined;
    this.entries.delete(id);
    this.entries.set(id, entry);
    return entry;
  }

  /** Cached entry without touching its LRU position. */
  peek(id: string): LoadedMedia | undefined {
    return this.entries.get(id);
  }

  has(id: string): boolean {
    return this.entries.has(id);
  }

  /** Insert or replace an entry, then evict back down to the budget. */
  set(id: string, entry: LoadedMedia): void {
    const previous = this.entries.get(id);
    if (previous && previous.url && previous.url !== entry.url) {
      this.bytes -= this.sizeOf(previous);
      this.dispose(previous);
    } else if (previous) {
      this.bytes -= this.sizeOf(previous);
    }
    this.entries.delete(id);
    this.entries.set(id, entry);
    this.bytes += this.sizeOf(entry);
    this.evict();
  }

  delete(id: string): void {
    const entry = this.entries.get(id);
    if (!entry) return;
    this.entries.delete(id);
    this.bytes -= this.sizeOf(entry);
    this.dispose(entry);
  }

  /** Drop everything (logout, session revocation). */
  clear(): void {
    for (const entry of this.entries.values()) this.dispose(entry);
    this.entries.clear();
    this.pinned.clear();
    this.bytes = 0;
  }

  /** Replace the pinned ids. Pinned entries never leave the cache by eviction. */
  pin(ids: Iterable<string>): void {
    this.pinned = new Set(ids);
    this.evict();
  }

  /** Drop every cached entry that is not pinned (chat deletion, media reset). */
  prune(keep: Iterable<string>): void {
    const allowed = new Set(keep);
    for (const id of Array.from(this.entries.keys())) {
      if (!allowed.has(id)) this.delete(id);
    }
  }

  stats(): MediaLruStats {
    return { entries: this.entries.size, bytes: this.bytes };
  }

  /** Plain object for React state — a copy, so mutations stay invisible. */
  snapshot(): Record<string, LoadedMedia> {
    const copy: Record<string, LoadedMedia> = {};
    for (const [id, entry] of this.entries) copy[id] = entry;
    return copy;
  }

  private sizeOf(entry: LoadedMedia): number {
    if (entry.status !== "local") return 0;
    return entry.size && entry.size > 0 ? entry.size : 0;
  }

  private overBudget(): boolean {
    return (
      (this.limitBytes > 0 && this.bytes > this.limitBytes) ||
      this.entries.size > this.maxEntries
    );
  }

  /**
   * Evict oldest entries until the budget fits. Pinned entries are skipped;
   * when everything left is pinned we stop instead of looping forever.
   */
  private evict(): void {
    if (!this.overBudget()) return;
    const candidates = Array.from(this.entries.keys()).filter((id) => !this.pinned.has(id));
    for (const id of candidates) {
      if (!this.overBudget()) return;
      this.delete(id);
    }
  }
}
