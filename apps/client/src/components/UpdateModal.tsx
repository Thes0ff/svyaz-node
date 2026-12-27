import { t as tr } from "../i18n.ts";
import { useEffect, useState } from "react";
import BrandLogo from "./BrandLogo";
import { invoke, listen } from "../bridge";
import { desktopProgress, DEFAULT_RELEASES_PAGE, type DesktopUpdateProgress } from "../updateFeed";
import { openExternal } from "../links";
import { errorMessage } from "../errorText";
import { openDownloadPage } from "../downloadLink";
import { formatBytes } from "../format";
import type { EngineEvent, ReleaseInfo } from "../types";

export { isNewerVersion } from "../updateCheck";

type Step = "idle" | "checking" | "downloading" | "verifying" | "installing" | "ready";

export function UpdatePanel({
  release,
  showSkip = false,
  onSkip,
  onBusy,
}: {
  release: ReleaseInfo;
  showSkip?: boolean;
  onSkip?: () => void;
  onBusy?: (busy: boolean) => void;
}) {
  const [step, setStep] = useState<Step>("idle");
  const [downloaded, setDownloaded] = useState(0);
  const [total, setTotal] = useState(release.size);
  const [path, setPath] = useState<string | null>(null);
  const [status, setStatus] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const seamless = Boolean(release.feedUrl);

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
    if (seamless) return;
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
      setStatus(tr("FeedbackModal473"));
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
        setStatus(tr("UpdateModal1476"));
      } else {
        await invoke("install_update", { path });
        setStatus(tr("UpdateModal1477"));
      }
    } catch (err) {
      setError(errorMessage(err));
    }
  }

  async function startSeamless() {
    onBusy?.(true);
    setError(null);
    setStatus(null);
    setDownloaded(0);
    setTotal(release.size);
    setStep("checking");
    let stop: (() => void) | undefined;
    try {
      stop = await listen<DesktopUpdateProgress>("desktop-update-progress", ({ payload }) => {
        setStep(desktopProgress(payload).step);
        setDownloaded(payload.downloaded ?? 0);
        setTotal(payload.total ?? 0);
      });
      await invoke("install_desktop_update", {
        feedUrl: release.feedUrl, version: release.version, sha256: release.sha256,
      });
    } catch (err) {
      // The Rust side already returns a Russian explanation (network, missing
      // manifest, signature mismatch); keep the manual installer one tap away.
      setError(errorMessage(err));
      setStep("idle");
    } finally {
      stop?.();
      onBusy?.(false);
    }
  }

  if (release.testflight_url) {
    return (
      <div className="update-panel">
        <p className="muted small">
          {tr("UpdateModal1478")} {release.version} {tr("UpdateModal1479")}
        </p>
        <div className="profile-actions">
          <button
            type="button"
            className="primary"
            onClick={() => void invoke("open_external", { url: release.testflight_url })}
          >
            {tr("UpdateModal1480")}
          </button>
          {showSkip && (
            <button type="button" className="ghost" onClick={onSkip}>
              {tr("SecuritySettings977")}
            </button>
          )}
        </div>
      </div>
    );
  }

  const { percent } = desktopProgress({ phase: "downloading", downloaded, total });

  const manualButton = (
    <button
      type="button"
      className="ghost"
      onClick={() => seamless ? void openExternal(DEFAULT_RELEASES_PAGE, setError) : void openDownloadPage()}
    >
      {tr("SettingsScreen1236")}
    </button>
  );

  return (
    <div className="update-panel">
      <div className="muted small">
        {tr("SettingsScreen1232")} {release.version}{release.size ? ` · ${formatBytes(release.size)}` : ""} · sha256{" "}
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
            {seamless ? (error ? tr("MessageBubble796") : tr("PwaInstallHint913")) : tr("UpdateModal1481")}
          </button>
          {showSkip && (
            <button type="button" className="ghost" onClick={onSkip}>
              {tr("SecuritySettings977")}
            </button>
          )}
        </div>
      )}

      {step === "checking" && <div className="muted small">{tr("PinLockOverlay909")}</div>}
      {step === "verifying" && <div className="muted small">{tr("UpdateModal1482")}</div>}

      {step === "downloading" && (
        <div className="update-progress">
          <div className="update-progress-track">
            <div className="update-progress-fill" style={{ width: `${percent ?? 0}%` }} />
          </div>
          <div className="muted small">
            {tr("UpdateModal1483")}{percent !== null ? ` (${percent}%)` : ""} · {formatBytes(downloaded)}
            {total > 0 ? tr("UpdateModal1484", { v0: formatBytes(total) }) : ""}
          </div>
        </div>
      )}

      {step === "installing" && (
        <div className="update-progress">
          <div className="update-progress-track">
            <div className="update-progress-fill" style={{ width: "100%" }} />
          </div>
          <div className="muted small">{tr("UpdateModal1485")}</div>
        </div>
      )}

      {step === "ready" && (
        <div className="profile-actions">
          <button type="button" className="primary" onClick={() => void install()}>
            {tr("PwaInstallHint913")}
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
          <h3>{tr("UpdateModal1486")}</h3>
        </div>
        <UpdatePanel release={release} showSkip onSkip={onSkip} />
      </div>
    </div>
  );
}
