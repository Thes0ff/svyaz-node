import { useEffect, useState } from "react";
import { invoke, isTauri, listen } from "../bridge";
import type { EngineEvent, ProfileInfo, TransportMode, TransportSettings } from "../types";
import Icon from "./Icon";
import LanDevicePairing from "./LanDevicePairing";
import {
  TRANSPORT_MODE_OPTIONS,
  connectionDot,
  transportHint,
  transportSectionBody,
  transportStatusLine,
} from "../transportSettings";

/**
 * «Сеть и транспорт»: the adaptive UDP (QUIC) selector. Only the native shells
 * (Windows/Android) can speak the obfuscated UDP transport; the browser build
 * shows a short note instead, because a PWA cannot open raw UDP sockets.
 */
export default function TransportSettingsCard() {
  const [serverUrl, setServerUrl] = useState("");
  const protocolText = (text: string) => serverUrl?.startsWith("http:") ? text.replaceAll("HTTPS", "HTTP") : text;
  const native = isTauri();
  const [settings, setSettings] = useState<TransportSettings | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  useEffect(() => {
    if (!native) return;
    let stopped = false;
    let unlisten: (() => void) | undefined;

    void Promise.all([
      invoke<TransportSettings>("get_transport_settings"),
      invoke<ProfileInfo>("engine_info"),
    ])
      .then(([value, profile]) => {
        if (stopped) return;
        setServerUrl(profile.server_url);
        setSettings(value);
      })
      .catch((reason) => {
        if (!stopped) setError(String(reason));
      });

    void listen<EngineEvent>("engine-event", (event) => {
      if (event.payload?.type !== "transport_changed") return;
      const data = event.payload.data;
      setSettings((previous) => ({
        ...(previous ?? {
          mode: data.mode,
          active_transport: data.active_transport,
          server_dpi_available: false,
        }),
        mode: data.mode,
        active_transport: data.active_transport,
        rtt_ms: data.rtt_ms,
      }));
    }).then((stop) => {
      if (stopped) stop();
      else unlisten = stop;
    });

    return () => {
      stopped = true;
      unlisten?.();
    };
  }, [native]);

  async function choose(mode: TransportMode) {
    if (busy) return;
    setBusy(true);
    setError(null);
    try {
      setSettings(await invoke<TransportSettings>("set_transport_mode", { mode }));
    } catch (reason) {
      setError(String(reason));
    } finally {
      setBusy(false);
    }
  }

  const body = transportSectionBody(native);

  return (
    <>
      <h3 className="section-title">Сеть и транспорт</h3>
      {native && <HomeNodeSettings />}
      <div className="card transport-card">
        {body === "web-note" ? (
          <div className="settings-row">
            <div>
              <div className="setting-title">
                <Icon name="shield" size={15} /> Веб-версия использует HTTPS
              </div>
              <div className="muted small">
                В браузере доступен только обычный защищённый веб-транспорт.
              </div>
            </div>
            <span className="transport-badge">HTTPS</span>
          </div>
        ) : (
          <>
            <div className="transport-active">
              <span
                className={`transport-dot ${connectionDot(
                  settings?.active_transport ?? "disconnected",
                )}`}
                aria-hidden
              />
              <div>
                <div className="setting-title">
                  {settings ? transportStatusLine(settings, serverUrl) : "Проверка транспорта…"}
                </div>
                <div className="muted small">
                  {settings
                    ? protocolText(transportHint(settings))
                    : "Определяем доступные способы подключения к серверу."}
                </div>
              </div>
            </div>

            <div className="transport-modes" role="group" aria-label="Транспорт">
              {TRANSPORT_MODE_OPTIONS.map((option) => (
                <button
                  key={option.value}
                  type="button"
                  className={`transport-mode ${
                    settings?.mode === option.value ? "active" : ""
                  }`}
                  aria-pressed={settings?.mode === option.value}
                  disabled={busy}
                  onClick={() => void choose(option.value)}
                >
                  <span className="transport-mode-label">{protocolText(option.label)}</span>
                  <span className="muted small">{protocolText(option.hint)}</span>
                </button>
              ))}
            </div>

            {error && <div className="transport-error small">{error}</div>}
          </>
        )}
      </div>
    </>
  );
}

type HomeSettings = {
  binding: string;
  nodes: { node_id: string; name: string; base_url: string; enabled: boolean }[];
};
type HomeProof = { node_name: string; fingerprint: string; public_key: string };

function HomeNodeSettings() {
  const [settings, setSettings] = useState<HomeSettings>();
  const [url, setUrl] = useState("");
  const [proof, setProof] = useState<HomeProof>();
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");

  async function run(action?: () => Promise<unknown>) {
    setBusy(true);
    setError("");
    try {
      await action?.();
      setSettings(await invoke<HomeSettings>("lan_settings"));
    } catch (reason) {
      setError(String(reason));
    } finally {
      setBusy(false);
    }
  }

  useEffect(() => { void run(); }, []);
  const update = (nodeId: string, enabled: boolean | null) =>
    run(() => invoke("lan_update", { nodeId, enabled }));

  return (
    <details className="card transport-card">
      <summary className="setting-title">Домашний резерв по Wi-Fi</summary>
      <p className="muted small">Если основной узел недоступен, дома можно отправлять текст в личных чатах. Заранее откройте сведения E2E каждого чата. Ключи устройств действуют сутки, отзыв устройства может стать известен позже.</p>
      {settings?.nodes.map(node => (
        <div className="settings-row" key={node.node_id}>
          <label><input type="checkbox" checked={node.enabled} disabled={busy}
            onChange={() => void update(node.node_id, !node.enabled)} /> {node.name}<br />{node.base_url}</label>
          <button type="button" className="btn" disabled={busy} onClick={() => void update(node.node_id, null)}>Удалить</button>
        </div>
      ))}
      <LanDevicePairing onApproved={() => run()} />
      <details>
      <summary>Привязать вручную</summary>
      <p className="muted small">Передайте владельцу дома эту публичную привязку для SVYAZ_LAN_USERS:</p>
      <code style={{ overflowWrap: "anywhere", userSelect: "all" }}>{settings?.binding}</code>
      <div className="settings-row">
        <input aria-label="Адрес домашнего узла" placeholder="http://192.168.1.10:8443" disabled={busy}
          value={url} onChange={e => { setUrl(e.target.value); setProof(undefined); }} />
        <button type="button" className="btn" disabled={busy || !url.trim()} onClick={() => void run(async () => {
          setProof(undefined);
          setProof(await invoke<HomeProof>("lan_probe", { url: url.trim() }));
        })}>Проверить</button>
      </div>
      {proof && <div>
        <p>{proof.node_name} · подпись верна. Сверьте отпечаток с домашним ПК: <strong>{proof.fingerprint}</strong></p>
        <button type="button" className="btn" disabled={busy} onClick={() => void run(async () => {
          await invoke("lan_add", { url: url.trim(), publicKey: proof.public_key });
          setUrl("");
          setProof(undefined);
        })}>Отпечаток совпадает, доверять</button>
      </div>}
      </details>
      {error && <p role="alert">{error}</p>}
    </details>
  );
}
