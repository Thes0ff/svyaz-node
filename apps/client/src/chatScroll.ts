/**
 * Pure state machine for the message feed's “pinned to the bottom” behaviour.
 *
 * The feed is a scroll container (`scrollTop` / `scrollHeight` / `clientHeight`).
 * Three things compete for its position:
 *
 * 1. opening a chat must land on the very last message, instantly;
 * 2. as long as the user has not scrolled away, growing content (images, files,
 *    keyboard) must keep the last message visible;
 * 3. as soon as the user scrolls up, the feed must stop following new messages.
 *
 * Keeping this logic here (instead of inside `ChatView`) makes it unit-testable
 * without a browser and identical on WebView2, Android WebView and iOS Safari.
 */

export interface FeedScrollState {
  /** Chat the state belongs to; a different id forces a fresh pin. */
  chatId: string | null;
  /** Follow new content and stay on the last message. */
  pinnedToBottom: boolean;
  /** A programmatic jump is being applied; scroll events must not unpin it. */
  settling: boolean;
}

export interface ScrollMetrics {
  scrollTop: number;
  scrollHeight: number;
  clientHeight: number;
}

/** Distance from the end that still counts as “at the bottom”. */
export const BOTTOM_THRESHOLD = 90;

export function createFeedScrollState(chatId: string | null = null): FeedScrollState {
  return { chatId, pinnedToBottom: true, settling: false };
}

/** Pixels between the current scroll position and the end of the feed. */
export function distanceFromBottom(metrics: ScrollMetrics): number {
  return Math.max(0, metrics.scrollHeight - metrics.scrollTop - metrics.clientHeight);
}

export function isAtBottom(
  metrics: ScrollMetrics,
  threshold: number = BOTTOM_THRESHOLD,
): boolean {
  return distanceFromBottom(metrics) <= threshold;
}

/**
 * Open another chat. Always starts pinned and settles from scratch: the previous
 * chat's `scrollTop`/pin must never leak into the new one (that was the reason a
 * long chat opened somewhere in the middle).
 */
export function switchChat(state: FeedScrollState, chatId: string): FeedScrollState {
  if (state.chatId === chatId) return state;
  return { chatId, pinnedToBottom: true, settling: true };
}

/** Content or viewport changed — should the feed snap to the last message? */
export function shouldFollow(state: FeedScrollState): boolean {
  return state.pinnedToBottom;
}

/** The user explicitly asked to go down (button / own message). */
export function jumpRequested(state: FeedScrollState): FeedScrollState {
  return { ...state, pinnedToBottom: true, settling: true };
}

/**
 * The programmatic scroll has been applied. Re-evaluate “pinned” from the real
 * metrics, so a jump that got clamped (short chat) still settles at the bottom.
 */
export function jumpCompleted(
  state: FeedScrollState,
  metrics: ScrollMetrics,
  threshold: number = BOTTOM_THRESHOLD,
): FeedScrollState {
  const pinned = isAtBottom(metrics, threshold);
  if (state.pinnedToBottom === pinned && !state.settling) return state;
  return { ...state, pinnedToBottom: pinned, settling: false };
}

/**
 * A real scroll event. Ignored while a programmatic jump is in flight, otherwise
 * the intermediate animation frames would toggle the “down” button.
 */
export function userScrolled(
  state: FeedScrollState,
  metrics: ScrollMetrics,
  threshold: number = BOTTOM_THRESHOLD,
): FeedScrollState {
  if (state.settling) return state;
  const pinned = isAtBottom(metrics, threshold);
  if (state.pinnedToBottom === pinned) return state;
  return { ...state, pinnedToBottom: pinned };
}

/** The user moved the feed up on purpose (wheel/touch) — unpin immediately. */
export function userScrolledUp(state: FeedScrollState): FeedScrollState {
  if (!state.pinnedToBottom && !state.settling) return state;
  return { ...state, pinnedToBottom: false, settling: false };
}

/** Visibility of the “down to new messages” button. */
export function showJumpButton(state: FeedScrollState): boolean {
  return !state.pinnedToBottom && !state.settling;
}
