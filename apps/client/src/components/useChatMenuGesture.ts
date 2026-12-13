/**
 * Pointer gestures that open the shared chat menu.
 *
 * A row never owns a menu: it only reports “the user right-clicked here” or
 * “the finger rested here for 420 ms”. The hook keeps the press timer, the
 * movement cancel rule and the click-swallow window, so the sidebar behaves
 * exactly like the message feed.
 */
import { useEffect, useRef, type MouseEvent, type PointerEvent } from "react";
import { LONG_PRESS_MS, longPressCancelled } from "../messageMenu";
import { beginTouchHold, clearTextSelectionDeferred, endTouchHold } from "../selection";

export interface ChatMenuGesture {
  onContextMenu: (event: MouseEvent<HTMLElement>) => void;
  onPointerDown: (event: PointerEvent<HTMLElement>) => void;
  onPointerMove: (event: PointerEvent<HTMLElement>) => void;
  onPointerUp: () => void;
  onPointerCancel: () => void;
  onClickCapture: (event: MouseEvent<HTMLElement>) => void;
}

export function useChatMenuGesture(
  chatId: string,
  request: (
    chatId: string,
    element: HTMLElement,
    point: { x: number; y: number } | null,
  ) => void,
): ChatMenuGesture {
  const pressRef = useRef<{ timer: number | null; x: number; y: number; firedAt: number; active: boolean }>({
    timer: null,
    x: 0,
    y: 0,
    firedAt: 0,
    active: false,
  });
  const requestRef = useRef(request);
  requestRef.current = request;

  // A row can unmount mid-press (chat deleted, logout, list refresh); never
  // leave a timer behind and never leave the shared `selectstart` guard raised.
  useEffect(
    () => () => {
      if (pressRef.current.timer !== null) window.clearTimeout(pressRef.current.timer);
      releaseTouchHold();
    },
    [],
  );

  function releaseTouchHold() {
    const press = pressRef.current;
    if (!press.active) return;
    press.active = false;
    endTouchHold();
  }

  function cancelPress() {
    const press = pressRef.current;
    if (press.timer !== null) {
      window.clearTimeout(press.timer);
      press.timer = null;
    }
  }

  return {
    /** PC: right-click anywhere on the row opens the shared card at the cursor. */
    onContextMenu(event) {
      event.preventDefault();
      // Android/iOS may still fire `contextmenu` after our long-press.
      if (Date.now() - pressRef.current.firedAt < 1000) return;
      requestRef.current(chatId, event.currentTarget, {
        x: event.clientX,
        y: event.clientY,
      });
    },
    /** Phones: hold the row still for 420 ms. Moving more than 8 px = scroll. */
    onPointerDown(event) {
      if (event.pointerType === "mouse" || event.button !== 0) {
        releaseTouchHold();
        return;
      }
      cancelPress();
      const press = pressRef.current;
      if (!press.active) {
        press.active = true;
        beginTouchHold();
      }
      press.x = event.clientX;
      press.y = event.clientY;
      // Drop a range started by the same touch before the timer even fires.
      clearTextSelectionDeferred();
      const element = event.currentTarget;
      press.timer = window.setTimeout(() => {
        press.timer = null;
        press.firedAt = Date.now();
        // WebKit may have committed the range between pointer-down and now.
        clearTextSelectionDeferred();
        try {
          navigator.vibrate?.(12);
        } catch {
          /* vibration is a nicety, never a requirement */
        }
        requestRef.current(chatId, element, null);
      }, LONG_PRESS_MS);
    },
    onPointerMove(event) {
      const press = pressRef.current;
      if (press.timer === null) return;
      if (longPressCancelled(event.clientX - press.x, event.clientY - press.y)) cancelPress();
    },
    onPointerUp() {
      releaseTouchHold();
      cancelPress();
    },
    onPointerCancel() {
      releaseTouchHold();
      cancelPress();
    },
    /** The release after a long-press still produces a click: swallow it so the
     *  row does not open behind the overlay. */
    onClickCapture(event) {
      if (Date.now() - pressRef.current.firedAt < 700) {
        event.preventDefault();
        event.stopPropagation();
      }
    },
  };
}
