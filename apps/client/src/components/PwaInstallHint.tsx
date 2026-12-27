import { t as tr } from "../i18n.ts";
import { useEffect, useState } from "react";
import BrandLogo from "./BrandLogo";
import {
  dismissInstallHint,
  installHintDismissed,
  isIosBrowser,
  isStandaloneApp,
  shouldOfferInstall,
} from "../web/pwa";

/**
 * Dismissible «Добавить на экран «Домой»» card.
 *
 * iPhone Safari does not expose an install API, so the only honest thing is to
 * explain the two taps. On Android/Chrome the `beforeinstallprompt` event is
 * used when the browser offers it. Never rendered inside the Tauri shell.
 */
export default function PwaInstallHint() {
  const [visible, setVisible] = useState(false);
  const [promptEvent, setPromptEvent] = useState<
    (Event & { prompt: () => Promise<void> }) | null
  >(null);
  const ios = isIosBrowser();

  useEffect(() => {
    if (isStandaloneApp() || installHintDismissed()) return;
    if (shouldOfferInstall()) setVisible(true);
    const handler = (event: Event) => {
      event.preventDefault();
      setPromptEvent(event as Event & { prompt: () => Promise<void> });
      setVisible(true);
    };
    window.addEventListener("beforeinstallprompt", handler);
    return () => window.removeEventListener("beforeinstallprompt", handler);
  }, []);

  if (!visible) return null;

  return (
    <div className="pwa-hint" role="status">
      <BrandLogo size={40} className="pwa-hint-logo" />
      <div className="pwa-hint-text">
        <strong>{tr("PwaInstallHint910")}</strong>
        <span className="muted small">
          {ios
            ? tr("PwaInstallHint911")
            : tr("PwaInstallHint912")}
        </span>
      </div>
      <div className="pwa-hint-actions">
        {promptEvent && (
          <button
            type="button"
            className="primary small-btn"
            onClick={() => {
              void promptEvent.prompt();
              setVisible(false);
            }}
          >
            {tr("PwaInstallHint913")}
          </button>
        )}
        <button
          type="button"
          className="ghost small-btn"
          onClick={() => {
            dismissInstallHint();
            setVisible(false);
          }}
        >
          {ios ? tr("PwaInstallHint914") : tr("LegalDocuments625")}
        </button>
      </div>
    </div>
  );
}
