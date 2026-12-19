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
  bridgeClient,
  onSaved,
  onServerChanged,
}: {
  status: LocalServerStatus;
  bridgeClient?: ReactNode;
  onSaved?: (next: LocalServerStatus) => void;
  onServerChanged?: () => Promise<void> | void;
}) {
  const [publicDraft, setPublicDraft] = useState(status.config.public_url ?? "");
  const [bridgeDraft, setBridgeDraft] = useState(status.config.bridge_upstream_url ?? "");
  const [advancedOpen, setAdvancedOpen] = useState(() =>
    advancedAccessOpenByDefault(status.config),
  );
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
  const vpnUrls = status.vpn_urls.filter(url => publicUrlInputState(url).ok);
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

  async function savePatch(
    patch: Partial<LocalServerConfig>,
    message: string,
  ): Promise<boolean> {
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
      publicState.value ? "Внешний адрес сохранён" : "Внешний адрес очищен",
    );
  }

  async function clearPublic() {
    if (await savePatch({ public_url: null }, "Ручной внешний адрес очищен")) {
      setPublicDraft("");
    }
  }

  async function useVpn(url: string) {
    setPublicDraft(url);
    await savePatch(
      { public_url: url },
      `Адрес ${vpnNetworkName(url)} сохранён как внешний`,
    );
  }

  async function saveBridge(disconnect = false) {
    if (!disconnect && !bridgeState.ok) {
      setError(bridgeState.error);
      return;
    }
    const value = disconnect ? null : bridgeState.value;
    const ok = await savePatch(
      { bridge_upstream_url: value },
      value ? "Узел-мост сохранён, узел перезапускается" : "Узел-мост отключён",
    );
    if (ok) setBridgeDraft(value ?? "");
  }

  async function toggleUpnp() {
    const next = !status.config.upnp_enabled;
    await savePatch(
      { upnp_enabled: next },
      next ? "UPnP включён, узел перезапускается" : "UPnP выключен, узел перезапускается",
    );
  }

  return (
    <section className="local-access-block" aria-label="Доступ из других сетей и городов">
      <BridgeSection status={status.bridge_status}>
      <div className="local-access-solution local-access-bridge">
        {bridgeClient || <>
        <div className="setting-title">Доступ через узел-мост (VPS)</div>
        <p className="muted small">
          Работает за CGNAT и без проброса портов на роутере. Сразу выдаёт HTTPS-ссылку
          для браузера и звонков.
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
          <span className="muted small">HTTPS-адрес узла-моста (VPS)</span>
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
            {busy ? "Сохраняем…" : savedBridge ? "Сохранить узел-мост" : "Подключить узел-мост"}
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

        {nodeId ? (
          <>
            <div className="node-fingerprint-row local-node-id-row">
              <span className="muted small">Node ID этого узла</span>
              <code className="node-fingerprint local-node-id">{nodeId}</code>
              <button
                type="button"
                className="ghost small-btn"
                onClick={() => void copy(nodeId)}
              >
                {copied === nodeId ? "Скопировано" : "Скопировать Node ID"}
              </button>
            </div>
            <p className="muted small">
              Передайте этот ID администратору моста, если на мосту включён список
              разрешённых узлов.
            </p>
          </>
        ) : (
          <p className="muted small">
            Node ID появится после первого запуска узла. Запустите узел на этом ПК, затем
            вернитесь сюда, чтобы скопировать ID для администратора моста.
          </p>
        )}

        </>}
        {conflict && (
          <div className="node-note warn">
            <strong>Указан и узел-мост, и ручной внешний адрес.</strong>
            <p className="muted small">
              Для CGNAT лучше оставить только мост: старый ручной адрес может подменять
              публичную HTTPS-ссылку в приглашениях.
            </p>
            <div className="node-connect-actions">
              <button
                type="button"
                className="ghost small-btn"
                disabled={busy}
                onClick={() => void clearPublic()}
              >
                Очистить ручной адрес
              </button>
            </div>
          </div>
        )}

        {publicBridgeLink && (
          <div className="local-access-result">
            <div className="setting-title">Публичная HTTPS-ссылка готова</div>
            <div className="address-copy-row">
              <code>{publicBridgeLink}</code>
              <button
                type="button"
                className="ghost small-btn"
                onClick={() => void copy(publicBridgeLink)}
              >
                {copied === publicBridgeLink ? "Скопировано" : "Копировать ссылку"}
              </button>
            </div>
          </div>
        )}
      </div>
      </BridgeSection>

      <div className="local-access-advanced">
        <button
          type="button"
          className="local-access-toggle"
          aria-expanded={advancedOpen}
          onClick={() => setAdvancedOpen((open) => !open)}
        >
          <span>Для продвинутых: прямой доступ (белый IP, проброс портов, UPnP)</span>
          <span aria-hidden="true">{advancedOpen ? "▾" : "▸"}</span>
        </button>

        {advancedOpen && (
          <div className="local-access-advanced-body">
            <div className="node-note warn">
              <strong>Прямой доступ — только для белого IP.</strong>
              <p className="muted small">
                Он не работает за CGNAT. Для доступа из интернета нужны HTTPS и открытый порт на роутере.
              </p>
            </div>

            {(access.mode === "configured" || access.mode === "upnp") && (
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
            )}

            <div className="local-access-subsection">
              <div className="setting-title">Указать внешний адрес вручную</div>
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
                    ? "Сохраняем…"
                    : publicState.value
                      ? "Сохранить внешний адрес"
                      : "Очистить внешний адрес"}
                </button>
              </div>
            </div>

            <div className="settings-row">
              <div>
                <div className="setting-title">Автоматический проброс портов (UPnP)</div>
                <div className="muted small">
                  Узел попробует открыть порты на роутере сам. Работает только при белом
                  IP или корректном UPnP; за CGNAT всё равно нужен узел-мост.
                </div>
              </div>
              <button
                type="button"
                className={`switch${status.config.upnp_enabled ? " on" : ""}`}
                aria-pressed={status.config.upnp_enabled}
                aria-label="Переключить UPnP"
                disabled={busy}
                onClick={() => void toggleUpnp()}
              >
                <span className="switch-knob" />
              </button>
            </div>

            {vpnUrls.length > 0 && (
              <div className="local-access-subsection">
                <div className="setting-title">Готовые адреса виртуальных сетей</div>
                {vpnUrls.map((url) => (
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
          </div>
        )}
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
