import { useEffect, useState } from "react";
import { invoke, isTauri, listen } from "../bridge";
import type { EngineEvent, ProfileInfo, TransportMode, TransportSettings } from "../types";
import Icon from "./Icon";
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
