import { russianSource } from './localizedSource.mjs';
// «Звук и голос» (stage 3A): normalisation, fallback and meter rules.
//
// The native shell and the PWA produce different device shapes, so all screens
// go through these helpers. Pinning them here keeps the picker from ever
// showing an empty list or a stored id that no longer exists.

import assert from "node:assert/strict";
import test from "node:test";
import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

import {
  AUDIO_DEFAULT_SETTINGS,
  DEFAULT_DEVICE_ID,
  audioSettingsEqual,
  backendDescription,
  backendLabel,
  defaultDevice,
  deviceOptionLabel,
  isMissingDevice,
  isSpeech,
  levelPercent,
  loopbackHint,
  meterText,
  normalizeAudioDevices,
  normalizeAudioSettings,
  normalizeDeviceList,
  resolveDeviceId,
  sideDevices,
  speechLabel,
  vadPercent,
} from "../src/audioSettings.ts";

const root = join(dirname(fileURLToPath(import.meta.url)), "..");
const settingsScreen = russianSource(readFileSync(
  join(root, "src/components/SettingsScreen.tsx"),
  "utf8",
));
const audioCard = russianSource(readFileSync(
  join(root, "src/components/AudioSettingsCard.tsx"),
  "utf8",
));
const commands = readFileSync(join(root, "src/web/commands.ts"), "utf8");
const webAudio = readFileSync(join(root, "src/web/audio.ts"), "utf8");

test("every device list starts with the reserved default row", () => {
  const inputs = normalizeDeviceList(
    [
      { id: "mic-usb", name: "USB Mic", is_default: false, kind: "input" },
      { id: DEFAULT_DEVICE_ID, name: "Realtek Microphone", is_default: true, kind: "input" },
      { id: "mic-usb", name: "duplicate", is_default: false, kind: "input" },
      { id: "  ", name: "blank", is_default: false, kind: "input" },
    ],
    "input",
  );
  assert.deepEqual(
    inputs.map((device) => device.id),
    [DEFAULT_DEVICE_ID, "mic-usb"],
  );
  // The backend knows the real name of the system default; keep it.
  assert.equal(inputs[0].name, "Realtek Microphone");
  assert.equal(inputs[0].is_default, true);
  assert.equal(inputs[1].name, "USB Mic");
});

test("an empty or missing answer still renders usable defaults", () => {
  const devices = normalizeAudioDevices(null);
  assert.equal(devices.backend, "mock");
  assert.deepEqual(devices.inputs, [defaultDevice("input")]);
  assert.deepEqual(devices.outputs, [defaultDevice("output")]);
  assert.equal(devices.inputs[0].name, "Микрофон по умолчанию");
});

test("settings default to noise suppression on and the system devices", () => {
  const settings = normalizeAudioSettings(undefined);
  assert.deepEqual(settings, AUDIO_DEFAULT_SETTINGS);
  assert.equal(settings.noise_suppression, true);
  assert.equal(settings.input_device_id, DEFAULT_DEVICE_ID);
  assert.equal(settings.output_device_id, DEFAULT_DEVICE_ID);
  // Only an explicit `false` disables denoising.
  assert.equal(normalizeAudioSettings({ noise_suppression: false }).noise_suppression, false);
});

test("a stored id that is gone falls back to default, a stored id kept", () => {
  const devices = normalizeAudioDevices({
    inputs: [{ id: "mic-usb", name: "USB Mic", is_default: false, kind: "input" }],
    outputs: [{ id: "speakers", name: "Speakers", is_default: false, kind: "output" }],
  });
  const cleaned = normalizeAudioSettings(
    { noise_suppression: true, input_device_id: "unplugged", output_device_id: "speakers" },
    devices,
  );
  assert.equal(cleaned.input_device_id, DEFAULT_DEVICE_ID);
  assert.equal(cleaned.output_device_id, "speakers");
  assert.equal(resolveDeviceId("mic-usb", devices.inputs), "mic-usb");
  // Before the list has loaded, the stored choice is trusted.
  assert.equal(resolveDeviceId("mic-usb", undefined), "mic-usb");
  assert.equal(resolveDeviceId("  ", devices.inputs), DEFAULT_DEVICE_ID);
});

test("unplugged device is reported for the hint", () => {
  const devices = normalizeAudioDevices({});
  assert.equal(
    isMissingDevice(
      { noise_suppression: true, input_device_id: "gone", output_device_id: DEFAULT_DEVICE_ID },
      devices,
    ),
    true,
  );
  assert.equal(
    isMissingDevice(
      { noise_suppression: true, input_device_id: DEFAULT_DEVICE_ID, output_device_id: "gone" },
      devices,
    ),
    false,
  );
});

test("the meter spreads −60…0 dBFS across 0…100 %", () => {
  assert.equal(levelPercent(0), 0);
  assert.equal(levelPercent(-1), 0);
  assert.equal(levelPercent(Number.NaN), 0);
  assert.equal(levelPercent(1), 100);
  assert.equal(levelPercent(2), 100);
  assert.equal(levelPercent(0.001), 0);
  assert.equal(levelPercent(0.01), 33);
  assert.equal(levelPercent(0.1), 67);
});

test("speech probability drives the label and its percentage", () => {
  assert.equal(vadPercent(0.5), 50);
  assert.equal(vadPercent(Number.POSITIVE_INFINITY), 0);
  assert.equal(isSpeech(0.35), true);
  assert.equal(isSpeech(0.34), false);
  assert.equal(speechLabel(0.7), "Речь");
  assert.equal(speechLabel(0.1), "Тишина");
});

test("meter text keeps the bar and the label on one number", () => {
  assert.equal(meterText(null), "Уровень: —");
  assert.equal(
    meterText({ rms: 0.01, peak: 0.05, vad: 0.9, denoised: true }),
    "Уровень 33% · речь",
  );
  assert.equal(
    meterText({ rms: 0.01, peak: 0.05, vad: 0.1, denoised: true }),
    "Уровень 33%",
  );
});

test("engine badge and description follow the backend", () => {
  assert.equal(backendLabel("wasapi"), "WASAPI");
  assert.equal(backendLabel("aaudio"), "AAudio");
  assert.equal(backendLabel("web"), "Браузер");
  assert.equal(backendLabel("mock"), "Демо");
  assert.equal(backendLabel("nonsense"), "Неизвестно");
  assert.match(backendDescription("wasapi"), /Windows/);
  assert.match(backendDescription("aaudio"), /Android/);
  assert.match(backendDescription("web"), /браузера/);
});

test("helper rows and equality", () => {
  const devices = normalizeAudioDevices({
    inputs: [{ id: "mic-usb", name: "USB Mic", is_default: false, kind: "input" }],
  });
  const [fallback] = sideDevices(null, "input");
  assert.equal(fallback.id, DEFAULT_DEVICE_ID);
  assert.equal(sideDevices(devices, "input").length, 2);
  assert.equal(deviceOptionLabel(devices.inputs[0]), "Микрофон по умолчанию");
  assert.equal(deviceOptionLabel(devices.inputs[1]), "USB Mic");
  assert.equal(loopbackHint(true), "Звук с микрофона идёт в динамики. Наденьте наушники, иначе будет эхо.");
  assert.match(loopbackHint(false), /Слышать себя выключено/);
  assert.equal(audioSettingsEqual(AUDIO_DEFAULT_SETTINGS, { ...AUDIO_DEFAULT_SETTINGS }), true);
  assert.equal(
    audioSettingsEqual(AUDIO_DEFAULT_SETTINGS, {
      ...AUDIO_DEFAULT_SETTINGS,
      noise_suppression: false,
    }),
    false,
  );
});

test("settings screen and the browser dispatcher expose the same five commands", () => {
  assert.match(settingsScreen, /AudioSettingsCard/);
  // The section heading lives in the card only (B4): the screen used to render
  // a second «Звук и голос» right above it.
  assert.doesNotMatch(settingsScreen, /Звук и голос/);
  assert.match(audioCard, /Звук и голос/);
  const headings = `${settingsScreen}\n${audioCard}`.match(
    /className="section-title">Звук и голос/g,
  ) ?? [];
  assert.equal(headings.length, 1);
  // The refresh button uses the themed `ghost` class (B5), not a class that
  // has no CSS and therefore drops the icon/text gap.
  assert.doesNotMatch(audioCard, /ghost-btn/);
  assert.match(audioCard, /className="ghost"/);
  for (const command of [
    "audio_list_devices",
    "audio_get_settings",
    "audio_set_settings",
    "audio_start_mic_test",
    "audio_stop_mic_test",
  ]) {
    assert.ok(commands.includes(`case "${command}"`), `missing ${command}`);
  }
  // The browser path must report itself as the web backend.
  assert.match(webAudio, /backend: "web"/);
  assert.match(webAudio, /enumerateDevices/);
  assert.match(webAudio, /getUserMedia/);
  assert.match(webAudio, /audio_level/);
});
