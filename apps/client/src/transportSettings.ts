import { t as tr, subscribeLanguage } from "./i18n.ts";
// Pure presentation rules for «Сеть и транспорт». Kept apart from the React
// component so the mobile/desktop differences are unit-tested in Node.

import type { ActiveTransport, TransportMode, TransportSettings } from "./types";

export type BleStatus = { state: string; peers: number };

export function bleLabel({ state, peers }: BleStatus): string {
  switch (state) {
    case "disabled": return tr("transportSettings1833");
    case "permission_required": return tr("transportSettings1834");
    case "bluetooth_off": return tr("transportSettings1835");
    case "scanning": return tr("transportSettings1836");
    case "connected": return tr("transportSettings1837", { v0: peers });
    case "unsupported": return tr("transportSettings1838");
    default: return tr("transportSettings1839");
  }
}

export interface TransportModeOption {
  value: TransportMode;
  label: string;
  hint: string;
}

/** Selector order: the recommended cascade first, pinned modes after it. */
function makeTRANSPORT_MODE_OPTIONS(): TransportModeOption[] { return [
  {
    value: "auto",
    label: tr("transportSettings1840"),
    hint: tr("transportSettings1841"),
  },
  {
    value: "dpi_quic",
    label: tr("transportSettings1842"),
    hint: tr("transportSettings1843"),
  },
  {
    value: "https",
    label: tr("transportSettings1844"),
    hint: tr("transportSettings1845"),
  },
]; }
export let TRANSPORT_MODE_OPTIONS: TransportModeOption[] = makeTRANSPORT_MODE_OPTIONS();
subscribeLanguage(() => { TRANSPORT_MODE_OPTIONS = makeTRANSPORT_MODE_OPTIONS(); });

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
      return tr("transportSettings1846");
    default:
      return tr("transportSettings1847");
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
  return tr("CallOverlay196", { v0: Math.round(rttMs) });
}

/** One line under the dot: what is live right now, plus RTT when known. */
export function transportStatusLine(
  settings: Pick<TransportSettings, "active_transport" | "rtt_ms">,
  serverUrl?: string,
): string {
  if (settings.active_transport === "https" && serverUrl?.startsWith("http:")) return tr("transportSettings1848");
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
    return tr("transportSettings1849");
  }
  if (!settings.server_dpi_available) {
    return tr("transportSettings1850");
  }
  if (settings.active_transport === "dpi_quic") {
    return tr("transportSettings1851");
  }
  if (settings.mode === "dpi_quic") {
    return tr("transportSettings1852");
  }
  return tr("transportSettings1853");
}
