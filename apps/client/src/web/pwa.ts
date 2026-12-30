import { t as tr, locale, subscribeLanguage } from "../i18n.ts";
// Browser-only extras: service worker registration and install affordances.

import { pageBridge } from "../nodeSetup";
const HINT_KEY = "svyaz-node-install-hint-dismissed";

/** Window event fired when a freshly deployed service worker took control. */
export const SW_UPDATE_EVENT = "svyaz-node-sw-update";

export function isTauriShell(): boolean {
  return typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;
}

export function isIosBrowser(): boolean {
  const ua = navigator.userAgent;
  return /iPhone|iPad|iPod/i.test(ua) || (/Macintosh/i.test(ua) && navigator.maxTouchPoints > 1);
}

export function isStandaloneApp(): boolean {
  const ios = (navigator as unknown as { standalone?: boolean }).standalone === true;
  return ios || window.matchMedia("(display-mode: standalone)").matches;
}

/** Register `/sw.js` for the browser build (no-op inside Tauri). */
export function registerServiceWorker(): void {
  if (isTauriShell()) return;
  if (pageBridge) document.querySelector('link[rel="manifest"]')?.setAttribute("href", `${pageBridge}/manifest.webmanifest`);
  if (typeof navigator === "undefined" || !("serviceWorker" in navigator)) return;
  const start = () => {
    // Only a page that already had a controller can see a real update: the very
    // first activation must not pop the banner on a fresh install.
    const hadController = Boolean(navigator.serviceWorker.controller);
    navigator.serviceWorker
      .register("/sw.js", { scope: "/" })
      .then((registration) => {
        const syncLanguage = () => registration?.active?.postMessage({type: 'language', locale: locale()});
        subscribeLanguage(syncLanguage);
        void navigator.serviceWorker.ready.then(syncLanguage);
        navigator.serviceWorker.addEventListener('controllerchange', syncLanguage);
        if (hadController) {
          registration.addEventListener("updatefound", () => {
            const worker = registration.installing;
            if (!worker) return;
            worker.addEventListener("statechange", () => {
              if (worker.state === "installed") {
                window.dispatchEvent(new CustomEvent(SW_UPDATE_EVENT));
              }
            });
          });
        }
        // iOS standalone apps are resumed, not relaunched, and WebKit rarely
        // re-checks the worker on its own: ask on every return to the app so a
        // new release is not stuck behind the old cached bundle.
        let lastCheck = Date.now();
        document.addEventListener("visibilitychange", () => {
          if (document.visibilityState !== "visible") return;
          clearAppBadge();
          if (Date.now() - lastCheck < 60_000) return;
          lastCheck = Date.now();
          void registration.update().catch(() => undefined);
        });
      })
      .catch((error) => console.warn(tr("pwa1970"), error));
    clearAppBadge();
  };
  if (document.readyState === "complete") start();
  else window.addEventListener("load", start, { once: true });
}

/** The push handler sets a home-screen badge; opening the app clears it. */
function clearAppBadge(): void {
  const nav = navigator as Navigator & { clearAppBadge?: () => Promise<void> };
  if (typeof nav.clearAppBadge === "function") void nav.clearAppBadge().catch(() => undefined);
}

export function installHintDismissed(): boolean {
  try {
    return window.localStorage.getItem(HINT_KEY) === "1";
  } catch {
    return true;
  }
}

export function dismissInstallHint(): void {
  try {
    window.localStorage.setItem(HINT_KEY, "1");
  } catch {
    /* private mode — the hint will simply show again next launch */
  }
}

/** `true` when the card is worth showing at all. */
export function shouldOfferInstall(): boolean {
  if (isTauriShell() || isStandaloneApp()) return false;
  return isIosBrowser();
}

export interface BeforeInstallPromptEvent extends Event {
  prompt: () => Promise<void>;
  userChoice: Promise<{ outcome: "accepted" | "dismissed" }>;
}
