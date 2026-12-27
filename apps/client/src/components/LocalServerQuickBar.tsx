import { t as tr } from "../i18n.ts";
// Compact «Мой сервер» bar for the pre-login / node-connect screens (desktop
// only). It appears when the embedded node was enabled earlier or the pinned
// node points at loopback, so a stopped local node can never trap the user on
// the login or "узел недоступен" screen. Configuration (port, external address,
// bridge, log tail) is available without signing in.

import { useCallback, useEffect, useState } from "react";
import { listen } from "../bridge";
import {
  LOCAL_SERVER_RECHECK_EVENT,
  LOCAL_SERVER_STATUS_EVENT,
  canRunLocalServer,
  localServerRestart,
  localServerStart,
  localServerStatus,
  localServerStatusLabel,
  localServerUpdateConfig,
  shouldShowLocalServerBar,
  type LocalServerStatus,
} from "../localServer";
import { errorMessage } from "../errorText";
import LocalServerAccessBlock from "./LocalServerAccessBlock";

export default function LocalServerQuickBar({
  pinnedUrl,
  pinnedNodeId,
  onServerChanged,
}: {
  pinnedUrl?: string | null;
  pinnedNodeId?: string | null;
  onServerChanged?: () => Promise<void> | void;
}) {
  const [status, setStatus] = useState<LocalServerStatus | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [modalOpen, setModalOpen] = useState(false);
  const [portDraft, setPortDraft] = useState("");
  const [savingPort, setSavingPort] = useState(false);
  const [portNotice, setPortNotice] = useState<string | null>(null);

  const load = useCallback(async () => {
    if (!canRunLocalServer()) return;
    try {
      const next = await localServerStatus();
      setStatus(next);
    } catch {
      /* PWA/mobile or a transient IPC failure: the bar simply stays hidden */
    }
  }, []);

  useEffect(() => {
    void load();
    const timer = window.setInterval(() => void load(), 3_500);
    const onFocus = () => void load();
    const onVisible = () => {
      if (document.visibilityState === "visible") void load();
    };
    const onRecheck = () => void load();
    window.addEventListener("focus", onFocus);
    document.addEventListener("visibilitychange", onVisible);
    window.addEventListener(LOCAL_SERVER_RECHECK_EVENT, onRecheck);
    let disposed = false;
    let unlisten: (() => void) | null = null;
    void listen(LOCAL_SERVER_STATUS_EVENT, () => {
      if (!disposed) void load();
    })
      .then((off) => {
        if (disposed) off();
        else unlisten = off;
      })
      .catch(() => undefined);
    return () => {
      disposed = true;
      window.clearInterval(timer);
      window.removeEventListener("focus", onFocus);
      document.removeEventListener("visibilitychange", onVisible);
      window.removeEventListener(LOCAL_SERVER_RECHECK_EVENT, onRecheck);
      unlisten?.();
    };
  }, [load]);

  useEffect(() => {
    if (status) setPortDraft(String(status.config.port));
  }, [status?.config.port]);

  if (!canRunLocalServer()) return null;
  if (!shouldShowLocalServerBar(status, pinnedUrl, pinnedNodeId)) return null;
  const current = status!;
  const label = localServerStatusLabel(current);

  async function run(action: "start" | "restart") {
    setBusy(true);
    setError(null);
    try {
      const next =
        action === "restart"
          ? await localServerRestart()
          : await localServerStart();
      setStatus(next);
      await onServerChanged?.();
    } catch (err) {
      setError(errorMessage(err));
      await load();
    } finally {
      setBusy(false);
    }
  }

  async function savePort() {
    const port = Number.parseInt(portDraft, 10);
    if (!Number.isFinite(port) || port < 1 || port > 65535) {
      setError(tr("LocalServerQuickBar724"));
      return;
    }
    setSavingPort(true);
    setError(null);
    setPortNotice(null);
    try {
      const next = await localServerUpdateConfig({ ...current.config, port });
      setStatus(next);
      await onServerChanged?.();
      setPortNotice(tr("LocalServerQuickBar725"));
    } catch (err) {
      setError(errorMessage(err));
    } finally {
      setSavingPort(false);
    }
  }

  return (
    <>
      <div className="local-quickbar" role="status" aria-label={tr("LocalServerQuickBar726")}>
        <div className="local-quickbar-head">
          <strong>{tr("LocalServerQuickBar726")}</strong>
          <span
            className={`node-badge${current.running ? " open" : label === tr("LocalServerQuickBar727") ? " warn" : ""}`}
          >
            {label}
          </span>
          <span className="muted small">{tr("LocalServerQuickBar728")} {current.config.port}</span>
        </div>
        {current.last_error && (
          <div className="local-quickbar-error">{current.last_error}</div>
        )}
        {error && <div className="login-error">{error}</div>}
        <div className="node-connect-actions">
          <button
            type="button"
            className="primary small-btn"
            disabled={busy}
            onClick={() => void run(current.running ? "restart" : "start")}
          >
            {busy
              ? tr("LocalServerQuickBar729")
              : current.running
                ? tr("LocalServerPanel680")
                : tr("LocalServerQuickBar730")}
          </button>
          <button
            type="button"
            className="ghost small-btn"
            onClick={() => {
              setPortDraft(String(current.config.port));
              setPortNotice(null);
              setError(null);
              setModalOpen(true);
            }}
          >
            {tr("LocalServerQuickBar731")}
          </button>
        </div>
      </div>

      {modalOpen && (
        <div
          className="modal-backdrop"
          role="dialog"
          aria-modal="true"
          aria-label={tr("LocalServerQuickBar732")}
          onClick={(event) => {
            if (event.target === event.currentTarget) setModalOpen(false);
          }}
        >
          <div className="modal local-config-modal">
            <div className="modal-head">
              <h3>{tr("LocalServerQuickBar732")}</h3>
              <button
                type="button"
                className="icon"
                aria-label={tr("CallStartModal216")}
                onClick={() => setModalOpen(false)}
              >
                ×
              </button>
            </div>
            <p className="muted small">
              {tr("LocalServerQuickBar733")}
            </p>

            <label className="field">
              <span className="muted small">{tr("LocalServerPanel708")}</span>
              <div className="local-port-row">
                <input
                  type="number"
                  min={1}
                  max={65535}
                  value={portDraft}
                  onChange={(event) => setPortDraft(event.target.value)}
                />
                <button
                  type="button"
                  className="primary small-btn"
                  disabled={
                    savingPort ||
                    Number.parseInt(portDraft, 10) === current.config.port
                  }
                  onClick={() => void savePort()}
                >
                  {savingPort ? tr("ChatInfoModal270") : tr("LocalServerQuickBar734")}
                </button>
              </div>
            </label>
            {portNotice && <div className="node-note ok">{portNotice}</div>}

            <LocalServerAccessBlock
              status={current}
              onSaved={(next) => {
                setStatus(next);
                setPortDraft(String(next.config.port));
              }}
              onServerChanged={onServerChanged}
            />

            <div className="local-log-tail">
              <div className="setting-title">{tr("LocalServerQuickBar735")}</div>
              <pre>{current.log_tail.length ? current.log_tail.join("\n") : tr("LocalServerQuickBar736")}</pre>
            </div>
          </div>
        </div>
      )}
    </>
  );
}
