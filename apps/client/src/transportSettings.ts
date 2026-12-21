// Pure presentation rules for «Сеть и транспорт». Kept apart from the React
// component so the mobile/desktop differences are unit-tested in Node.

import type { ActiveTransport, TransportMode, TransportSettings } from "./types";

export type BleStatus = { state: string; peers: number };

export function bleLabel({ state, peers }: BleStatus): string {
  switch (state) {
    case "disabled": return "Выключен";
    case "permission_required": return "Нужны разрешения для поиска устройств рядом";
    case "bluetooth_off": return "Включите Bluetooth";
    case "scanning": return "Поиск устройств рядом…";
    case "connected": return `На связи по Bluetooth (${peers} рядом)`;
    case "unsupported": return "Не поддерживается на этом устройстве";
    default: return "Ошибка Bluetooth. Попробуйте включить режим снова.";
  }
}

export interface TransportModeOption {
  value: TransportMode;
  label: string;
  hint: string;
}

/** Selector order: the recommended cascade first, pinned modes after it. */
export const TRANSPORT_MODE_OPTIONS: TransportModeOption[] = [
  {
    value: "auto",
    label: "Авто (QUIC → HTTPS)",
    hint: "Сначала адаптивный UDP-транспорт; если сеть его не пропускает — HTTPS.",
  },
  {
    value: "dpi_quic",
    label: "Только QUIC (UDP)",
    hint: "Без резерва: если UDP в этой сети недоступен, соединение не установится.",
  },
  {
    value: "https",
    label: "Только HTTPS",
    hint: "Обычный защищённый веб-транспорт, как в браузере.",
  },
];

/** Which body the settings card shows: real controls or the browser note. */
export function transportSectionBody(isNativeHost: boolean): "controls" | "web-note" {
  return isNativeHost ? "controls" : "web-note";
}

export function modeLabel(mode: TransportMode): string {
  return TRANSPORT_MODE_OPTIONS.find((option) => option.value === mode)?.label ?? mode;
}

export function activeTransportLabel(active: ActiveTransport): string {
  switch (active) {
    case "dpi_quic":
      return "QUIC (UDP)";
    case "https":
      return "HTTPS (резерв)";
    default:
      return "Нет соединения";
  }
}

/** Green when the adaptive UDP transport is live, neutral for the HTTPS fallback. */
export function connectionDot(active: ActiveTransport): "online" | "connecting" | "offline" {
  switch (active) {
    case "dpi_quic":
      return "online";
    case "https":
      return "connecting";
    default:
      return "offline";
  }
}

export function formatRtt(rttMs: number | undefined | null): string | null {
  if (typeof rttMs !== "number" || !Number.isFinite(rttMs) || rttMs <= 0) return null;
  return `${Math.round(rttMs)} мс`;
}

/** One line under the dot: what is live right now, plus RTT when known. */
export function transportStatusLine(
  settings: Pick<TransportSettings, "active_transport" | "rtt_ms">,
  serverUrl?: string,
): string {
  if (settings.active_transport === "https" && serverUrl?.startsWith("http:")) return "HTTP (резерв)";
  const label = activeTransportLabel(settings.active_transport);
  const rtt = formatRtt(settings.rtt_ms);
  if (settings.active_transport === "dpi_quic" && rtt) {
    return `${label} · ${rtt}`;
  }
  return label;
}

/** Secondary explanation, tailored to what the server offers. */
export function transportHint(settings: TransportSettings): string {
  if (settings.mode === "https") {
    return "Выбран только HTTPS: адаптивный UDP-транспорт не используется.";
  }
  if (!settings.server_dpi_available) {
    return "Сервер не публикует UDP-транспорт — используется HTTPS.";
  }
  if (settings.active_transport === "dpi_quic") {
    return "Соединение идёт по адаптивному UDP-транспорту — он устойчив к нестабильным сетям и смене сети.";
  }
  if (settings.mode === "dpi_quic") {
    return "Проверяется UDP-транспорт сервера.";
  }
  return "UDP-транспорт недоступен — автоматически выбран HTTPS.";
}
