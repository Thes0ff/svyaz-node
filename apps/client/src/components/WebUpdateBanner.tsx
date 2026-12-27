import { t as tr } from "../i18n.ts";
// «Доступна новая версия веб-приложения — Обновить».
//
// The service worker installs a freshly deployed bundle in the background;
// this bar appears once and reloads the page on demand. Desktop and Android
// shells never render it: they have their own updater.

import { useEffect, useState } from "react";
import { SW_UPDATE_EVENT, isTauriShell } from "../web/pwa";

export default function WebUpdateBanner() {
  const [visible, setVisible] = useState(false);
  const [busy, setBusy] = useState(false);

  useEffect(() => {
    if (isTauriShell() || !("serviceWorker" in navigator)) return;
    const show = () => setVisible(true);
    window.addEventListener(SW_UPDATE_EVENT, show);
    return () => window.removeEventListener(SW_UPDATE_EVENT, show);
  }, []);

  if (!visible) return null;

  async function apply() {
    setBusy(true);
    try {
      const registration = await navigator.serviceWorker.getRegistration();
      // The worker already calls `skipWaiting`; the message covers an older
      // deployed worker that only listens for the explicit request.
      registration?.waiting?.postMessage({ type: "skip-waiting" });
    } catch {
      /* reload below still fetches the new HTML */
    }
    window.location.reload();
  }

  return (
    <div className="web-update-banner" role="status" aria-live="polite">
      <span>{tr("WebUpdateBanner1511")}</span>
      <button type="button" className="primary small-btn" disabled={busy} onClick={() => void apply()}>
        {busy ? tr("AudioSettingsCard134") : tr("MessageBubble794")}
      </button>
      <button type="button" className="ghost small-btn" onClick={() => setVisible(false)}>
        {tr("LegalDocuments625")}
      </button>
    </div>
  );
}
