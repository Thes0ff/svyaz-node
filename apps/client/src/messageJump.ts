/**
 * Pure helpers for “jump to message”.
 *
 * A jump target can be far older than the newest feed window, so the client
 * reads a slice centred on it (the native engine does the same in SQL, the web
 * engine slices the in-memory feed). The target is then centred in the scroll
 * container with an instant `scrollTop` write — a smooth animation interrupted
 * by image decoding froze halfway on long chats.
 *
 * Kept DOM-free so Node tests can pin the geometry without a browser.
 */

/** Rows kept above a jump target, so the user can scroll up for context. */
export const JUMP_BEFORE = 500;
/** Rows kept below a jump target (new replies stay in view). */
export const JUMP_AFTER = 250;
/** How long the target pulses before the highlight is cleared. */
export const HIGHLIGHT_MS = 2600;

export interface JumpWindow {
  start: number;
  end: number;
}

/**
 * Half-open slice `[start, end)` of a feed that contains `index` with `before`
 * rows above and `after` rows below, clamped to the feed. An out-of-range or
 * non-finite index yields an empty window, which callers treat as “target not
 * in the loaded feed” and reload instead.
 */
export function jumpWindow(
  length: number,
  index: number,
  before: number = JUMP_BEFORE,
  after: number = JUMP_AFTER,
): JumpWindow {
  if (!Number.isFinite(length) || length <= 0) return { start: 0, end: 0 };
  if (!Number.isFinite(index) || index < 0 || index >= length) return { start: 0, end: 0 };
  const room = Number.isFinite(before) ? Math.max(0, Math.trunc(before)) : 0;
  const tail = Number.isFinite(after) ? Math.max(0, Math.trunc(after)) : 0;
  const at = Math.trunc(index);
  return {
    start: Math.max(0, at - room),
    end: Math.min(Math.trunc(length), at + tail + 1),
  };
}

/** The feed slice around one row; empty when the index is invalid. */
export function sliceAround<T>(
  items: readonly T[],
  index: number,
  before: number = JUMP_BEFORE,
  after: number = JUMP_AFTER,
): T[] {
  const { start, end } = jumpWindow(items.length, index, before, after);
  return items.slice(start, end);
}

/**
 * New `scrollTop` that centres a row inside its scroll container.
 *
 * `targetOffset` is the row's `top` minus the container's `top` (a
 * `getBoundingClientRect` difference), so the result is independent of the
 * current scroll position. Clamped into `[0, scrollHeight - viewportHeight]`;
 * non-finite input leaves the scroll position untouched.
 */
export function centerScrollTop(
  scrollTop: number,
  targetOffset: number,
  targetHeight: number,
  viewportHeight: number,
  scrollHeight: number,
): number {
  if (
    !Number.isFinite(scrollTop) ||
    !Number.isFinite(targetOffset) ||
    !Number.isFinite(targetHeight) ||
    !Number.isFinite(viewportHeight) ||
    !Number.isFinite(scrollHeight)
  ) {
    return scrollTop;
  }
  const next = scrollTop + targetOffset - (viewportHeight - targetHeight) / 2;
  const max = Math.max(0, scrollHeight - viewportHeight);
  return Math.min(max, Math.max(0, next));
}

/**
 * `before_seq` that makes a comment page end at the target comment.
 *
 * The relay keeps comments with `seq < before_seq`, so a target at `seq` needs
 * `seq + 1`; `null` (unknown/zero seq) falls back to the newest page.
 */
export function commentBeforeSeq(commentSeq: number): number | null {
  if (!Number.isFinite(commentSeq) || commentSeq <= 0) return null;
  return Math.trunc(commentSeq) + 1;
}
