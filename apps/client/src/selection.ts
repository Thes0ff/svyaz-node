// Clearing a native text selection that a touch long-press started.
//
// Phones have their own selection model: holding a finger on a bubble begins a
// range (and Android draws the teardrop handles) *before* our 420 ms timer
// fires. CSS `user-select: none` stops most of it, but WebKit can still create
// a range in the same frame the menu mounts, and the menu's own labels then get
// selected under the finger. Dropping the range at pointer-down, again when the
// press fires and once more on the next frame is what actually removes the
// handles and the iOS "Скопировать | Найти | Перевести" bar.

/** Drop every range the browser may have started. Safe on desktop too. */
export function clearTextSelection(): void {
  if (typeof window === "undefined") return;
  window.getSelection()?.removeAllRanges();
}

/**
 * Remove the current selection now and once more in the next animation frame.
 *
 * The second pass is deliberate: iOS Safari and Android WebView sometimes
 * commit the range that the long-press created *after* our handler returns, so
 * a single synchronous `removeAllRanges()` looks like a no-op.
 */
export function clearTextSelectionDeferred(): void {
  clearTextSelection();
  if (typeof window === "undefined" || typeof window.requestAnimationFrame !== "function") return;
  window.requestAnimationFrame(() => clearTextSelection());
}

// One document-level `selectstart` guard for the whole feed: a chat can hold
// hundreds of bubbles, and each of them mounting its own document listener on
// every tap is pure overhead. The counter keeps overlapping holds safe.
let activeHolds = 0;
let guardInstalled = false;

function blockSelectStart(event: Event): void {
  if (activeHolds > 0) event.preventDefault();
}

/** Start blocking native selection (touch/pen only). Pair with `endTouchHold`. */
export function beginTouchHold(): void {
  activeHolds += 1;
  if (guardInstalled || typeof document === "undefined") return;
  guardInstalled = true;
  document.addEventListener("selectstart", blockSelectStart, true);
}

/** Stop blocking. Safe to call more than once for the same hold. */
export function endTouchHold(): void {
  if (activeHolds > 0) activeHolds -= 1;
}
