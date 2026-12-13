/**
 * Keyboard handling for the iOS standalone PWA.
 *
 * The app frame is pinned to the physical window with `position: fixed;
 * inset: 0` (see the `.app` rule in `styles.css`). It deliberately does **not**
 * take its height from `visualViewport.height`: in iOS standalone that value
 * can under-report the screen height while the keyboard is closed, and cutting
 * `.app` to it left a strip of empty background under the composer.
 *
 * The visible viewport is only used to detect the software keyboard. When a
 * text field is focused and the visible box is more than 100 px shorter than
 * the layout viewport, `--keyboard-offset` receives the covered height and the
 * app shrinks by exactly that much (composer sits on the keyboard). Otherwise
 * the offset is 0 and the app covers the whole screen.
 */
const KEYBOARD_MIN_COVERAGE = 100;

function isTextField(el: Element | null): boolean {
  return (
    el instanceof HTMLInputElement ||
    el instanceof HTMLTextAreaElement ||
    (el instanceof HTMLElement && el.isContentEditable)
  );
}

export function installViewportSync(): void {
  const vv = window.visualViewport;
  if (!vv) return;
  const root = document.documentElement;
  let frame = 0;

  const apply = () => {
    frame = 0;
    const covered = Math.max(0, window.innerHeight - vv.height - vv.offsetTop);
    const keyboard = isTextField(document.activeElement) && covered > KEYBOARD_MIN_COVERAGE;
    root.style.setProperty("--keyboard-offset", `${keyboard ? Math.round(covered) : 0}px`);
    root.classList.toggle("keyboard-open", keyboard);
  };

  const schedule = () => {
    if (frame) return;
    frame = window.requestAnimationFrame(apply);
  };

  apply();
  vv.addEventListener("resize", schedule);
  vv.addEventListener("scroll", schedule);
  window.addEventListener("orientationchange", schedule);
  // Focusing is what opens the keyboard; the delayed pass catches the final
  // height after the iOS animation without waiting for another resize event.
  window.addEventListener("focusin", () => {
    schedule();
    window.setTimeout(apply, 320);
  });
  window.addEventListener("focusout", () => window.setTimeout(apply, 320));
}
