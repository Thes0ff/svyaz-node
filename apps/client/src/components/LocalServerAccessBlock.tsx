// «Доступ из других сетей и городов»: honest public-access diagnosis plus the
// three practical fixes (manual white IP / VPN address, discovered Radmin /
// Hamachi / Tailscale URLs, and an HTTPS bridge). Shared by the pre-login
// modal, the create-server wizard and the settings panel; every save goes
// through `local_server_update_config`, which restarts the running node.

import { useEffect, useState } from "react";
import { copyToClipboard } from "../logExport";
import { errorMessage } from "../errorText";
import {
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
  onSaved,
  onServerChanged,
}: {
  status: LocalServerStatus;
  onSaved?: (next: LocalServerStatus) => void;
  onServerChanged?: () => Promise<void> | void;
}) {
  const [publicDraft, setPublicDraft] = useState(status.config.public_url ?? "");
  const [bridgeDraft, setBridgeDraft] = useState(status.config.bridge_upstream_url ?? "");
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
  const publicState = publicUrlInputState(publicDraft);
  const savedPublic = status.config.public_url ?? "";
  const savedBridge = status.config.bridge_upstream_url ?? "";
  const publicDirty = publicState.ok && (publicState.value ?? "") !== savedPublic;
  const bridgeValue = bridgeDraft.trim();
  const bridgeDirty = bridgeValue !== savedBridge;

  async function copy(value: string) {
    const ok = await copyToClipboard(value);
    setCopied(ok ? value : null);
  }

  async function savePatch(patch: Partial<LocalServerConfig>, message: string) {
    setBusy(true);
    setError(null);
    setNotice(null);
    try {
      const next = await localServerUpdateConfig({ ...status.config, ...patch });
      onSaved?.(next);
      await onServerChanged?.();
      setNotice(message);
    } catch (err) {
      setError(errorMessage(err));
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
      publicState.value ? "Внешний адрес сохранён" : "Внешний адрес очищен",
    );
  }

  async function useVpn(url: string) {
    setPublicDraft(url);
    await savePatch(
      { public_url: url },
      `Адрес ${vpnNetworkName(url)} сохранён как внешний`,
    );
  }

  async function saveBridge(disconnect = false) {
    const value = disconnect ? null : bridgeValue || null;
    await savePatch(
      { bridge_upstream_url: value },
      value ? "Узел-мост сохранён, узел перезапускается" : "Узел-мост отключён",
    );
    if (disconnect) setBridgeDraft("");
  }

  return (
    <section className="local-access-block" aria-label="Доступ из других сетей и городов">
      <div className="setting-title">Доступ из других сетей и городов</div>

      <div
        className={`node-note${
          access.tone === "ok" ? " ok" : access.tone === "warn" ? " warn" : ""
        }`}
      >
        <strong>{access.title}.</strong>
        <p className="muted small">{access.text}</p>
        {access.url && (
          <div className="address-copy-row">
            <code>{access.url}</code>
            <button
              type="button"
              className="ghost small-btn"
              onClick={() => void copy(access.url!)}
            >
              {copied === access.url ? "Скопировано" : "Копировать"}
            </button>
          </div>
        )}
      </div>

      <div className="local-access-solution">
        <div className="setting-title">1. Указать внешний адрес вручную</div>
        <label className="field">
          <span className="muted small">
            Белый IP или адрес Radmin / Hamachi / Tailscale
          </span>
          <input
            value={publicDraft}
            onChange={(event) => {
              setPublicDraft(event.target.value);
              setError(null);
              setNotice(null);
            }}
            placeholder="http://203.0.113.7:8088"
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
            {busy ? "Сохраняем…" : "Сохранить внешний адрес"}
          </button>
        </div>
      </div>

      {status.vpn_urls.length > 0 && (
        <div className="local-access-solution">
          <div className="setting-title">2. Готовые адреса виртуальных сетей</div>
          {status.vpn_urls.map((url) => (
            <div className="address-copy-row" key={url}>
              <span className="muted small">{vpnNetworkName(url)}</span>
              <code>{url}</code>
              <button
                type="button"
                className="ghost small-btn"
                onClick={() => void copy(url)}
              >
                {copied === url ? "Скопировано" : "Копировать"}
              </button>
              <button
                type="button"
                className="ghost small-btn"
                disabled={busy || savedPublic === url}
                onClick={() => void useVpn(url)}
              >
                Использовать как внешний адрес
              </button>
            </div>
          ))}
        </div>
      )}

      <div className="local-access-solution">
        <div className="setting-title">3. Подключить узел-мост (если нет белого IP)</div>
        <label className="field">
          <span className="muted small">HTTPS-адрес узла-моста (VPS)</span>
          <input
            value={bridgeDraft}
            onChange={(event) => {
              setBridgeDraft(event.target.value);
              setError(null);
              setNotice(null);
            }}
            placeholder="https://vps.example.com"
            spellCheck={false}
            autoCapitalize="none"
            autoCorrect="off"
            autoComplete="off"
          />
        </label>
        <p className="muted small">
          Домашний узел сам подключится к мосту по исходящему HTTPS/WSS — белый IP
          и проброс портов не нужны.
        </p>
        <div className="node-connect-actions">
          <button
            type="button"
            className="primary small-btn"
            disabled={busy || !bridgeDirty}
            onClick={() => void saveBridge(false)}
          >
            {busy ? "Сохраняем…" : bridgeValue ? "Сохранить мост" : "Отключить мост"}
          </button>
          {savedBridge && (
            <button
              type="button"
              className="ghost small-btn"
              disabled={busy}
              onClick={() => void saveBridge(true)}
            >
              Отключить мост
            </button>
          )}
        </div>
      </div>

      <p className="muted small">
        Изменение адреса, порта или моста сохраняется в local_server.json и перезапускает
        запущенный узел.
      </p>
      {notice && <div className="node-note ok">{notice}</div>}
      {error && <div className="login-error">{error}</div>}
    </section>
  );
}
