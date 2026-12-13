// Pure helpers for «Звук и голос» (stage 3A).
//
// The section is fed by two different worlds: the native shell returns real
// WASAPI/AAudio devices, the PWA returns whatever `enumerateDevices` exposes.
// Both go through the same normalisation so the UI never has to special-case a
// backend, and every list is guaranteed to start with a usable "default" row.
// No DOM here: the Node tests import this module directly.

import type {
  AudioBackendKind,
  AudioDeviceInfo,
  AudioDeviceKind,
  AudioDevices,
  AudioLevel,
  AudioSettings,
} from "./types";

/** Reserved id that always means "whatever the OS currently considers default". */
export const DEFAULT_DEVICE_ID = "default";

/** Factory defaults shown before the profile has ever saved voice settings. */
export const AUDIO_DEFAULT_SETTINGS: AudioSettings = {
  noise_suppression: true,
  input_device_id: DEFAULT_DEVICE_ID,
  output_device_id: DEFAULT_DEVICE_ID,
};

export type AudioSide = AudioDeviceKind;

/** Short engine badge shown next to «Звук и голос». */
export function backendLabel(backend: AudioBackendKind | string | null | undefined): string {
  switch (backend) {
    case "wasapi":
      return "WASAPI";
    case "aaudio":
      return "AAudio";
    case "web":
      return "Браузер";
    case "mock":
      return "Демо";
    default:
      return "Неизвестно";
  }
}

/** One-line explanation of what the engine does on this platform. */
export function backendDescription(backend: AudioBackendKind | string | null | undefined): string {
  switch (backend) {
    case "wasapi":
      return "Системный звук Windows. Шумоподавление работает на этом устройстве.";
    case "aaudio":
      return "Системный звук Android. Шумоподавление работает на этом устройстве.";
    case "web":
      return "Звук браузера: устройства выбирает система, звук остаётся на устройстве.";
    case "mock":
      return "Демо-движок без реального микрофона.";
    default:
      return "Аудиодвижок недоступен.";
  }
}

function fallbackName(side: AudioSide): string {
  return side === "input" ? "Микрофон по умолчанию" : "Динамики по умолчанию";
}

/** A synthetic row that exists even on platforms with no device enumeration. */
export function defaultDevice(side: AudioSide): AudioDeviceInfo {
  return {
    id: DEFAULT_DEVICE_ID,
    name: fallbackName(side),
    is_default: true,
    kind: side,
  };
}

/**
 * Clean one list: `default` is always first (its name is taken from the backend
 * when the backend reports it), empty ids and duplicates are dropped, a missing
 * name gets a readable fallback.
 */
export function normalizeDeviceList(
  list: AudioDeviceInfo[] | null | undefined,
  side: AudioSide,
): AudioDeviceInfo[] {
  const entries = Array.isArray(list) ? list : [];
  const explicitDefault = entries.find((device) => device?.id === DEFAULT_DEVICE_ID);
  const result: AudioDeviceInfo[] = [
    {
      ...defaultDevice(side),
      name: explicitDefault?.name?.trim() || fallbackName(side),
    },
  ];
  const seen = new Set<string>([DEFAULT_DEVICE_ID]);
  for (const device of entries) {
    const id = typeof device?.id === "string" ? device.id.trim() : "";
    if (!id || seen.has(id)) continue;
    seen.add(id);
    result.push({
      id,
      name: device.name?.trim() || (side === "input" ? "Микрофон" : "Устройство вывода"),
      is_default: Boolean(device.is_default),
      kind: side,
    });
  }
  return result;
}

/** Normalise a whole `audio_list_devices` answer (also accepts a partial one). */
export function normalizeAudioDevices(
  raw: Partial<AudioDevices> | null | undefined,
): AudioDevices {
  return {
    inputs: normalizeDeviceList(raw?.inputs, "input"),
    outputs: normalizeDeviceList(raw?.outputs, "output"),
    backend: raw?.backend ?? "mock",
  };
}

/** Keep a stored id only if that device is still present; otherwise `default`. */
export function resolveDeviceId(
  id: string | null | undefined,
  devices: AudioDeviceInfo[] | null | undefined,
): string {
  const value = typeof id === "string" ? id.trim() : "";
  if (!value || value === DEFAULT_DEVICE_ID) return DEFAULT_DEVICE_ID;
  // Without a device list we trust the stored value: the list may simply not
  // have loaded yet and resetting it would silently change the user's choice.
  if (!Array.isArray(devices)) return value;
  return devices.some((device) => device.id === value) ? value : DEFAULT_DEVICE_ID;
}

/**
 * Normalise persisted preferences. Noise suppression is on unless explicitly
 * disabled (it is the default and the reason the DSP pipeline exists).
 */
export function normalizeAudioSettings(
  raw: Partial<AudioSettings> | null | undefined,
  devices?: Pick<AudioDevices, "inputs" | "outputs"> | null,
): AudioSettings {
  return {
    noise_suppression: raw?.noise_suppression !== false,
    input_device_id: resolveDeviceId(raw?.input_device_id, devices?.inputs),
    output_device_id: resolveDeviceId(raw?.output_device_id, devices?.outputs),
  };
}

export function audioSettingsEqual(a: AudioSettings, b: AudioSettings): boolean {
  return (
    a.noise_suppression === b.noise_suppression &&
    a.input_device_id === b.input_device_id &&
    a.output_device_id === b.output_device_id
  );
}

/** A device row can disappear (USB headset unplugged) while it is selected. */
export function isMissingDevice(settings: AudioSettings, devices: AudioDevices): boolean {
  return (
    settings.input_device_id !== DEFAULT_DEVICE_ID &&
    !devices.inputs.some((device) => device.id === settings.input_device_id)
  );
}

const METER_FLOOR_DB = -60;

/**
 * Linear amplitude → meter width in percent. A phone microphone rarely goes
 * above 0.3 RMS, so a linear scale would live in the first 30 %; −60…0 dBFS
 * spreads normal speech across most of the bar.
 */
export function levelPercent(amplitude: number): number {
  if (!Number.isFinite(amplitude) || amplitude <= 0) return 0;
  const db = 20 * Math.log10(Math.min(1, amplitude));
  const clamped = Math.max(METER_FLOOR_DB, db);
  return Math.max(0, Math.min(100, Math.round(((clamped - METER_FLOOR_DB) / -METER_FLOOR_DB) * 100)));
}

/** Speech probability → 0..100 for the «речь» indicator. */
export function vadPercent(vad: number): number {
  if (!Number.isFinite(vad)) return 0;
  return Math.max(0, Math.min(100, Math.round(vad * 100)));
}

/** Probability threshold used by the small «Речь»/«Тишина» label. */
export function isSpeech(vad: number): boolean {
  return Number.isFinite(vad) && vad >= 0.35;
}

export function speechLabel(vad: number): string {
  return isSpeech(vad) ? "Речь" : "Тишина";
}

/** Text next to the meter; keeps the bar and the label on the same numbers. */
export function meterText(level: AudioLevel | null | undefined): string {
  if (!level) return "Уровень: —";
  const speech = isSpeech(level.vad) ? " · речь" : "";
  return `Уровень ${levelPercent(level.rms)}%${speech}`;
}

/** Hint under the «Слышать себя» checkbox. */
export function loopbackHint(loopback: boolean): string {
  return loopback
    ? "Звук с микрофона идёт в динамики. Наденьте наушники, иначе будет эхо."
    : "Слышать себя выключено — оценивайте голос по шкале.";
}

/** Format a device for a `<select>`; the default row gets the OS marker. */
export function deviceOptionLabel(device: AudioDeviceInfo): string {
  return device.is_default && device.id === DEFAULT_DEVICE_ID
    ? `${device.name} (системный)`
    : device.name;
}

export function sideDevices(devices: AudioDevices | null, side: AudioSide): AudioDeviceInfo[] {
  if (!devices) return [defaultDevice(side)];
  return side === "input" ? devices.inputs : devices.outputs;
}
