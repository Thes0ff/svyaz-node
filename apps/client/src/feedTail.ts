/**
 * Pure helpers describing how the loaded feed relates to the chat's newest row.
 *
 * Opening a chat returns the newest window, so the feed ends exactly at the
 * tail. A “jump to message” deliberately loads a window centred on an old row:
 * everything below it (up to `JUMP_AFTER` rows) is present, but the real tail of
 * the chat is not. That slice must keep the “down to new messages” button
 * visible even after the user scrolls to its bottom, and a live `NewMessage`
 * must not be appended to it — the unfetched rows in between would silently
 * disappear behind a gap.
 *
 * Kept DOM-free so the Node tests can pin the geometry and the cursor rules
 * without a browser; `App` and `ChatView` share the same decisions on WebView2,
 * Android WebView, iOS Safari and the PWA.
 */

/** Same “rows below the jump target” budget the engine reads around a target. */
import { JUMP_AFTER } from "./messageJump.ts";

export interface SeqRow {
  seq: number;
}

export interface IdRow {
  id: string;
}

/** Highest `seq` in a feed slice; `0` for an empty (or invalid) slice. */
export function newestSeq(messages: readonly SeqRow[]): number {
  let newest = 0;
  for (const message of messages) {
    const seq = Number(message.seq);
    if (!Number.isFinite(seq)) continue;
    const value = Math.trunc(seq);
    if (value > newest) newest = value;
  }
  return newest;
}

/**
 * Whether the loaded slice ends before the chat's newest `seq`.
 *
 * An empty feed or an unknown cursor (`0`/non-finite — an older relay, a chat
 * the list has not seen yet) is treated as “at the tail”: there is nothing to
 * reload and no gap to protect.
 */
export function isDetachedFromTail(
  messages: readonly SeqRow[],
  chatLastSeq: number,
): boolean {
  if (messages.length === 0) return false;
  const last = Number(chatLastSeq);
  if (!Number.isFinite(last) || last <= 0) return false;
  return newestSeq(messages) < Math.trunc(last);
}

/**
 * Whether a slice centred on `targetId` already contains the end of the feed.
 *
 * A window keeps `after` rows below the target. Fewer rows in the returned
 * slice mean the read hit the real end (the tail is inside the window); exactly
 * `after` rows mean the window was cut at its budget and newer rows may exist.
 * A missing target means the caller fell back to the newest window.
 */
export function jumpSliceReachesTail(
  messages: readonly IdRow[],
  targetId: string,
  after: number = JUMP_AFTER,
): boolean {
  const index = messages.findIndex((message) => message.id === targetId);
  if (index < 0) return true;
  const newer = messages.length - 1 - index;
  if (newer === 0) return true;
  const room = Number.isFinite(after) ? Math.max(0, Math.trunc(after)) : 0;
  return newer < room;
}

/** Inverse of {@link jumpSliceReachesTail}: the slice stops before the tail. */
export function jumpDetachedFromTail(
  messages: readonly IdRow[],
  targetId: string,
  after: number = JUMP_AFTER,
): boolean {
  return !jumpSliceReachesTail(messages, targetId, after);
}

/**
 * Whether a live row has to be held back instead of appended.
 *
 * Only relevant while the feed is a detached history slice: a row newer than
 * everything loaded would turn the invisible gap into a silent splice. The
 * message still updates the chat counter/badge through the engine's snapshot;
 * the user reloads the tail explicitly with the “down” button. Rows we already
 * hold (`seq <= newest`) are still allowed through so edits/patches apply.
 */
export function shouldHoldLiveMessage(
  messages: readonly SeqRow[],
  incomingSeq: number,
  detached: boolean,
): boolean {
  if (!detached || messages.length === 0) return false;
  const seq = Number(incomingSeq);
  if (!Number.isFinite(seq)) return false;
  return Math.trunc(seq) > newestSeq(messages);
}
