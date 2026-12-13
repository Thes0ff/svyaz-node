import { useCallback, useRef } from "react";

/**
 * Return a callback whose identity never changes while always running the
 * latest render's handler.
 *
 * The message feed is memoised row-by-row, and `App` passes most handlers as
 * inline arrows. Without this wrapper every App render would change every
 * handler prop and defeat `React.memo`, so typing in the composer or a draft
 * save would reconcile hundreds of bubbles. The ref keeps the closure fresh, so
 * a memoised bubble can safely keep the handler from its first render.
 */
export function useEvent<A extends unknown[], R>(handler: (...args: A) => R): (...args: A) => R {
  const latest = useRef(handler);
  latest.current = handler;
  return useCallback((...args: A) => latest.current(...args), []);
}
