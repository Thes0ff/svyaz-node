import { t as tr } from "../i18n.ts";
/**
 * Minimal Telegram-Desktop-style window header for the native desktop build.
 *
 * The Tauri window is created with `decorations: false`, so the OS frame is
 * gone and this 28 px strip takes its place: a clean drag zone plus exactly
 * three caption buttons. It renders nothing in a browser/PWA, and nothing on
 * Android/iOS Tauri, where the system chrome stays in charge.
 *
 * The CSS class on `<html>` is what raises `--titlebar-height` from 0 to 28 px,
 * so the rest of the layout only reserves the strip on real desktop windows.
 */

import { useEffect, useState } from "react";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { invoke, isTauri } from "../bridge";

const DESKTOP_CLASS = "desktop-titlebar";
/** Platforms that keep their own system chrome (no custom header). */
const MOBILE_PLATFORMS = new Set(["android", "ios", "web"]);

function MinimizeIcon() {
  return (
    <svg width="11" height="11" viewBox="0 0 12 12" aria-hidden="true" focusable="false">
      <path d="M1.5 6h9" fill="none" stroke="currentColor" strokeWidth="1" strokeLinecap="round" />
    </svg>
  );
}

function MaximizeIcon() {
  return (
    <svg width="11" height="11" viewBox="0 0 12 12" aria-hidden="true" focusable="false">
      <rect
        x="1.5"
        y="1.5"
        width="9"
        height="9"
        fill="none"
        stroke="currentColor"
        strokeWidth="1"
      />
    </svg>
  );
}

function RestoreIcon() {
  return (
    <svg width="11" height="11" viewBox="0 0 12 12" aria-hidden="true" focusable="false">
      <path
        d="M3.5 3.5V1.5h7v7h-2"
        fill="none"
        stroke="currentColor"
        strokeWidth="1"
        strokeLinejoin="round"
      />
      <rect
        x="1.5"
        y="3.5"
        width="7"
        height="7"
        fill="none"
        stroke="currentColor"
        strokeWidth="1"
      />
    </svg>
  );
}

function CloseIcon() {
  return (
    <svg width="11" height="11" viewBox="0 0 12 12" aria-hidden="true" focusable="false">
      <path
        d="M1.9 1.9l8.2 8.2M10.1 1.9l-8.2 8.2"
        fill="none"
        stroke="currentColor"
        strokeWidth="1"
        strokeLinecap="round"
      />
    </svg>
  );
}

export default function WindowTitleBar() {
  const [enabled, setEnabled] = useState(false);
  const [maximized, setMaximized] = useState(false);

  useEffect(() => {
    if (!isTauri()) return;
    let alive = true;
    let unlisten: (() => void) | null = null;

    void (async () => {
      let platform: string;
      try {
        platform = await invoke<string>("current_platform");
      } catch {
        return;
      }
      if (!alive || MOBILE_PLATFORMS.has(platform)) return;

      const win = getCurrentWindow();
      // The class gates `--titlebar-height` and the `.app` offset in CSS.
      document.documentElement.classList.add(DESKTOP_CLASS);
      setEnabled(true);
      setMaximized(await win.isMaximized().catch(() => false));

      unlisten = await win.onResized(async () => {
        if (!alive) return;
        setMaximized(await win.isMaximized().catch(() => false));
      });
      if (!alive) {
        unlisten();
        unlisten = null;
      }
    })();

    return () => {
      alive = false;
      unlisten?.();
      document.documentElement.classList.remove(DESKTOP_CLASS);
    };
  }, []);

  if (!enabled) return null;

  // `data-tauri-drag-region` already maximizes on double click (Windows/Linux)
  // and treats <button> targets as clickable, so the buttons never start a drag.
  return (
    <div className="window-titlebar">
      <div className="window-titlebar-drag" data-tauri-drag-region />
      <div className="window-titlebar-controls">
        <button
          type="button"
          className="window-titlebar-button"
          aria-label={tr("CallOverlay180")}
          title={tr("CallOverlay180")}
          onClick={() => {
            void getCurrentWindow().minimize();
          }}
        >
          <MinimizeIcon />
        </button>
        <button
          type="button"
          className="window-titlebar-button"
          aria-label={maximized ? tr("WindowTitleBar1512") : tr("WindowTitleBar1513")}
          title={maximized ? tr("WindowTitleBar1512") : tr("WindowTitleBar1513")}
          onClick={() => {
            void getCurrentWindow().toggleMaximize();
          }}
        >
          {maximized ? <RestoreIcon /> : <MaximizeIcon />}
        </button>
        <button
          type="button"
          className="window-titlebar-button close"
          aria-label={tr("CallStartModal216")}
          title={tr("CallStartModal216")}
          // close() (not destroy()) so `CloseRequested` still runs the cold-tray
          // / active-call protection.
          onClick={() => {
            void getCurrentWindow().close();
          }}
        >
          <CloseIcon />
        </button>
      </div>
    </div>
  );
}
