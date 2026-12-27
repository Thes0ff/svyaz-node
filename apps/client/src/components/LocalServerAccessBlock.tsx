import { t as tr } from "../i18n.ts";
// «Доступ из других сетей и городов»: the bridge is the primary scenario for
// home nodes behind CGNAT, while manual white-IP / VPN / UPnP setup lives in a
// collapsible «Для продвинутых» section. Shared by the pre-login modal, the
// create-server wizard and the settings panel; every save goes through
// `local_server_update_config`, which restarts the running node.

import { useEffect, useState, type ReactNode } from "react";
import { BridgeSection } from "./BridgeSettings";
import { copyToClipboard } from "../logExport";
import { errorMessage } from "../errorText";
import {
  advancedAccessOpenByDefault,
  bridgePublicUrl,
  bridgeStatusInfo,
  bridgeUpstreamInputState,
  hasBridgePublicConflict,
  homeNodeId,
  localServerUpdateConfig,
  publicAccessInfo,
  publicPortHint,
  publicUrlInputState,
  vpnNetworkName,
  type LocalServerConfig,
  type LocalServerStatus,
} from "../localServer";

export default function LocalServerAccessBlock({
  status,
  standalone = false,
  bridgeClient,
  onSaved,
  onServerChanged,
}: {
  status: LocalServerStatus;
  standalone?: boolean;
  bridgeClient?: ReactNode;
  onSaved?: (next: LocalServerStatus) => void;
  onServerChanged?: () => Promise<void> | void;
}) {
  const [publicDraft, setPublicDraft] = useState(status.config.public_url ?? "");
  const [bridgeDraft, setBridgeDraft] = useState(status.config.bridge_upstream_url ?? "");
  const [advancedOpen, setAdvancedOpen] = useState(() => advancedAccessOpenByDefault(status.config));
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const [copied, setCopied] = useState<string | null>(null);

  useEffect(() => {
    setPublicDraft(status.config.public_url ?? "");
  }, [status.config.public_url]);
  useEffect(() => {
    setBridgeDraft(status.config.bridge_upstream_url ?? "");
  }, [status.config.bridge_upstream_url]);

  const access = publicAccessInfo(status);
  const vpnUrls = status.vpn_urls.filter((url) => publicUrlInputState(url).ok);
  const publicState = publicUrlInputState(publicDraft);
  const bridgeState = bridgeUpstreamInputState(bridgeDraft, status);
  const savedPublic = status.config.public_url ?? "";
  const savedBridge = status.config.bridge_upstream_url ?? "";
  const publicDirty = publicState.ok && (publicState.value ?? "") !== savedPublic;
  const bridgeDirty = bridgeState.ok && (bridgeState.value ?? "") !== savedBridge;
  const nodeId = homeNodeId(status);
  const publicBridgeLink = bridgePublicUrl(status);
  const bridgeStatus = bridgeStatusInfo(status);
  const conflict = hasBridgePublicConflict(status.config, bridgeDraft);

  async function copy(value: string) {
    const ok = await copyToClipboard(value);
    setCopied(ok ? value : null);
  }

  async function savePatch(patch: Partial<LocalServerConfig>, message: string): Promise<boolean> {
    setBusy(true);
    setError(null);
    setNotice(null);
    try {
      const next = await localServerUpdateConfig({ ...status.config, ...patch });
      onSaved?.(next);
      await onServerChanged?.();
      setNotice(message);
      return true;
    } catch (err) {
      setError(errorMessage(err));
      return false;
    } finally {
      setBusy(false);
    }
  }

  async function savePublic() {
    if (!publicState.ok) {
      setError(publicState.error);
      return;
    }
    await savePatch(
      { public_url: publicState.value },
      publicState.value ? tr("LocalServerAccessBlock634") : tr("LocalServerAccessBlock635"),
    );
  }

  async function clearPublic() {
    if (await savePatch({ public_url: null }, tr("LocalServerAccessBlock636"))) {
      setPublicDraft("");
    }
  }

  async function useVpn(url: string) {
    setPublicDraft(url);
    await savePatch({ public_url: url }, tr("LocalServerAccessBlock637", { v0: vpnNetworkName(url) }));
  }

  async function saveBridge(disconnect = false) {
    if (!disconnect && !bridgeState.ok) {
      setError(bridgeState.error);
      return;
    }
    const value = disconnect ? null : bridgeState.value;
    const ok = await savePatch(
      { bridge_upstream_url: value },
      value ? tr("LocalServerAccessBlock638") : tr("LocalServerAccessBlock639"),
    );
    if (ok) setBridgeDraft(value ?? "");
  }

  async function toggleUpnp() {
    const next = !status.config.upnp_enabled;
    await savePatch(
      { upnp_enabled: next },
      next ? tr("LocalServerAccessBlock640") : tr("LocalServerAccessBlock641"),
    );
  }

  const bridge = (
    <div className="local-access-solution local-access-bridge">
      {bridgeClient || (
        <>
          <div className="setting-title">{tr("LocalServerAccessBlock642")}</div>
          <p className="muted small">
            {tr("LocalServerAccessBlock643")}
          </p>

          <div
            className={`node-note${
              bridgeStatus.tone === "ok" ? " ok" : bridgeStatus.tone === "warn" ? " warn" : ""
            }`}
            role="status"
          >
            <strong>{bridgeStatus.title}.</strong>
            <p className="muted small">{bridgeStatus.text}</p>
          </div>

          <label className="field">
            <span className="muted small">{tr("LocalServerAccessBlock644")}</span>
            <input
              value={bridgeDraft}
              onChange={(event) => {
                setBridgeDraft(event.target.value);
                setError(null);
                setNotice(null);
              }}
              placeholder="https://bridge.example.com"
              spellCheck={false}
              autoCapitalize="none"
              autoCorrect="off"
              autoComplete="off"
            />
          </label>
          {bridgeDraft.trim() !== "" && !bridgeState.ok && (
            <div className="login-error">{bridgeState.error}</div>
          )}
          <div className="node-connect-actions">
            <button
              type="button"
              className="primary small-btn"
              disabled={busy || !bridgeState.ok || !bridgeDirty || !bridgeState.value}
              onClick={() => void saveBridge(false)}
            >
              {busy ? tr("ChatInfoModal270") : savedBridge ? tr("LocalServerAccessBlock645") : tr("LocalServerAccessBlock646")}
            </button>
            {savedBridge && (
              <button
                type="button"
                className="ghost small-btn"
                disabled={busy}
                onClick={() => void saveBridge(true)}
              >
                {tr("LocalServerAccessBlock647")}
              </button>
            )}
          </div>

          {nodeId ? (
            <>
              <div className="node-fingerprint-row local-node-id-row">
                <span className="muted small">{tr("LocalServerAccessBlock648")}</span>
                <code className="node-fingerprint local-node-id">{nodeId}</code>
                <button type="button" className="ghost small-btn" onClick={() => void copy(nodeId)}>
                  {copied === nodeId ? tr("CreateServerWizard443") : tr("LocalServerAccessBlock649")}
                </button>
              </div>
              <p className="muted small">
                {tr("LocalServerAccessBlock650")}
              </p>
            </>
          ) : (
            <p className="muted small">
              {tr("LocalServerAccessBlock651")}
            </p>
          )}
        </>
      )}
      {conflict && (
        <div className="node-note warn">
          <strong>{tr("LocalServerAccessBlock652")}</strong>
          <p className="muted small">
            {tr("LocalServerAccessBlock653")}
          </p>
          <div className="node-connect-actions">
            <button
              type="button"
              className="ghost small-btn"
              disabled={busy}
              onClick={() => void clearPublic()}
            >
              {tr("LocalServerAccessBlock654")}
            </button>
          </div>
        </div>
      )}

      {publicBridgeLink && (
        <div className="local-access-result">
          <div className="setting-title">{tr("LocalServerAccessBlock655")}</div>
          <div className="address-copy-row">
            <code>{publicBridgeLink}</code>
            <button type="button" className="ghost small-btn" onClick={() => void copy(publicBridgeLink)}>
              {copied === publicBridgeLink ? tr("CreateServerWizard443") : tr("LocalServerAccessBlock656")}
            </button>
          </div>
        </div>
      )}
    </div>
  );

  return (
    <section className="local-access-block" aria-label={tr("LocalServerAccessBlock657")}>
      {standalone ? bridge : <BridgeSection status={status.bridge_status}>{bridge}</BridgeSection>}

      <div className="local-access-advanced">
        <button
          type="button"
          className="local-access-toggle"
          aria-expanded={advancedOpen}
          onClick={() => setAdvancedOpen((open) => !open)}
        >
          <span>{tr("LocalServerAccessBlock658")}</span>
          <span aria-hidden="true">{advancedOpen ? "▾" : "▸"}</span>
        </button>

        {advancedOpen && (
          <div className="local-access-advanced-body">
            <div className="node-note warn">
              <strong>{tr("LocalServerAccessBlock659")}</strong>
              <p className="muted small">
                {tr("LocalServerAccessBlock660")}
              </p>
            </div>

            {(access.mode === "configured" || access.mode === "upnp") && (
              <div
                className={`node-note${access.tone === "ok" ? " ok" : access.tone === "warn" ? " warn" : ""}`}
              >
                <strong>{access.title}.</strong>
                <p className="muted small">{access.text}</p>
                {access.url && (
                  <div className="address-copy-row">
                    <code>{access.url}</code>
                    <button type="button" className="ghost small-btn" onClick={() => void copy(access.url!)}>
                      {copied === access.url ? tr("CreateServerWizard443") : tr("CreateServerWizard444")}
                    </button>
                  </div>
                )}
              </div>
            )}

            <div className="local-access-subsection">
              <div className="setting-title">{tr("LocalServerAccessBlock661")}</div>
              <label className="field">
                <span className="muted small">{tr("LocalServerAccessBlock662")}</span>
                <input
                  value={publicDraft}
                  onChange={(event) => {
                    setPublicDraft(event.target.value);
                    setError(null);
                    setNotice(null);
                  }}
                  placeholder="https://203.0.113.7:8443"
                  spellCheck={false}
                  autoCapitalize="none"
                  autoCorrect="off"
                  autoComplete="off"
                />
              </label>
              <p className="muted small">{publicPortHint(status.config.port)}</p>
              {publicDraft.trim() !== "" && !publicState.ok && (
                <div className="login-error">{publicState.error}</div>
              )}
              <div className="node-connect-actions">
                <button
                  type="button"
                  className="primary small-btn"
                  disabled={busy || !publicDirty}
                  onClick={() => void savePublic()}
                >
                  {busy
                    ? tr("ChatInfoModal270")
                    : publicState.value
                      ? tr("LocalServerAccessBlock663")
                      : tr("LocalServerAccessBlock664")}
                </button>
              </div>
            </div>

            <div className="settings-row">
              <div>
                <div className="setting-title">{tr("LocalServerAccessBlock665")}</div>
                <div className="muted small">
                  {tr("LocalServerAccessBlock666")}
                </div>
              </div>
              <button
                type="button"
                className={`switch${status.config.upnp_enabled ? " on" : ""}`}
                aria-pressed={status.config.upnp_enabled}
                aria-label={tr("LocalServerAccessBlock667")}
                disabled={busy}
                onClick={() => void toggleUpnp()}
              >
                <span className="switch-knob" />
              </button>
            </div>

            {vpnUrls.length > 0 && (
              <div className="local-access-subsection">
                <div className="setting-title">{tr("LocalServerAccessBlock668")}</div>
                {vpnUrls.map((url) => (
                  <div className="address-copy-row" key={url}>
                    <span className="muted small">{vpnNetworkName(url)}</span>
                    <code>{url}</code>
                    <button type="button" className="ghost small-btn" onClick={() => void copy(url)}>
                      {copied === url ? tr("CreateServerWizard443") : tr("CreateServerWizard444")}
                    </button>
                    <button
                      type="button"
                      className="ghost small-btn"
                      disabled={busy || savedPublic === url}
                      onClick={() => void useVpn(url)}
                    >
                      {tr("LocalServerAccessBlock669")}
                    </button>
                  </div>
                ))}
              </div>
            )}
          </div>
        )}
      </div>

      <p className="muted small">
        {tr("LocalServerAccessBlock670")}
      </p>
      {notice && <div className="node-note ok">{notice}</div>}
      {error && <div className="login-error">{error}</div>}
    </section>
  );
}
