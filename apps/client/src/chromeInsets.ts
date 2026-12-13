/**
 * Chrome insets for floating layers (message and chat menus).
 *
 * Those cards are positioned with `position: fixed` and explicit left/top from
 * the viewport, so they must know about everything the native shell paints
 * above the web view. On Windows the 28 px draggable title bar is real window
 * chrome: a card clamped only to `env(safe-area-inset-top)` slides under it and
 * blocks the buttons for as long as the menu is open. The PWA and Android keep
 * `--titlebar-height` at 0 px, so the layout there is unchanged.
 */

/** `--titlebar-height` in CSS pixels (28 on Windows, 0 in the PWA and Android). */
export function titlebarHeight(): number {
  if (typeof document === "undefined") return 0;
  const raw = window
    .getComputedStyle(document.documentElement)
    .getPropertyValue("--titlebar-height");
  const px = Number.parseFloat(raw);
  return Number.isFinite(px) && px > 0 ? px : 0;
}

/** CSS `env(safe-area-inset-*)` values plus the native title bar, in CSS pixels. */
export function readSafeInsets(): { top: number; bottom: number } {
  if (typeof document === "undefined") return { top: 0, bottom: 0 };
  const probe = document.createElement("div");
  probe.style.cssText =
    "position:fixed;left:-9999px;top:0;width:0;height:0;pointer-events:none;" +
    "padding-top:env(safe-area-inset-top);padding-bottom:env(safe-area-inset-bottom);";
  document.body.appendChild(probe);
  const style = window.getComputedStyle(probe);
  const top = (Number.parseFloat(style.paddingTop) || 0) + titlebarHeight();
  const bottom = Number.parseFloat(style.paddingBottom) || 0;
  probe.remove();
  return { top, bottom };
}
