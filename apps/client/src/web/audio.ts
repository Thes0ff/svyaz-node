// Browser voice path for «Звук и голос» (stage 3A).
//
// The PWA cannot open WASAPI/AAudio, so the same five commands are answered
// with `enumerateDevices` + `getUserMedia` + `AnalyserNode`. Levels are pushed
// through the in-page event bus under the same `audio_level` name the Tauri
// shell emits, so the React section is identical on both hosts.

import {
  AUDIO_DEFAULT_SETTINGS,
  DEFAULT_DEVICE_ID,
  normalizeAudioDevices,
  normalizeAudioSettings,
} from "../audioSettings";
import type {
  AudioDeviceInfo,
  AudioDevices,
  AudioLevel,
  AudioSettings,
} from "../types";
import { emitEvent } from "./events";
import { captureMedia } from "../permissions";

const SETTINGS_KEY = "svyaz-node-web-audio-v1";
const LEVEL_INTERVAL_MS = 55;

let settings: AudioSettings | null = null;
let test: {
  stream: MediaStream;
  context: AudioContext;
  timer: number;
} | null = null;
let generation = 0;

function storage(): Storage | null {
  try {
    return window.localStorage;
  } catch {
    return null;
  }
}

export function loadWebAudioSettings(): AudioSettings {
  if (settings) return { ...settings };
  let stored: Partial<AudioSettings> | null = null;
  try {
    const raw = storage()?.getItem(SETTINGS_KEY);
    stored = raw ? (JSON.parse(raw) as Partial<AudioSettings>) : null;
  } catch {
    stored = null;
  }
  settings = normalizeAudioSettings(stored);
  return { ...settings };
}

function persist(next: AudioSettings): void {
  try {
    storage()?.setItem(SETTINGS_KEY, JSON.stringify(next));
  } catch {
    /* private mode */
  }
}

function applyNoiseConstraint(enabled: boolean): void {
  if (!test) return;
  for (const track of test.stream.getAudioTracks()) {
    void track
      .applyConstraints({ noiseSuppression: enabled } as MediaTrackConstraints)
      .catch(() => undefined);
  }
}

export function saveWebAudioSettings(raw: Partial<AudioSettings> | null): AudioSettings {
  const next = normalizeAudioSettings(raw ?? settings ?? AUDIO_DEFAULT_SETTINGS);
  settings = next;
  persist(next);
  applyNoiseConstraint(next.noise_suppression);
  return { ...next };
}

function toDeviceInfo(info: MediaDeviceInfo, kind: "input" | "output", index: number): AudioDeviceInfo {
  return {
    id: info.deviceId || `device-${index}`,
    name:
      info.label ||
      (kind === "input" ? `Микрофон ${index + 1}` : `Устройство вывода ${index + 1}`),
    is_default: info.deviceId === "default",
    kind,
  };
}

/** `enumerateDevices` + the always-present default rows. */
export async function listWebAudioDevices(): Promise<AudioDevices> {
  const devices =
    typeof navigator !== "undefined" && navigator.mediaDevices?.enumerateDevices
      ? await navigator.mediaDevices.enumerateDevices()
      : [];
  const inputs = devices
    .filter((info) => info.kind === "audioinput")
    .map((info, index) => toDeviceInfo(info, "input", index));
  const outputs = devices
    .filter((info) => info.kind === "audiooutput")
    .map((info, index) => toDeviceInfo(info, "output", index));
  return normalizeAudioDevices({ inputs, outputs, backend: "web" });
}

function mediaErrorMessage(error: unknown): string {
  const name = error instanceof Error ? error.name : "";
  switch (name) {
    case "NotAllowedError":
    case "SecurityError":
      return "Нет доступа к микрофону. Разрешите его в настройках браузера.";
    case "NotFoundError":
    case "OverconstrainedError":
      return "Микрофон не найден.";
    case "NotReadableError":
      return "Микрофон занят другим приложением.";
    default:
      return "Не удалось открыть микрофон.";
  }
}

/** Stop the meter and release the device; safe when nothing is running. */
export function stopWebMicTest(): void {
  generation += 1;
  const running = test;
  test = null;
  if (!running) return;
  window.clearInterval(running.timer);
  for (const track of running.stream.getTracks()) track.stop();
  void running.context.close().catch(() => undefined);
}

/**
 * Open the microphone and emit `audio_level` ~18 times a second. A running test
 * is replaced, never stacked, and a `stop` that arrives while `getUserMedia` is
 * still pending wins (the stream is released immediately).
 */
export async function startWebMicTest(loopback: boolean): Promise<void> {
  stopWebMicTest();
  const token = generation;
  if (typeof navigator === "undefined" || !navigator.mediaDevices?.getUserMedia) {
    throw new Error("Микрофон недоступен в этом браузере.");
  }
  const current = loadWebAudioSettings();
  const audio: MediaTrackConstraints = {
    echoCancellation: true,
    noiseSuppression: current.noise_suppression,
    autoGainControl: true,
  };
  if (current.input_device_id !== DEFAULT_DEVICE_ID) {
    audio.deviceId = { exact: current.input_device_id };
  }

  let stream: MediaStream;
  try {
    stream = await captureMedia({ audio });
  } catch (error) {
    // An unplugged/stale id must not disable the whole test.
    if (audio.deviceId) {
      try {
        stream = await captureMedia({
          audio: { echoCancellation: true, noiseSuppression: current.noise_suppression },
        });
      } catch (retry) {
        throw new Error(mediaErrorMessage(retry));
      }
    } else {
      throw new Error(mediaErrorMessage(error));
    }
  }
  if (token !== generation) {
    for (const track of stream.getTracks()) track.stop();
    return;
  }

  const Context =
    window.AudioContext ??
    (window as unknown as { webkitAudioContext?: typeof AudioContext }).webkitAudioContext;
  if (!Context) {
    for (const track of stream.getTracks()) track.stop();
    throw new Error("Браузер не поддерживает обработку звука.");
  }
  const context = new Context();
  const source = context.createMediaStreamSource(stream);
  const analyser = context.createAnalyser();
  analyser.fftSize = 1024;
  source.connect(analyser);

  if (loopback) {
    // 0.6 keeps a phone speaker from howling when headphones are not used.
    const monitor = context.createGain();
    monitor.gain.value = 0.6;
    analyser.connect(monitor);
    monitor.connect(context.destination);
  }

  const buffer = new Float32Array(analyser.fftSize);
  let smoothedVad = 0;
  const timer = window.setInterval(() => {
    analyser.getFloatTimeDomainData(buffer);
    let sum = 0;
    let peak = 0;
    for (const sample of buffer) {
      sum += sample * sample;
      const magnitude = Math.abs(sample);
      if (magnitude > peak) peak = magnitude;
    }
    const rms = Math.sqrt(sum / buffer.length);
    const target = rms > 0.012 ? Math.min(1, 0.35 + rms * 6) : 0;
    smoothedVad = smoothedVad * 0.7 + target * 0.3;
    const level: AudioLevel = {
      rms,
      peak,
      vad: smoothedVad,
      denoised: loadWebAudioSettings().noise_suppression,
    };
    emitEvent("audio_level", level);
  }, LEVEL_INTERVAL_MS);

  test = { stream, context, timer };
}
