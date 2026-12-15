import { useEffect, useState } from "react";
import BrandLogo from "./BrandLogo";
import { invoke, isTauri, listen } from "../bridge";
import { errorMessage } from "../errorText";
import { openDownloadPage } from "../downloadLink";
import { formatBytes } from "../format";
import type { EngineEvent, ReleaseInfo } from "../types";

export { isNewerVersion } from "../updateCheck";

type Step = "idle" | "checking" | "downloading" | "installing" | "ready";

/** Progress frames emitted by `install_desktop_update` (Windows/macOS/Linux). */
interface DesktopUpdateProgress {
  phase: "checking" | "downloading" | "installing" | "restarting";
  downloaded?: number;
  total?: number;
  version?: string;
}

/** Public page with the installers, used when the signed update fails. */

export function UpdatePanel({
  release,
  showSkip = false,
  onSkip,
}: {
  release: ReleaseInfo;
  showSkip?: boolean;
  onSkip?: () => void;
}) {
  const [step, setStep] = useState<Step>("idle");
  const [downloaded, setDownloaded] = useState(0);
  const [total, setTotal] = useState(release.size);
  const [path, setPath] = useState<string | null>(null);
  const [status, setStatus] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  // Windows desktop uses the signed `tauri-plugin-updater` flow (progress bar,
  // passive NSIS install, automatic restart). Android keeps the APK bridge and
  // the web build refreshes through its service worker.
  const [seamless, setSeamless] = useState(false);

  // Reset when a different release is rendered in the same panel.
  useEffect(() => {
    setStep("idle");
    setDownloaded(0);
    setTotal(release.size);
    setPath(null);
    setStatus(null);
    setError(null);
  }, [release.filename, release.version, release.size]);

  useEffect(() => {
    if (!isTauri()) return;
    let disposed = false;
    void invoke<string>("current_platform")
      .then((platform) => {
        if (!disposed) setSeamless(platform === "windows");
      })
      .catch(() => {
        /* older shell without the command keeps the manual installer flow */
      });
    return () => {
      disposed = true;
    };
  }, []);

  useEffect(() => {
    let disposed = false;
    const unlisten = listen<EngineEvent>("engine-event", (event) => {
      if (disposed || event.payload.type !== "update_progress") return;
      setDownloaded(event.payload.data.downloaded);
      setTotal(event.payload.data.total || release.size);
    });
    return () => {
      disposed = true;
      void unlisten.then((fn) => fn());
    };
  }, [release.size]);

  useEffect(() => {
    if (!seamless) return;
    let disposed = false;
    const unlisten = listen<DesktopUpdateProgress>("desktop-update-progress", (event) => {
      if (disposed) return;
      const frame = event.payload;
      if (frame.phase === "checking") {
        setStep("checking");
      } else if (frame.phase === "downloading") {
        setStep("downloading");
        setDownloaded(frame.downloaded ?? 0);
        setTotal(frame.total || release.size);
      } else if (frame.phase === "installing" || frame.phase === "restarting") {
        setStep("installing");
      }
    });
    return () => {
      disposed = true;
      void unlisten.then((fn) => fn());
    };
  }, [seamless, release.size]);

  async function download() {
    setError(null);
    setStatus(null);
    setStep("downloading");
    setDownloaded(0);
    setTotal(release.size);
    try {
      const saved = await invoke<string>("download_update", { release });
      setPath(saved);
      setStep("ready");
      setStatus("Готово");
    } catch (err) {
      setError(errorMessage(err));
      setStep("idle");
    }
  }

  async function install() {
    if (!path) return;
    setError(null);
    try {
      const bridge = (
        window as unknown as { MessegerApk?: { installApk?: (path: string) => void } }
      ).MessegerApk;
      if (bridge?.installApk) {
        bridge.installApk(path);
        setStatus("Открыт системный установщик");
      } else {
        await invoke("install_update", { path });
        setStatus("Установщик запущен");
      }
    } catch (err) {
      setError(errorMessage(err));
    }
  }

  /** Windows: download the signed package, verify it and restart into NSIS. */
  async function startSeamless() {
    setError(null);
    setStatus(null);
    setDownloaded(0);
    setTotal(release.size);
    setStep("checking");
    try {
      await invoke("install_desktop_update");
    } catch (err) {
      // The Rust side already returns a Russian explanation (network, missing
      // manifest, signature mismatch); keep the manual installer one tap away.
      setError(errorMessage(err));
      setStep("idle");
    }
  }

  if (release.testflight_url) {
    return (
      <div className="update-panel">
        <p className="muted small">
          Новая версия {release.version} доступна в TestFlight.
        </p>
        <div className="profile-actions">
          <button
            type="button"
            className="primary"
            onClick={() => void invoke("open_external", { url: release.testflight_url })}
          >
            Открыть TestFlight
          </button>
          {showSkip && (
            <button type="button" className="ghost" onClick={onSkip}>
              Пропустить
            </button>
          )}
        </div>
      </div>
    );
  }

  const percent = total > 0 ? Math.min(100, Math.round((downloaded / total) * 100)) : 0;

  const manualButton = (
    <button
      type="button"
      className="ghost"
      onClick={() => void openDownloadPage()}
    >
      Скачать установщик вручную
    </button>
  );

  return (
    <div className="update-panel">
      <div className="muted small">
        Версия {release.version} · {formatBytes(release.size)} · sha256{" "}
        {release.sha256.slice(0, 12)}…
      </div>
      {release.notes && <p className="muted small">{release.notes}</p>}

      {step === "idle" && (
        <div className="profile-actions">
          <button
            type="button"
            className="primary"
            onClick={() => void (seamless ? startSeamless() : download())}
          >
            {seamless ? "Обновить сейчас" : "Скачать обновление"}
          </button>
          {seamless && manualButton}
          {showSkip && (
            <button type="button" className="ghost" onClick={onSkip}>
              Пропустить
            </button>
          )}
        </div>
      )}

      {step === "checking" && <div className="muted small">Проверяем обновление…</div>}

      {step === "downloading" && (
        <div className="update-progress">
          <div className="update-progress-track">
            <div className="update-progress-fill" style={{ width: `${percent}%` }} />
          </div>
          <div className="muted small">
            Загрузка обновления {percent}% · {formatBytes(downloaded)} из{" "}
            {formatBytes(total || release.size)}
          </div>
        </div>
      )}

      {step === "installing" && (
        <div className="update-progress">
          <div className="update-progress-track">
            <div className="update-progress-fill" style={{ width: "100%" }} />
          </div>
          <div className="muted small">Установка и перезапуск…</div>
        </div>
      )}

      {step === "ready" && (
        <div className="profile-actions">
          <button type="button" className="primary" onClick={() => void install()}>
            Установить
          </button>
        </div>
      )}

      {status && <div className="muted small">{status}</div>}
      {error && (
        <div>
          <div className="login-error">{error}</div>
          <div className="profile-actions">{manualButton}</div>
        </div>
      )}
    </div>
  );
}

/** Startup prompt shown only when the published build is newer than this one. */
export default function UpdateModal({
  release,
  onSkip,
}: {
  release: ReleaseInfo;
  onSkip: () => void;
}) {
  return (
    <div className="modal-backdrop">
      <div className="modal update-modal">
        <div className="modal-head">
          <BrandLogo size={36} />
          <h3>Обновите приложение</h3>
        </div>
        <UpdatePanel release={release} showSkip onSkip={onSkip} />
      </div>
    </div>
  );
}
