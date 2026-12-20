import { useEffect, useRef, useState } from "react";
import {
  DEFAULT_DEVICE_ID,
  audioSettingsEqual,
  backendDescription,
  backendLabel,
  deviceOptionLabel,
  isSpeech,
  levelPercent,
  loopbackHint,
  meterText,
  normalizeAudioDevices,
  normalizeAudioSettings,
  sideDevices,
  speechLabel,
} from "../audioSettings";
import { invoke, isTauri, listen } from "../bridge";
import { isAndroidShell } from "../androidNative";
import { reportPermissionError, requestAccess } from "../permissions";
import type { AudioDevices, AudioLevel, AudioSettings } from "../types";
import Icon from "./Icon";

/**
 * «Звук и голос»: native device pickers, the noise-suppression switch and the
 * microphone test with a live level meter. The audio threads belong to the
 * engine, so this component only reads state and pushes settings; unmounting
 * (or leaving the screen) always releases the microphone.
 */
export default function AudioSettingsCard() {
  const [devices, setDevices] = useState<AudioDevices | null>(null);
  const [settings, setSettings] = useState<AudioSettings | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [refreshing, setRefreshing] = useState(false);
  const [testing, setTesting] = useState(false);
  const [loopback, setLoopback] = useState(false);
  const [level, setLevel] = useState<AudioLevel | null>(null);
  // Native audio plane switch: only the Tauri shell can run it, so a browser
  // tab never shows (or calls) the command.
  const nativeHost = isTauri();
  const [nativeEnabled, setNativeEnabled] = useState<boolean | null>(null);
  const [nativeBusy, setNativeBusy] = useState(false);
  // A `getUserMedia`-driven test on the web can resolve after the user already
  // stopped it; this guard keeps late results from resurrecting the meter flag.
  const testRequest = useRef(0);

  useEffect(() => {
    let stopped = false;
    let unlistenLevel: (() => void) | undefined;
    let unlistenError: (() => void) | undefined;

    void refresh();

    if (nativeHost) {
      void invoke<boolean>("native_call_get_enabled")
        .then((enabled) => {
          if (!stopped) setNativeEnabled(Boolean(enabled));
        })
        .catch(() => {
          if (!stopped) setNativeEnabled(false);
        });
    }

    void listen<AudioLevel>("audio_level", (event) => {
      if (!stopped) setLevel(event.payload);
    }).then((stop) => {
      if (stopped) stop();
      else unlistenLevel = stop;
    });

    void listen<string>("audio_error", (event) => {
      if (stopped) return;
      setError(event.payload || "Не удалось открыть микрофон.");
      setTesting(false);
      setLevel(null);
    }).then((stop) => {
      if (stopped) stop();
      else unlistenError = stop;
    });

    return () => {
      stopped = true;
      testRequest.current += 1;
      unlistenLevel?.();
      unlistenError?.();
      void invoke("audio_stop_mic_test").catch(() => undefined);
    };
    // Mount-only: the engine outlives the settings screen.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  async function refresh() {
    setRefreshing(true);
    setError(null);
    try {
      const [rawDevices, rawSettings] = await Promise.all([
        invoke<AudioDevices>("audio_list_devices"),
        invoke<AudioSettings>("audio_get_settings"),
      ]);
      const normalisedDevices = normalizeAudioDevices(rawDevices);
      const normalised = normalizeAudioSettings(rawSettings, normalisedDevices);
      setDevices(normalisedDevices);
      setSettings(normalised);
      if (!audioSettingsEqual(rawSettings, normalised)) {
        // The selected headset is gone; persist the fallback so the engine does
        // not keep asking for a device that no longer exists.
        try {
          const saved = await invoke<AudioSettings>("audio_set_settings", {
            settings: normalised,
          });
          setSettings(normalizeAudioSettings(saved, normalisedDevices));
        } catch {
          /* the picker already shows the fallback */
        }
      }
    } catch (reason) {
      setError(String(reason));
    } finally {
      setRefreshing(false);
    }
  }

  async function startTest(nextLoopback: boolean) {
    const request = ++testRequest.current;
    setError(null);
    setLevel(null);
    setTesting(true);
    try {
      if (isAndroidShell()) {
        const status = await requestAccess("microphone");
        if (request !== testRequest.current) return;
        if (status !== "granted") {
          setTesting(false);
          reportPermissionError("microphone", status);
          return;
        }
      }
      await invoke("audio_start_mic_test", { loopback: nextLoopback });
      if (request !== testRequest.current) {
        // The user stopped the test while the device was opening.
        void invoke("audio_stop_mic_test").catch(() => undefined);
        setTesting(false);
        setLevel(null);
      }
    } catch (reason) {
      if (request === testRequest.current) {
        setTesting(false);
        if (!nativeHost || !reportPermissionError("microphone", reason)) setError(String(reason));
      }
    }
  }

  async function stopTest() {
    testRequest.current += 1;
    setTesting(false);
    setLevel(null);
    try {
      await invoke("audio_stop_mic_test");
    } catch {
      /* already stopped */
    }
  }

  async function restartTest(nextLoopback: boolean) {
    await stopTest();
    await startTest(nextLoopback);
  }

  async function apply(next: AudioSettings) {
    if (busy) return;
    const previous = settings;
    setBusy(true);
    setError(null);
    try {
      const saved = await invoke<AudioSettings>("audio_set_settings", { settings: next });
      const normalised = normalizeAudioSettings(saved, devices);
      setSettings(normalised);
      const inputChanged = previous?.input_device_id !== normalised.input_device_id;
      if (testing && inputChanged) await restartTest(loopback);
      if (testing && previous?.noise_suppression !== normalised.noise_suppression) {
        setLevel((current) =>
          current ? { ...current, denoised: normalised.noise_suppression } : current,
        );
      }
    } catch (reason) {
      setError(String(reason));
    } finally {
      setBusy(false);
    }
  }

  async function chooseLoopback(next: boolean) {
    setLoopback(next);
    if (testing) await restartTest(next);
  }

  async function toggleNative() {
    if (nativeEnabled === null || nativeBusy) return;
    const next = !nativeEnabled;
    setNativeBusy(true);
    setError(null);
    try {
      const saved = await invoke<boolean>("native_call_set_enabled", { enabled: next });
      setNativeEnabled(Boolean(saved));
    } catch (reason) {
      setError(String(reason));
    } finally {
      setNativeBusy(false);
    }
  }

  const denoised = level?.denoised ?? settings?.noise_suppression ?? true;
  const percent = levelPercent(level?.rms ?? 0);
  const inputOptions = sideDevices(devices, "input");
  const outputOptions = sideDevices(devices, "output");

  return (
    <>
      <h3 className="section-title">Звук и голос</h3>
      <div className="card audio-card">
        <div className="setting-title call-card-title">
          <span className="icon-badge kind-call">
            <Icon name="headphones" size={16} />
          </span>
          Микрофон и динамики
          {devices && <span className="audio-backend-badge">{backendLabel(devices.backend)}</span>}
        </div>
        <p className="muted small">{backendDescription(devices?.backend)}</p>

        <label className="audio-field">
          <span>Микрофон</span>
          <select
            value={settings?.input_device_id ?? DEFAULT_DEVICE_ID}
            disabled={busy || !settings}
            onChange={(event) =>
              settings &&
              void apply({ ...settings, input_device_id: event.target.value })
            }
          >
            {inputOptions.map((device) => (
              <option key={device.id} value={device.id}>
                {deviceOptionLabel(device)}
              </option>
            ))}
          </select>
        </label>

        <label className="audio-field">
          <span>Динамики</span>
          <select
            value={settings?.output_device_id ?? DEFAULT_DEVICE_ID}
            disabled={busy || !settings}
            onChange={(event) =>
              settings &&
              void apply({ ...settings, output_device_id: event.target.value })
            }
          >
            {outputOptions.map((device) => (
              <option key={device.id} value={device.id}>
                {deviceOptionLabel(device)}
              </option>
            ))}
          </select>
        </label>

        <div className="audio-switch-row">
          <div>
            <div className="setting-title">
              <Icon name="sparkles" size={15} /> Подавление шума
              {denoised && <span className="audio-live-badge">вкл</span>}
            </div>
            <p className="muted small">
              Убирает гул, улицу и эхо комнаты. Работает на этом устройстве — запись уходит
              собеседнику уже очищенной.
            </p>
          </div>
          <button
            type="button"
            role="switch"
            aria-checked={settings?.noise_suppression ?? true}
            className={`switch ${settings?.noise_suppression ? "on" : ""}`}
            disabled={busy || !settings}
            onClick={() =>
              settings &&
              void apply({ ...settings, noise_suppression: !settings.noise_suppression })
            }
          >
            <span className="switch-knob" />
          </button>
        </div>

        {nativeHost && nativeEnabled !== null && (
          <div className="audio-switch-row">
            <div>
              <div className="setting-title">
                <Icon name="headphones" size={15} /> Нативный аудиодвижок (бета)
                {nativeEnabled && <span className="audio-live-badge">вкл</span>}
              </div>
              <p className="muted small">
                Обрабатывает звук внутри приложения: меньше задержка и стабильнее связь.
                Применяется к новым аудиозвонкам; если движок не подключится, звонок сам
                переключится на WebRTC.
              </p>
            </div>
            <button
              type="button"
              role="switch"
              aria-checked={nativeEnabled}
              className={`switch ${nativeEnabled ? "on" : ""}`}
              disabled={nativeBusy}
              onClick={() => void toggleNative()}
            >
              <span className="switch-knob" />
            </button>
          </div>
        )}

        <div className="audio-actions">
          <button
            type="button"
            className="ghost"
            disabled={refreshing}
            onClick={() => void refresh()}
          >
            <Icon name="refresh" size={16} />
            {refreshing ? "Обновляем…" : "Обновить список"}
          </button>
        </div>

        <div className="audio-test">
          <button
            type="button"
            className={`audio-test-btn ${testing ? "on" : ""}`}
            onClick={() => (testing ? void stopTest() : void startTest(loopback))}
          >
            <Icon name={testing ? "mic-off" : "mic"} size={16} />
            {testing ? "Остановить проверку" : "Проверить микрофон"}
          </button>

          {testing && (
            <>
              <div
                className="audio-meter"
                role="meter"
                aria-label="Уровень микрофона"
                aria-valuemin={0}
                aria-valuemax={100}
                aria-valuenow={percent}
              >
                <div className="audio-meter-fill" style={{ width: `${percent}%` }} />
              </div>
              <div className="audio-meter-row">
                <span className="muted small">{meterText(level)}</span>
                <span className={`audio-speech ${level && isSpeech(level.vad) ? "on" : ""}`}>
                  {level ? speechLabel(level.vad) : "—"}
                </span>
              </div>
              <label className="audio-loopback">
                <input
                  type="checkbox"
                  checked={loopback}
                  onChange={(event) => void chooseLoopback(event.target.checked)}
                />
                Слышать себя
              </label>
              <p className="muted small">{loopbackHint(loopback)}</p>
            </>
          )}
        </div>

        {error && <div className="login-error">{error}</div>}
      </div>
    </>
  );
}
