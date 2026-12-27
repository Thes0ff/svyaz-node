import { t as tr } from "../i18n.ts";
// «Мой сервер (на этом ПК)» — settings card for the embedded node (stage 1C).
//
// Desktop only: the card returns `null` on Android and in the PWA, so the same
// SettingsScreen keeps working everywhere. Every number shown here comes from
// `local_server_status` — the panel never guesses that the node is up, and the
// LAN/UPnP wording is the same honest text the onboarding wizard uses.

import { useCallback, useEffect, useRef, useState } from "react";
import QRCode from "qrcode";
import { BridgeClient } from "./BridgeSettings";
import { errorMessage } from "../errorText";
import Icon from "./Icon";
import {
  canRunLocalServer,
  formatUptime,
  localServerPickDataDir,
  localServerPair,
  type LocalServerPairRequest,
  type LocalServerPairQr,
  localServerRestart,
  localServerStart,
  localServerStatus,
  localServerStop,
  localServerUpdateConfig,
  missingServerMessage,
  reachabilityInfo,
  type LocalServerConfig,
  type LocalServerStatus,
} from "../localServer";
import { formatBytes } from "../format";
import LocalServerAccessBlock from "./LocalServerAccessBlock";
import { parseNodeAddress } from "../nodeSetup";

export default function LocalServerPanel({
  isAdmin,
  internet,
  onInternet,
  onMedia,
}: {
  isAdmin: boolean;
  internet: boolean;
  onInternet: () => void;
  onMedia: () => void;
}) {
  // The Rust commands refuse on mobile anyway; skipping the whole card also
  // keeps the settings list honest instead of showing a dead switch.
  if (!canRunLocalServer()) return null;
  return (
    <LocalServerPanelBody isAdmin={isAdmin} internet={internet} onInternet={onInternet} onMedia={onMedia} />
  );
}

function LocalServerPanelBody({
  isAdmin,
  internet,
  onInternet,
  onMedia,
}: {
  isAdmin: boolean;
  internet: boolean;
  onInternet: () => void;
  onMedia: () => void;
}) {
  const [status, setStatus] = useState<LocalServerStatus | null>(null);
  const [draft, setDraft] = useState<LocalServerConfig | null>(null);
  const [busy, setBusy] = useState(false);
  const [notice, setNotice] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [qr, setQr] = useState<string | null>(null);
  const [lanQr, setLanQr] = useState<string | null>(null);
  const [pairQr, setPairQr] = useState<string | null>(null);
  const [pairOpen, setPairOpen] = useState(false);
  const [pairAddress, setPairAddress] = useState("");
  const [pairCode, setPairCode] = useState("");
  const [pairExpiresAt, setPairExpiresAt] = useState<number | null>(null);
  const [pairNow, setPairNow] = useState(Date.now());
  const [pairRequests, setPairRequests] = useState<LocalServerPairRequest[]>([]);
  const [pairError, setPairError] = useState("");
  const mounted = useRef(true);

  const apply = useCallback((next: LocalServerStatus) => {
    if (!mounted.current) return;
    setStatus(next);
    setDraft(next.config);
  }, []);

  useEffect(() => {
    mounted.current = true;
    void localServerStatus()
      .then(apply)
      .catch((err) => setError(errorMessage(err)));
    return () => {
      mounted.current = false;
    };
  }, [apply]);

  // Uptime and reachability change on their own; a live panel is the point.
  useEffect(() => {
    if (!status?.running) return;
    const timer = window.setInterval(() => {
      void localServerStatus()
        .then((next) => {
          if (!mounted.current) return;
          setStatus(next);
        })
        .catch(() => undefined);
    }, 5_000);
    return () => window.clearInterval(timer);
  }, [status?.running]);

  const config = draft ?? status?.config ?? null;
  // The setup link carries a one-time token, so the QR is regenerated only when
  // the link itself changes. A configured node has none: no dead QR is shown.
  useEffect(() => {
    const link = status?.setup_link ?? null;
    if (!link) {
      setQr(null);
      return;
    }
    let cancelled = false;
    void QRCode.toDataURL(link, { margin: 1, width: 200, errorCorrectionLevel: "M" })
      .then((data) => {
        if (!cancelled) setQr(data);
      })
      .catch(() => {
        if (!cancelled) setQr(null);
      });
    return () => {
      cancelled = true;
    };
  }, [status?.setup_link]);

  const validLanUrl =
    status?.lan_urls.map(parseNodeAddress).find((url) => url?.startsWith("http://")) ?? null;
  const addresses =
    status?.lan_urls.filter((url) => /^http:\/\/[\d.]+:\d+$/.test(url) && parseNodeAddress(url)) ?? [];
  const pairUrl = addresses.includes(pairAddress) ? pairAddress : addresses[0];
  useEffect(() => {
    if (!status?.running || !pairOpen || internet) return;
    let active = true;
    let timer = 0;
    const refresh = async () => {
      try {
        const value = await localServerPair("list", "");
        if (active && Array.isArray(value)) {
          setPairRequests(value as LocalServerPairRequest[]);
        }
      } catch (err) {
        if (active) setPairError(errorMessage(err));
      }
      if (active) timer = window.setTimeout(refresh, 2_000);
    };
    void refresh();
    return () => {
      active = false;
      window.clearTimeout(timer);
    };
  }, [status?.running, pairOpen, internet]);

  useEffect(() => {
    if (!pairExpiresAt) return;
    const timer = window.setInterval(() => setPairNow(Date.now()), 1_000);
    return () => window.clearInterval(timer);
  }, [pairExpiresAt]);

  async function createPairQr() {
    if (!pairUrl) return;
    setPairError("");
    setPairQr(null);
    setPairCode("");
    setPairExpiresAt(null);
    try {
      const payload = (await localServerPair("create", pairUrl)) as LocalServerPairQr;
      const code = JSON.stringify(payload);
      const data = await QRCode.toDataURL(code, { margin: 4, width: 320, errorCorrectionLevel: "M" });
      setPairCode(code);
      setPairQr(data);
      setPairExpiresAt(payload.expires_at);
      setPairNow(Date.now());
    } catch (err) {
      setPairError(errorMessage(err));
    }
  }

  async function pairAction(action: "approve" | "reject" | "revoke", id: string) {
    setPairError("");
    try {
      await localServerPair(action, id);
      setPairRequests((current) =>
        action === "approve"
          ? current.map((request) => (request.id === id ? { ...request, status: "approved" } : request))
          : current.filter((request) => request.id !== id),
      );
    } catch (err) {
      setPairError(errorMessage(err));
    }
  }
  useEffect(() => {
    if (!validLanUrl) {
      setLanQr(null);
      return;
    }
    let cancelled = false;
    void QRCode.toDataURL(validLanUrl, { margin: 1, width: 200, errorCorrectionLevel: "M" })
      .then((data) => {
        if (!cancelled) setLanQr(data);
      })
      .catch(() => {
        if (!cancelled) setLanQr(null);
      });
    return () => {
      cancelled = true;
    };
  }, [validLanUrl]);

  async function copyLanAddress() {
    if (!validLanUrl) return;
    try {
      await navigator.clipboard.writeText(validLanUrl);
      setNotice(tr("LocalServerPanel671"));
      setError(null);
    } catch {
      setError(tr("LocalServerPanel672"));
    }
  }

  const network = status ? reachabilityInfo(status.reachability, status.external_url) : null;
  const missing = status && !status.available ? missingServerMessage(status.is_dev_build) : null;
  const dirty =
    Boolean(config && status) &&
    (config!.port !== status!.config.port ||
      config!.node_name !== status!.config.node_name ||
      config!.upnp_enabled !== status!.config.upnp_enabled ||
      config!.data_dir !== status!.config.data_dir ||
      config!.autostart_with_system !== status!.config.autostart_with_system);

  async function act(run: () => Promise<LocalServerStatus>, message?: string) {
    setBusy(true);
    setError(null);
    setNotice(null);
    try {
      apply(await run());
      if (message) setNotice(message);
    } catch (err) {
      setError(errorMessage(err));
    } finally {
      setBusy(false);
    }
  }

  async function save() {
    if (!config) return;
    setBusy(true);
    setError(null);
    setNotice(null);
    try {
      const next = await localServerUpdateConfig(config);
      apply(next);
      setNotice(next.running ? tr("LocalServerPanel673") : tr("LocalServerPanel674"));
    } catch (err) {
      setError(errorMessage(err));
    } finally {
      setBusy(false);
    }
  }

  async function pickDataDir() {
    setError(null);
    try {
      const path = await localServerPickDataDir();
      if (!path || !config) return;
      setDraft({ ...config, data_dir: path });
      setNotice(tr("LocalServerPanel675"));
    } catch (err) {
      setError(errorMessage(err));
    }
  }

  return (
    <>
      <div className="card local-server-card">
        {!status && !error && <p className="muted small">{tr("CreateServerWizard420")}</p>}

        {status && (
          <>
            {internet ? (
              <LocalServerAccessBlock
                standalone
                status={status}
                bridgeClient={
                  status.running &&
                  status.node_id &&
                  (isAdmin || status.setup_required) && (
                    <BridgeClient
                      key={status.node_id}
                      network={{ ...status, node_id: status.node_id }}
                      initial={status.config.bridge_upstream_url}
                      setup={status.setup_required}
                      persist={async (url) => {
                        const next = await localServerUpdateConfig({
                          ...status.config,
                          bridge_upstream_url: url,
                        });
                        setStatus(next);
                        setDraft((old) => old && { ...old, bridge_upstream_url: url });
                      }}
                    />
                  )
                }
                onSaved={(next) => {
                  setStatus(next);
                  setDraft((old) => old && { ...old, ...next.config });
                }}
              />
            ) : (
              <>
                <div className="node-card-head">
                  <div>
                    <div className="setting-title">{status.node_name ?? status.config.node_name}</div>
                    <div className="muted small">
                      {status.running
                        ? tr("LocalServerPanel676", { v0: formatUptime(status.uptime_secs), v1: status.config.port })
                        : status.available
                          ? null
                          : tr("LocalServerPanel677")}
                    </div>
                  </div>
                  <span className={status.running ? "node-badge open" : "node-badge"}>
                    {status.running ? tr("CreateServerWizard424") : tr("CreateServerWizard425")}
                  </span>
                </div>

                {status.available ? (
                  <div className="node-connect-actions">
                    {status.running ? (
                      <>
                        <button
                          type="button"
                          className="ghost"
                          disabled={busy}
                          onClick={() => void act(localServerStop, tr("LocalServerPanel678"))}
                        >
                          {tr("CreateServerWizard433")}
                        </button>
                        <button
                          type="button"
                          className="ghost"
                          disabled={busy}
                          onClick={() => void act(localServerRestart, tr("LocalServerPanel679"))}
                        >
                          <Icon name="refresh" size={14} /> {tr("LocalServerPanel680")}
                        </button>
                      </>
                    ) : (
                      <button
                        type="button"
                        className="primary"
                        disabled={busy}
                        onClick={() => void act(localServerStart, tr("CreateServerWizard424"))}
                      >
                        {tr("CreateServerWizard431")}
                      </button>
                    )}
                  </div>
                ) : (
                  <div className="node-note warn">
                    <strong>{missing?.title}</strong>
                    <p className="muted small">{missing?.text}</p>
                  </div>
                )}

                {status.running && network && (
                  <div
                    className={`node-note${
                      network.tone === "ok" ? " ok" : network.tone === "warn" ? " warn" : ""
                    }`}
                  >
                    <strong>{network.title}.</strong>
                    <p className="muted small">{network.text}</p>
                    {status.upnp_error && <p className="muted small">UPnP: {status.upnp_error}</p>}
                  </div>
                )}

                <button type="button" className="settings-link" onClick={onInternet}>
                  <Icon name="globe" size={18} />
                  <span>{tr("LocalServerPanel681")}</span>
                  <Icon name="chevron-right" size={16} />
                </button>
                {status.running && validLanUrl && (
                  <details className="local-lan-block">
                    <summary className="setting-title">{tr("LocalServerPanel682")}</summary>
                    <div className="node-fingerprint-row local-lan-row">
                      <span className="muted small">{tr("LocalServerPanel683")}</span>
                      <span className="node-fingerprint">{validLanUrl}</span>
                    </div>
                    {lanQr && (
                      <div className="local-qr">
                        <img src={lanQr} alt={tr("LocalServerPanel684")} width={200} height={200} />
                      </div>
                    )}
                    <p className="muted small">
                      {tr("LocalServerPanel685")}
                    </p>
                    {/Windows/i.test(navigator.userAgent) && (
                      <p className="muted small">
                        {tr("LocalServerPanel686")} {status.config.port} {tr("LocalServerPanel687")}
                      </p>
                    )}
                    <button type="button" className="ghost small-btn" onClick={() => void copyLanAddress()}>
                      {tr("LocalServerPanel688")}
                    </button>
                  </details>
                )}

                {status.running && (
                  <details
                    open={pairOpen}
                    className="local-lan-block"
                    onToggle={(event) => setPairOpen(event.currentTarget.open)}
                  >
                    <summary className="setting-title">{tr("LocalServerPanel689")}</summary>
                    <p className="muted small">
                      {tr("LocalServerPanel690")}
                    </p>
                    {pairUrl ? (
                      <select
                        aria-label={tr("LocalServerPanel691")}
                        value={pairUrl}
                        onChange={(event) => {
                          setPairAddress(event.target.value);
                          setPairQr(null);
                          setPairExpiresAt(null);
                        }}
                      >
                        {addresses.map((url) => (
                          <option key={url}>{url}</option>
                        ))}
                      </select>
                    ) : (
                      <p>{tr("LocalServerPanel692")}</p>
                    )}
                    <button
                      type="button"
                      disabled={!pairUrl}
                      className="ghost small-btn"
                      onClick={() => void createPairQr()}
                    >
                      {tr("LocalServerPanel693")}
                    </button>
                    {pairExpiresAt && pairExpiresAt <= pairNow ? (
                      <p role="status">{tr("LocalServerPanel694")}</p>
                    ) : (
                      pairQr && (
                        <>
                          <div className="local-qr">
                            <img
                              src={pairQr}
                              alt={tr("LocalServerPanel695")}
                              style={{ width: 320, maxWidth: "100%" }}
                            />
                          </div>
                          <p className="muted small">
                            {tr("LocalServerPanel696")} {Math.max(0, Math.ceil((pairExpiresAt! - pairNow) / 1000))} {tr("LocalServerPanel697")}
                          </p>
                          <div className="address-copy-row">
                            <input
                              aria-label={tr("LocalServerPanel698")}
                              readOnly
                              value={pairCode}
                              onFocus={(e) => e.target.select()}
                            />
                            <button
                              type="button"
                              className="ghost small-btn"
                              onClick={() =>
                                void navigator.clipboard
                                  .writeText(pairCode)
                                  .then(() => setPairError(""))
                                  .catch(() => setPairError(tr("LocalServerPanel699")))
                              }
                            >
                              {tr("LocalServerPanel700")}
                            </button>
                          </div>
                        </>
                      )
                    )}
                    {pairRequests.map((request) => (
                      <div className="settings-row" key={request.id}>
                        <div>
                          <div className="setting-title">{tr("LocalServerPanel701")} {request.user_id}</div>
                          <div className="muted small">
                            {tr("LocalServerPanel702")} <strong>{request.sas}</strong> ·{" "}
                            {request.status === "pending" ? tr("LocalServerPanel703") : tr("LocalServerPanel704")}
                          </div>
                        </div>
                        {request.status === "pending" ? (
                          <div className="node-connect-actions">
                            <button
                              type="button"
                              className="primary small-btn"
                              onClick={() => void pairAction("approve", request.id)}
                            >
                              {tr("LocalServerPanel705")}
                            </button>
                            <button
                              type="button"
                              className="ghost small-btn"
                              onClick={() => void pairAction("reject", request.id)}
                            >
                              {tr("ToastApp51")}
                            </button>
                          </div>
                        ) : (
                          <button
                            type="button"
                            className="ghost small-btn"
                            onClick={() => void pairAction("revoke", request.id)}
                          >
                            {tr("GuestInvites582")}
                          </button>
                        )}
                      </div>
                    ))}
                    {pairError && (
                      <div className="login-error" role="alert">
                        {pairError}
                      </div>
                    )}
                  </details>
                )}

                {status.setup_required && status.setup_link && (
                  <div className="node-note">
                    <p className="muted small">
                      {tr("LocalServerPanel706")}
                    </p>
                    {qr && (
                      <div className="local-qr">
                        <img src={qr} alt={tr("CreateServerWizard427")} width={200} height={200} />
                      </div>
                    )}
                  </div>
                )}

                {config && (
                  <div className="local-server-form">
                    <label className="field">
                      <span className="muted small">{tr("LocalServerPanel707")}</span>
                      <input
                        value={config.node_name}
                        maxLength={64}
                        onChange={(event) => setDraft({ ...config, node_name: event.target.value })}
                      />
                    </label>
                    <label className="field">
                      <span className="muted small">{tr("LocalServerPanel708")}</span>
                      <input
                        type="number"
                        min={1}
                        max={65535}
                        value={config.port}
                        onChange={(event) => setDraft({ ...config, port: Number(event.target.value) || 0 })}
                      />
                    </label>

                    <div className="settings-row">
                      <div>
                        <div className="setting-title">{tr("LocalServerPanel709")}</div>
                        <div className="muted small">
                          {tr("LocalServerPanel710")}
                        </div>
                      </div>
                      <button
                        type="button"
                        className={`switch${config.upnp_enabled ? " on" : ""}`}
                        aria-pressed={config.upnp_enabled}
                        onClick={() => setDraft({ ...config, upnp_enabled: !config.upnp_enabled })}
                      >
                        <span className="switch-knob" />
                      </button>
                    </div>

                    <div className="settings-row">
                      <div>
                        <div className="setting-title">{tr("LocalServerPanel711")}</div>
                        <div className="muted small">
                          {tr("LocalServerPanel712")}
                        </div>
                      </div>
                      <button
                        type="button"
                        className={`switch${config.autostart_with_system ? " on" : ""}`}
                        aria-pressed={config.autostart_with_system}
                        onClick={() =>
                          setDraft({
                            ...config,
                            autostart_with_system: !config.autostart_with_system,
                          })
                        }
                      >
                        <span className="switch-knob" />
                      </button>
                    </div>

                    <div className="settings-row">
                      <div>
                        <div className="setting-title">{tr("LocalServerPanel713")}</div>
                        <div className="muted small local-path">{config.data_dir}</div>
                        <div className="muted small">
                          {tr("LocalServerPanel714")} {formatBytes(status.data_bytes)}{tr("LocalServerPanel715")}
                        </div>
                      </div>
                      <button type="button" className="ghost small-btn" onClick={() => void pickDataDir()}>
                        {tr("ChatInfoModal286")}
                      </button>
                    </div>

                    {isAdmin && (
                      <div className="settings-row">
                        <div>
                          <div className="setting-title">{tr("LocalServerPanel716")}</div>
                          <div className="muted small">
                            {tr("LocalServerPanel717")}
                          </div>
                        </div>
                        <button type="button" className="ghost small-btn" onClick={onMedia}>
                          {tr("LocalServerPanel718")}
                        </button>
                      </div>
                    )}

                    <div className="node-connect-actions">
                      <button
                        type="button"
                        className="primary"
                        disabled={busy || !dirty}
                        onClick={() => void save()}
                      >
                        {busy ? tr("ChatInfoModal270") : tr("ChatInfoModal290")}
                      </button>
                      <button
                        type="button"
                        className="ghost"
                        disabled={busy || !dirty}
                        onClick={() => setDraft(status.config)}
                      >
                        {tr("ChatInfoModal298")}
                      </button>
                    </div>
                    {dirty && status.running && (
                      <p className="muted small">
                        {tr("LocalServerPanel719")}
                      </p>
                    )}
                  </div>
                )}

                <details>
                  <summary className="setting-title">{tr("LocalServerPanel720")}</summary>
                  <div className="node-fingerprint-row">
                    <span className="node-fingerprint local-path">{status.log_path}</span>
                    <button
                      type="button"
                      className="ghost small-btn"
                      onClick={() =>
                        void navigator.clipboard
                          .writeText(status.log_path)
                          .then(() => setNotice(tr("LocalServerPanel721")))
                          .catch(() => setError(tr("LocalServerPanel722")))
                      }
                    >
                      {tr("LocalServerPanel723")}
                    </button>
                  </div>
                  {!!status.log_tail?.length && <pre className="diag-view">{status.log_tail.join("\n")}</pre>}
                </details>
              </>
            )}
            {status.last_error && <div className="login-error">{errorMessage(status.last_error)}</div>}
            {error && <div className="login-error">{error}</div>}
            {notice && <div className="node-note ok">{notice}</div>}
          </>
        )}

        {!status && error && <div className="login-error">{error}</div>}
      </div>
    </>
  );
}
