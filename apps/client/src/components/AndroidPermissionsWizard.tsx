import { useCallback, useEffect, useRef, useState } from "react";
import {
  allPermissionsGranted,
  runtimePermissionsGranted,
  type AndroidPermissionsStatus,
} from "../androidPermissions";
import {
  getAndroidPermissionsStatus,
  openAppSettings,
  openFullScreenIntentSettings,
  requestAndroidRuntimePermissions,
  requestIgnoreBatteryOptimizations,
} from "../native";
import BrandLogo from "./BrandLogo";
import { BellIcon, PhoneIcon } from "./icons";

function Tick({ ok }: { ok: boolean }) {
  return (
    <span className={`perm-tick ${ok ? "ok" : ""}`} role="img" aria-label={ok ? "Выдано" : "Не выдано"}>
      {ok && (
        <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="3" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
          <path d="M5 12.5 10 17.5 19 7.5" />
        </svg>
      )}
    </span>
  );
}

function BatteryIcon() {
  return (
    <svg width="20" height="20" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.8" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
      <rect x="3" y="7" width="16" height="10" rx="2.5" />
      <path d="M21 10.5v3" />
      <path d="m11.5 9-2 3h3l-2 3" />
    </svg>
  );
}

/**
 * Android first-run wizard: one tap for notifications + microphone + camera,
 * then the two special accesses that Android only exposes as system toggles.
 * Ticks refresh on every return from system settings (`svyaz-node-android-resume`).
 */
export default function AndroidPermissionsWizard({
  initial,
  onClose,
}: {
  initial: AndroidPermissionsStatus;
  /** `completed` is true when everything is granted, false for «Настроить позже». */
  onClose: (completed: boolean) => void;
}) {
  const [status, setStatus] = useState<AndroidPermissionsStatus>(initial);
  const [busy, setBusy] = useState(false);
  const [blocked, setBlocked] = useState(false);
  const closed = useRef(false);

  const finish = useCallback(
    (completed: boolean) => {
      if (closed.current) return;
      closed.current = true;
      onClose(completed);
    },
    [onClose],
  );

  const refresh = useCallback(() => {
    const next = getAndroidPermissionsStatus();
    if (next) setStatus(next);
  }, []);

  useEffect(() => {
    const onVisible = () => {
      if (document.visibilityState === "visible") refresh();
    };
    window.addEventListener("svyaz-node-android-resume", refresh);
    window.addEventListener("focus", refresh);
    document.addEventListener("visibilitychange", onVisible);
    return () => {
      window.removeEventListener("svyaz-node-android-resume", refresh);
      window.removeEventListener("focus", refresh);
      document.removeEventListener("visibilitychange", onVisible);
    };
  }, [refresh]);

  const everything = allPermissionsGranted(status);
  useEffect(() => {
    if (!everything) return;
    const timer = window.setTimeout(() => finish(true), 900);
    return () => window.clearTimeout(timer);
  }, [everything, finish]);

  const runtimeOk = runtimePermissionsGranted(status);

  const grantRuntime = async () => {
    if (busy) return;
    if (blocked) {
      openAppSettings();
      return;
    }
    setBusy(true);
    try {
      const next = await requestAndroidRuntimePermissions();
      setStatus(next);
      // Still missing after the dialog: Android will not ask again, so the
      // button turns into a shortcut to the app settings page.
      setBlocked(!runtimePermissionsGranted(next));
    } finally {
      setBusy(false);
    }
  };

  return (
    <div className="modal-backdrop perms-backdrop">
      <div className="modal perms-wizard" role="dialog" aria-modal="true" aria-labelledby="perms-title">
        <div className="perms-head">
          <BrandLogo size={44} />
          <h3 id="perms-title">{everything ? "Всё готово" : "Настроим «Связь»"}</h3>
          <p className="muted">
            {everything
              ? "Сообщения и звонки будут приходить даже при выключенном экране."
              : "Несколько разрешений, чтобы сообщения и звонки приходили, как в обычном мессенджере."}
          </p>
        </div>

        <ul className="perms-list">
          <li className="perm-row">
            <span className="perm-icon"><BellIcon size={20} /></span>
            <div className="perm-text">
              <div className="setting-title">Уведомления, микрофон и камера</div>
              <div className="muted small">
                Уведомления о сообщениях, голосовые и видеозвонки.
                <span className="perm-sub">
                  <Tick ok={status.notifications} /> Уведомления
                  <Tick ok={status.microphone} /> Микрофон
                  <Tick ok={status.camera} /> Камера
                </span>
              </div>
            </div>
            {runtimeOk ? (
              <Tick ok />
            ) : (
              <button type="button" className="primary small-btn" disabled={busy} onClick={() => void grantRuntime()}>
                {blocked ? "Открыть настройки" : "Разрешить доступ"}
              </button>
            )}
          </li>

          {!status.full_screen_intent && (
            <li className="perm-row">
              <span className="perm-icon"><PhoneIcon size={20} /></span>
              <div className="perm-text">
                <div className="setting-title">Звонки поверх экрана блокировки</div>
                <div className="muted small">В открывшемся окне включите один тумблер и вернитесь назад.</div>
              </div>
              <button type="button" className="primary small-btn" onClick={openFullScreenIntentSettings}>
                Включить (1 тумблер)
              </button>
            </li>
          )}

          {!status.battery_unrestricted && (
            <li className="perm-row">
              <span className="perm-icon"><BatteryIcon /></span>
              <div className="perm-text">
                <div className="setting-title">Работа в фоне без ограничений батареи</div>
                <div className="muted small">Иначе система может усыпить приложение и пропустить звонок.</div>
              </div>
              <button type="button" className="primary small-btn" onClick={requestIgnoreBatteryOptimizations}>
                Разрешить в фоне
              </button>
            </li>
          )}
        </ul>

        <div className="perms-actions">
          {everything ? (
            <button type="button" className="primary" onClick={() => finish(true)}>
              Готово
            </button>
          ) : (
            <button type="button" className="ghost" onClick={() => finish(false)}>
              Настроить позже
            </button>
          )}
        </div>
      </div>
    </div>
  );
}
