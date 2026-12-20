import BrandLogo from "./BrandLogo";
import { useCallback, useEffect, useMemo, useRef, useState, type CSSProperties } from "react";
import { invoke, isTauri } from "../bridge";
import { diag } from "../diagnostics";
import { errorMessage } from "../errorText";
import { formatBytes } from "../format";
import type {
  AdminStorageStats,
  AdminUserDto,
  BlockedUserDto,
  InviteCodeInfo,
  NodeSettings,
  NodeUpdateCheck,
  PrivacySettings,
  SessionInfo,
  StoragePruneResult,
  StorageStats,
  Theme,
  UserDto,
} from "../types";
import type { PushState as WebPushState } from "../web/push";
import StorageSettings from "./StorageSettings";
import TransportSettingsCard from "./TransportSettings";
import AudioSettingsCard from "./AudioSettingsCard";
import { AdminFeedback, DiagnosticsPanel, FeedbackCard } from "./SupportSettings";
import { BoostyPerksCard, SupportProjectCard } from "./SupportProject";
import PerkSettings from "./PerkSettings";
import PerkBadge from "./PerkBadge";
import LocalServerPanel from "./LocalServerPanel";
import NodePackSummary from "./NodePackSummary";
import BridgeSettings from "./BridgeSettings";
import SecuritySettings from "./SecuritySettings";
import Avatar from "./Avatar";
import { ChevronLeftIcon } from "./icons";
import Icon from "./Icon";
import { currentVersionMessage } from "../updateCheck";
import {
  DEFAULT_UPDATE_FEED,
  PWA_RELEASE_API,
  webReleaseInfo,
  fileNameFromUrl,
  isInstallableAsset,
  isSafeUpdateUrl,
  parseUpdateManifest,
  resolveAppUpdate,
  serverUpdateForAdmin,
  type AppUpdateInfo,
} from "../updateFeed";
import { openExternal } from "../links";
import { localServerStatus } from "../localServer";
import { isWindowsDesktop } from "../windowsDesktop"
import type { PinnedNode } from "../nodeSetup";;
import { DEFAULT_BRANDING, DEFAULT_LEGAL, PACK_PRESETS, applyPackPreset, normalizePack, presetRequiresLegal, type LegalDocs, type Pack, type FederationRule } from "../pack";
import { stage5 } from "../stage5";
import type { AndroidPermissionsStatus } from "../androidPermissions";
import {
  readAndroidMediaPermissions,
  getNotificationStatus,
  isNativeAndroid,
  openAppSettings,
  openFullScreenIntentSettings,
  openSystemNotificationSettings,
  requestAndroidRuntimePermissions,
  requestIgnoreBatteryOptimizations,
  requestNotificationPermission,
  setBackgroundServiceEnabled,
  showNativeTestNotification,
  type NotificationStatus,
} from "../native";

function formatDate(ms: number | null | undefined): string {
  if (!ms) return "—";
  return new Date(ms).toLocaleString("ru-RU", {
    day: "2-digit",
    month: "2-digit",
    year: "numeric",
    hour: "2-digit",
    minute: "2-digit",
  });
}

function PasswordAndDevices({ onLogout }: { onLogout: () => Promise<void> }) {
  const [sessions, setSessions] = useState<SessionInfo[]>([]);
  const [sessionsError, setSessionsError] = useState<string | null>(null);
  const [sessionsBusy, setSessionsBusy] = useState(false);

  const [currentPassword, setCurrentPassword] = useState("");
  const [newPassword, setNewPassword] = useState("");
  const [confirmNewPassword, setConfirmNewPassword] = useState("");
  const [revokeOthers, setRevokeOthers] = useState(true);
  const [passwordBusy, setPasswordBusy] = useState(false);
  const [passwordMessage, setPasswordMessage] = useState<string | null>(null);
  const [passwordError, setPasswordError] = useState<string | null>(null);

  const loadSessions = async () => {
    setSessionsBusy(true);
    try {
      setSessions(await invoke<SessionInfo[]>("list_sessions"));
      setSessionsError(null);
    } catch (err) {
      setSessionsError(errorMessage(err));
    } finally {
      setSessionsBusy(false);
    }
  };

  useEffect(() => {
    void loadSessions();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  async function submitPassword(event: React.FormEvent) {
    event.preventDefault();
    setPasswordError(null);
    setPasswordMessage(null);
    if (newPassword.length < 8) {
      setPasswordError("Новый пароль должен содержать минимум 8 символов");
      return;
    }
    if (newPassword !== confirmNewPassword) {
      setPasswordError("Новые пароли не совпадают");
      return;
    }
    setPasswordBusy(true);
    try {
      await invoke("change_password", {
        currentPassword,
        newPassword,
        revokeOtherSessions: revokeOthers,
      });
      setPasswordMessage(
        revokeOthers ? "Пароль изменён, остальные сессии завершены" : "Пароль изменён",
      );
      setCurrentPassword("");
      setNewPassword("");
      setConfirmNewPassword("");
      await loadSessions();
    } catch (err) {
      setPasswordError(errorMessage(err));
    } finally {
      setPasswordBusy(false);
    }
  }

  async function revokeSession(session: SessionInfo) {
    try {
      await invoke("revoke_session", { sessionId: session.id });
      await loadSessions();
    } catch (err) {
      setSessionsError(errorMessage(err));
    }
  }

  return (
    <>
      <div className="card">
        <div className="setting-title">Смена пароля</div>
        <form className="security-form" onSubmit={submitPassword}>
          <label className="field">
            <span className="muted small">Текущий пароль</span>
            <input
              type="password"
              value={currentPassword}
              onChange={(event) => setCurrentPassword(event.target.value)}
              autoComplete="current-password"
            />
          </label>
          <label className="field">
            <span className="muted small">Новый пароль</span>
            <input
              type="password"
              value={newPassword}
              onChange={(event) => setNewPassword(event.target.value)}
              placeholder="минимум 8 символов"
              autoComplete="new-password"
            />
          </label>
          <label className="field">
            <span className="muted small">Повторите новый пароль</span>
            <input
              type="password"
              value={confirmNewPassword}
              onChange={(event) => setConfirmNewPassword(event.target.value)}
              autoComplete="new-password"
            />
          </label>
          <label className="checkbox-row">
            <input
              type="checkbox"
              checked={revokeOthers}
              onChange={(event) => setRevokeOthers(event.target.checked)}
            />
            <span>Завершить остальные сессии</span>
          </label>
          <button type="submit" className="primary" disabled={passwordBusy}>
            {passwordBusy ? "Сохранение…" : "Изменить пароль"}
          </button>
          {passwordError && <div className="login-error">{passwordError}</div>}
          {passwordMessage && <div className="muted small">{passwordMessage}</div>}
        </form>
      </div>

      <div className="card">
        <div className="setting-title">Активные устройства</div>
        <p className="muted small">
          Каждый вход создаёт отдельное устройство. Завершение сессии сразу закрывает
          её подключение к серверу.
        </p>
        {sessionsError && <div className="login-error">{sessionsError}</div>}
        <div className="session-list">
          {sessions.map((session) => (
            <div className="session-row" key={session.id}>
              <div className="session-main">
                <div className="session-name">
                  {session.device_name || "Устройство"}
                  {session.is_current && (
                    <span className="session-badge">Текущее</span>
                  )}
                  {session.has_e2e_key === false && (
                    <span
                      className="session-badge session-badge-warn"
                      title="Устройство не получает зашифрованные сообщения"
                    >
                      без ключа
                    </span>
                  )}
                </div>
                <div className="muted small">
                  Вход: {formatDate(session.created_at)}
                  {session.last_used_at
                    ? ` · активна: ${formatDate(session.last_used_at)}`
                    : ""}
                </div>
              </div>
              {!session.is_current && (
                <button
                  type="button"
                  className="ghost"
                  disabled={sessionsBusy}
                  onClick={() => void revokeSession(session)}
                >
                  Завершить
                </button>
              )}
            </div>
          ))}
          {!sessions.length && !sessionsError && (
            <div className="muted small">{sessionsBusy ? "Загрузка…" : "Сессий нет"}</div>
          )}
        </div>
      </div>

      <div className="card">
        <button className="danger logout-button" onClick={() => void onLogout()}>
          Выйти из аккаунта
        </button>
      </div>
    </>
  );
}

function PinAndBlocked({ onBlockedChanged }: { onBlockedChanged: () => void }) {
  const [pinEnabled, setPinEnabled] = useState(false);
  const [pin, setPin] = useState("");
  const [pinConfirm, setPinConfirm] = useState("");
  const [pinCurrent, setPinCurrent] = useState("");
  const [pinMessage, setPinMessage] = useState<string | null>(null);
  const [pinError, setPinError] = useState<string | null>(null);
  const [pinBusy, setPinBusy] = useState(false);

  const [blocked, setBlocked] = useState<BlockedUserDto[]>([]);
  const [blockedError, setBlockedError] = useState<string | null>(null);

  const loadBlocked = async () => {
    try {
      setBlocked(await invoke<BlockedUserDto[]>("list_blocked_users"));
      setBlockedError(null);
    } catch (err) {
      setBlockedError(errorMessage(err));
    }
  };

  useEffect(() => {
    void invoke<boolean>("pin_status")
      .then(setPinEnabled)
      .catch(() => undefined);
    void loadBlocked();
  }, []);

  async function enablePin(event: React.FormEvent) {
    event.preventDefault();
    setPinError(null);
    setPinMessage(null);
    if (!/^\d{4,8}$/.test(pin)) {
      setPinError("ПИН-код — от 4 до 8 цифр");
      return;
    }
    if (pin !== pinConfirm) {
      setPinError("ПИН-коды не совпадают");
      return;
    }
    setPinBusy(true);
    try {
      await invoke("set_pin", { pin });
      setPinEnabled(true);
      setPin("");
      setPinConfirm("");
      setPinMessage("ПИН-код установлен");
    } catch (err) {
      setPinError(errorMessage(err));
    } finally {
      setPinBusy(false);
    }
  }

  async function disablePin() {
    setPinError(null);
    setPinMessage(null);
    setPinBusy(true);
    try {
      const ok = await invoke<boolean>("clear_pin", { pin: pinCurrent });
      if (!ok) {
        setPinError("Неверный ПИН-код");
        return;
      }
      setPinEnabled(false);
      setPinCurrent("");
      setPinMessage("ПИН-код отключён");
    } catch (err) {
      setPinError(errorMessage(err));
    } finally {
      setPinBusy(false);
    }
  }

  async function unblock(userId: string) {
    try {
      await invoke("unblock_user", { userId });
      await loadBlocked();
      onBlockedChanged();
    } catch (err) {
      setBlockedError(errorMessage(err));
    }
  }

  return (
    <>
      <div className="card">
        <div className="setting-title">ПИН-код приложения</div>
        <p className="muted small">
          Локальная блокировка на этом устройстве. ПИН-код запрашивается при каждом
          запуске.
        </p>
        {pinEnabled ? (
          <div className="security-form">
            <label className="field">
              <span className="muted small">Текущий ПИН-код</span>
              <input
                type="password"
                inputMode="numeric"
                maxLength={8}
                value={pinCurrent}
                onChange={(event) =>
                  setPinCurrent(event.target.value.replace(/\D/g, "").slice(0, 8))
                }
              />
            </label>
            <button
              className="danger"
              disabled={pinBusy || pinCurrent.length < 4}
              onClick={() => void disablePin()}
            >
              Отключить ПИН-код
            </button>
          </div>
        ) : (
          <form className="security-form" onSubmit={enablePin}>
            <label className="field">
              <span className="muted small">Новый ПИН-код (4–8 цифр)</span>
              <input
                type="password"
                inputMode="numeric"
                maxLength={8}
                value={pin}
                onChange={(event) => setPin(event.target.value.replace(/\D/g, "").slice(0, 8))}
              />
            </label>
            <label className="field">
              <span className="muted small">Повторите ПИН-код</span>
              <input
                type="password"
                inputMode="numeric"
                maxLength={8}
                value={pinConfirm}
                onChange={(event) =>
                  setPinConfirm(event.target.value.replace(/\D/g, "").slice(0, 8))
                }
              />
            </label>
            <button type="submit" className="primary" disabled={pinBusy}>
              {pinBusy ? "Сохранение…" : "Установить ПИН-код"}
            </button>
          </form>
        )}
        {pinError && <div className="login-error">{pinError}</div>}
        {pinMessage && <div className="muted small">{pinMessage}</div>}
      </div>

      <div className="card">
        <div className="setting-title">Чёрный список</div>
        <p className="muted small">
          Сообщения заблокированных пользователей не показываются и не считаются
          непрочитанными. Заблокировать можно из карточки чата.
        </p>
        {blockedError && <div className="login-error">{blockedError}</div>}
        <div className="session-list">
          {blocked.map((user) => (
            <div className="session-row" key={user.user_id}>
              <div className="session-main">
                <div className="session-name">{user.display_name || user.username}</div>
                <div className="muted small">@{user.username}</div>
              </div>
              <button className="ghost" onClick={() => void unblock(user.user_id)}>
                Разблокировать
              </button>
            </div>
          ))}
          {!blocked.length && <div className="muted small">Никого не заблокировали</div>}
        </div>
      </div>
    </>
  );
}

function inviteLink(invite: InviteCodeInfo): string {
  return invite.invite_url || invite.deep_link || invite.code;
}

/** Stage 2C: whether strangers may find this account and write first. */
function DirectoryPrivacyCard() {
  const [settings, setSettings] = useState<PrivacySettings | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    let cancelled = false;
    invoke<PrivacySettings>("get_privacy")
      .then((next) => {
        if (!cancelled) setSettings(next);
      })
      .catch((err) => {
        if (!cancelled) setError(errorMessage(err));
      });
    return () => {
      cancelled = true;
    };
  }, []);

  async function save(discoverable?: boolean, dmPrivacy?: string) {
    setBusy(true);
    setError(null);
    try {
      setSettings(await invoke<PrivacySettings>("update_privacy", { discoverable, dmPrivacy }));
    } catch (err) {
      setError(errorMessage(err));
    } finally {
      setBusy(false);
    }
  }

  const discoverable = settings?.discoverable ?? false;
  const dmPrivacy = settings?.dm_privacy ?? "everyone";
  return (
    <div className="card">
      <div className="settings-row">
        <div>
          <div className="setting-title">Меня можно найти в других узлах</div>
          <div className="muted small">
            Ник записи в общей сети узлов, которые включили публичный справочник.
            Выключено — вас не видно никому, кроме своего узла.
          </div>
        </div>
        <button
          type="button"
          role="switch"
          aria-checked={discoverable}
          className={`switch ${discoverable ? "on" : ""}`}
          disabled={busy || !settings}
          onClick={() => void save(!discoverable, undefined)}
        >
          <span className="switch-knob" />
        </button>
      </div>
      <div className="settings-row">
        <div>
          <div className="setting-title">Кто может писать первым</div>
          <div className="muted small">
            Незнакомцы всё равно попадают в тихую папку «Запросы» и могут
            отправить только одно сообщение, пока вы не примете запрос.
          </div>
        </div>
        <select
          className="privacy-select"
          value={dmPrivacy}
          disabled={busy || !settings}
          onChange={(event) => void save(undefined, event.target.value)}
        >
          <option value="everyone">Все из сети</option>
          <option value="trusted_nodes">Только доверенные узлы</option>
          <option value="contacts_only">Только мои контакты</option>
        </select>
      </div>
      {error && <div className="muted small">{error}</div>}
    </div>
  );
}

/** Stage 2C: operator switch that publishes this node to the nickname gossip. */
function DirectoryNodeCard() {
  const [settings, setSettings] = useState<NodeSettings | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    let cancelled = false;
    invoke<NodeSettings>("admin_node_settings")
      .then((next) => {
        if (!cancelled) setSettings(next);
      })
      .catch((err) => {
        if (!cancelled) setError(errorMessage(err));
      });
    return () => {
      cancelled = true;
    };
  }, []);

  async function toggle(directoryPublic: boolean) {
    setBusy(true);
    setError(null);
    try {
      setSettings(await invoke<NodeSettings>("admin_set_node_settings", { directoryPublic }));
    } catch (err) {
      setError(errorMessage(err));
    } finally {
      setBusy(false);
    }
  }

  const enabled = settings?.directory_public ?? false;
  return (
    <div className="card">
      <div className="settings-row">
        <div>
          <div className="setting-title">Публичный узел</div>
          <div className="muted small">
            Публиковать ники своих пользователей (только тех, кто разрешил
            поиск) в общей сети узлов и принимать чужие записи. Выключено —
            узел не участвует в справочнике.
          </div>
        </div>
        <button
          type="button"
          role="switch"
          aria-checked={enabled}
          className={`switch ${enabled ? "on" : ""}`}
          disabled={busy || !settings}
          onClick={() => void toggle(!enabled)}
        >
          <span className="switch-knob" />
        </button>
      </div>
      {error && <div className="muted small">{error}</div>}
    </div>
  );
}

/** Stage 2D: node-side media retention policy and BlobStore usage. */
function MediaStorageCard() {
  const [settings, setSettings] = useState<NodeSettings | null>(null);
  const [stats, setStats] = useState<AdminStorageStats | null>(null);
  const [mode, setMode] = useState("max_disk_gb");
  const [maxDiskGb, setMaxDiskGb] = useState(10);
  const [ttlDays, setTtlDays] = useState(90);
  const [busy, setBusy] = useState(false);
  const [notice, setNotice] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);

  const apply = useCallback((next: NodeSettings) => {
    setSettings(next);
    setMode(next.media_retention_mode);
    setMaxDiskGb(next.media_max_disk_gb);
    setTtlDays(next.media_ttl_days);
  }, []);

  useEffect(() => {
    let cancelled = false;
    Promise.all([
      invoke<NodeSettings>("admin_node_settings"),
      invoke<AdminStorageStats>("admin_storage_stats"),
    ])
      .then(([next, usage]) => {
        if (cancelled) return;
        apply(next);
        setStats(usage);
        setError(null);
      })
      .catch((err) => {
        if (!cancelled) setError(errorMessage(err));
      });
    return () => {
      cancelled = true;
    };
  }, [apply]);

  async function save() {
    setBusy(true);
    setError(null);
    setNotice(null);
    try {
      const next = await invoke<NodeSettings>("admin_set_media_retention", {
        mode,
        maxDiskGb,
        ttlDays,
      });
      apply(next);
      setStats(await invoke<AdminStorageStats>("admin_storage_stats"));
      setNotice("Политика хранения обновлена");
    } catch (err) {
      setError(errorMessage(err));
    } finally {
      setBusy(false);
    }
  }

  async function prune() {
    setBusy(true);
    setError(null);
    setNotice(null);
    try {
      const result = await invoke<StoragePruneResult>("admin_storage_prune");
      setStats(result.stats);
      setNotice(
        `Удалено оригиналов: ${result.removed_originals}, превью: ${result.removed_previews} · ` +
          `освобождено ${formatBytes(result.freed_bytes)}`,
      );
    } catch (err) {
      setError(errorMessage(err));
    } finally {
      setBusy(false);
    }
  }

  const used = stats?.used_bytes ?? 0;
  const limit = stats?.limit_bytes ?? 0;
  const percent = limit > 0 ? Math.min(100, Math.round((used / limit) * 100)) : 0;
  const modeHelp =
    mode === "forever"
      ? "Файлы хранятся на узле, пока их не удалит администратор."
      : mode === "ttl_days"
        ? "Файлы старше указанного срока удаляются автоматически."
        : "При переполнении квоты первыми удаляются самые старые тяжёлые оригиналы, превью остаются.";

  return (
    <div className="card" id="media-storage">
      <div className="setting-title">Хранилище медиа</div>
      <p className="muted small">
        Сервер видит только шифртекст: ни имён файлов, ни типа содержимого. Медиа
        хранится на узле по выбранной политике.
      </p>
      <div className="usage-line">
        <span className="usage-value">{formatBytes(used)}</span>
        <span className="muted"> / {limit > 0 ? formatBytes(limit) : "без квоты"}</span>
      </div>
      <div className="storage-bar" role="img" aria-label={`Занято ${percent}% хранилища`}>
        <span
          className="storage-seg"
          style={{ width: `${limit > 0 ? percent : used > 0 ? 100 : 0}%` }}
        />
      </div>
      <div className="muted small">
        Оригиналов: {stats?.originals_count ?? 0} ({formatBytes(stats?.originals_bytes ?? 0)}) · превью:{" "}
        {stats?.previews_count ?? 0} ({formatBytes(stats?.previews_bytes ?? 0)})
      </div>

      <label className="field">
        <span className="muted small">Политика хранения</span>
        <select value={mode} onChange={(event) => setMode(event.target.value)}>
          <option value="max_disk_gb">Ограничить размер (безопасно)</option>
          <option value="ttl_days">Хранить N дней</option>
          <option value="forever">Хранить всегда</option>
        </select>
      </label>
      <p className="muted small">{modeHelp}</p>
      {mode === "max_disk_gb" && (
        <label className="field">
          <span className="muted small">Максимум, ГБ</span>
          <input
            type="number"
            min={1}
            value={maxDiskGb}
            onChange={(event) => setMaxDiskGb(Math.max(1, Number(event.target.value) || 1))}
          />
        </label>
      )}
      {mode === "ttl_days" && (
        <label className="field">
          <span className="muted small">Срок хранения, дней</span>
          <input
            type="number"
            min={1}
            value={ttlDays}
            onChange={(event) => setTtlDays(Math.max(1, Number(event.target.value) || 1))}
          />
        </label>
      )}
      <div className="row-actions">
        {!settings && <span className="muted small">Загрузка настроек узла…</span>}
        <button type="button" disabled={busy || !settings} onClick={() => void save()}>
          {busy ? "Сохранение…" : "Сохранить политику"}
        </button>
        <button type="button" className="ghost" disabled={busy} onClick={() => void prune()}>
          Запустить очистку сейчас
        </button>
      </div>
      {notice && <div className="muted small">{notice}</div>}
      {error && <div className="muted small">{error}</div>}
    </div>
  );
}

function AdminAccess({ meId }: { meId: string | null }) {
  const [invites, setInvites] = useState<InviteCodeInfo[]>([]);
  const [users, setUsers] = useState<AdminUserDto[]>([]);
  const [label, setLabel] = useState("");
  const [maxUses, setMaxUses] = useState(1);
  const [ttlHours, setTtlHours] = useState<number | null>(24);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [copied, setCopied] = useState<string | null>(null);
  const [created, setCreated] = useState<InviteCodeInfo | null>(null);
  const [pendingTotp, setPendingTotp] = useState<string | null>(null);
  const [recovery, setRecovery] = useState<{
    userId: string;
    username: string;
    code: string;
    expiresAt: number;
  } | null>(null);
  const [adminNotice, setAdminNotice] = useState<string | null>(null);

  const load = async () => {
    try {
      const [list, people] = await Promise.all([
        invoke<InviteCodeInfo[]>("list_invites"),
        invoke<AdminUserDto[]>("admin_users"),
      ]);
      setInvites(list);
      setUsers(people);
      setError(null);
    } catch (err) {
      setError(errorMessage(err));
    }
  };

  useEffect(() => {
    void load();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  async function copy(value: string, key: string) {
    try {
      await navigator.clipboard.writeText(value);
      setCopied(key);
      window.setTimeout(() => setCopied((current) => (current === key ? null : current)), 2500);
    } catch {
      setError("Не удалось скопировать — выделите ссылку вручную");
    }
  }

  async function createInvite() {
    setBusy(true);
    setError(null);
    try {
      const invite = await invoke<InviteCodeInfo>("create_invite", {
        maxUses,
        ttlHours,
        label: label.trim() || null,
      });
      setCreated(invite);
      setLabel("");
      setInvites(await invoke<InviteCodeInfo[]>("list_invites"));
      await copy(inviteLink(invite), invite.code);
    } catch (err) {
      setError(errorMessage(err));
    } finally {
      setBusy(false);
    }
  }

  async function revoke(code: string) {
    setBusy(true);
    setError(null);
    try {
      await invoke("revoke_invite", { code });
      setInvites(await invoke<InviteCodeInfo[]>("list_invites"));
      if (created?.code === code) setCreated(null);
    } catch (err) {
      setError(errorMessage(err));
    } finally {
      setBusy(false);
    }
  }

  const active = invites.filter((invite) => !invite.revoked);

  async function issueRecovery(user: AdminUserDto) {
    setBusy(true);
    setError(null);
    setAdminNotice(null);
    try {
      const response = await invoke<{ code: string; expires_at: number }>(
        "admin_issue_recovery_code",
        { userId: user.user_id },
      );
      setRecovery({
        userId: user.user_id,
        username: user.username,
        code: response.code,
        expiresAt: response.expires_at,
      });
    } catch (err) {
      setError(errorMessage(err));
    } finally {
      setBusy(false);
    }
  }

  async function resetTotp(userId: string, username: string) {
    setBusy(true);
    setError(null);
    try {
      await invoke("admin_reset_totp", { userId });
      setPendingTotp(null);
      setAdminNotice(`Двухфакторная защита сброшена для @${username}`);
      setUsers(await invoke<AdminUserDto[]>("admin_users"));
    } catch (err) {
      setError(errorMessage(err));
    } finally {
      setBusy(false);
    }
  }

  async function revokeRecoveryCode(userId: string) {
    setBusy(true);
    try {
      await invoke("admin_revoke_recovery_codes", { userId });
      setRecovery(null);
      setAdminNotice("Код восстановления отозван");
    } catch (err) {
      setError(errorMessage(err));
    } finally {
      setBusy(false);
    }
  }

  async function setUserBanned(user: AdminUserDto, banned: boolean) {
    setBusy(true);
    setError(null);
    setAdminNotice(null);
    try {
      await stage5(
        banned ? "POST" : "DELETE",
        `/api/admin/users/${encodeURIComponent(user.user_id)}/ban`,
      );
      setUsers(await invoke<AdminUserDto[]>("admin_users"));
      setAdminNotice(
        banned
          ? `Пользователь @${user.username} забанен`
          : `Пользователь @${user.username} разбанен`,
      );
    } catch (err) {
      setError(errorMessage(err));
    } finally {
      setBusy(false);
    }
  }

  return (
    <div className="card admin-access" id="settings-invites">
      <div className="setting-title">Приглашения и доступ</div>
      <p className="muted small">
        Новые участники могут зарегистрироваться только по приглашению. Ссылку можно
        отправить в любом мессенджере — она откроет приложение.
      </p>

      <div className="invite-create">
        <label className="field compact invite-label-field">
          <span className="muted small">Кому</span>
          <input
            value={label}
            onChange={(event) => setLabel(event.target.value)}
            maxLength={64}
            placeholder="например, Анна"
          />
        </label>
        <div className="field compact">
          <span className="muted small">Использований</span>
          <div className="segmented" role="group" aria-label="Сколько раз можно использовать">
            {[1, 5, 10].map((value) => (
              <button
                key={value}
                type="button"
                className={maxUses === value ? "active" : ""}
                onClick={() => setMaxUses(value)}
              >
                {value}
              </button>
            ))}
          </div>
        </div>
        <div className="field compact">
          <span className="muted small">Срок</span>
          <div className="segmented" role="group" aria-label="Срок действия ссылки">
            {[
              { hours: 24, label: "24 часа" },
              { hours: 168, label: "7 дней" },
              { hours: null, label: "Бессрочно" },
            ].map((option) => (
              <button
                key={option.label}
                type="button"
                className={ttlHours === option.hours ? "active" : ""}
                onClick={() => setTtlHours(option.hours)}
              >
                {option.label}
              </button>
            ))}
          </div>
        </div>
      </div>

      <button type="button" className="primary" disabled={busy} onClick={() => void createInvite()}>
        {busy ? "Создание…" : "Создать ссылку-приглашение"}
      </button>
      {error && <div className="login-error">{error}</div>}

      {created && (
        <div className="invite-created">
          <div className="muted small">Готовая ссылка</div>
          <div className="invite-link-row">
            <span className="mono invite-link-text">{inviteLink(created)}</span>
            <button
              type="button"
              className="ghost"
              onClick={() => void copy(inviteLink(created), created.code)}
            >
              {copied === created.code ? "Скопировано" : "Скопировать"}
            </button>
          </div>
        </div>
      )}

      <div className="invite-list">
        {active.map((invite) => (
          <div className="invite-row" key={invite.code}>
            <div className="invite-row-main">
              <div className="invite-row-title">
                {invite.label?.trim() || "Без названия"}
                <span className="muted small">
                  {" "}
                  · {invite.uses}/{invite.max_uses}
                  {invite.expires_at
                    ? ` · до ${formatDate(invite.expires_at)}`
                    : " · бессрочная"}
                </span>
              </div>
              <div className="mono small invite-link-text muted">{inviteLink(invite)}</div>
            </div>
            <div className="invite-actions">
              <button
                type="button"
                className="ghost"
                onClick={() => void copy(inviteLink(invite), invite.code)}
              >
                {copied === invite.code ? "Скопировано" : "Скопировать"}
              </button>
              <button
                type="button"
                className="ghost danger-text"
                disabled={busy}
                onClick={() => void revoke(invite.code)}
              >
                Отозвать
              </button>
            </div>
          </div>
        ))}
        {!active.length && <div className="muted small">Активных ссылок пока нет</div>}
      </div>

      <div className="admin-users">
        <div className="setting-title">Зарегистрированные ({users.length})</div>
        <div className="admin-users-list">
          {users.map((user) => (
            <div className="admin-user-row" key={user.user_id}>
              <div className="admin-user-main">
                <span className="admin-user-name">{user.display_name || user.username}</span>
                <span className="muted small">@{user.username}</span>
                {user.is_server_admin && <span className="session-badge">Админ</span>}
                {user.totp_enabled && <span className="session-badge">2FA</span>}
                {user.backup_mode === "strict" && (
                  <span className="session-badge">Приватность</span>
                )}
                {user.banned && (
                  <span className="session-badge danger-text">Забанен</span>
                )}
              </div>
              <div className="admin-user-actions">
                <span className="muted small">{formatDate(user.created_at)}</span>
                {pendingTotp === user.user_id ? (
                  <span className="invite-actions">
                    <span className="muted small">Сбросить 2FA?</span>
                    <button
                      type="button"
                      className="ghost danger-text"
                      disabled={busy}
                      onClick={() => void resetTotp(user.user_id, user.username)}
                    >
                      Да
                    </button>
                    <button
                      type="button"
                      className="ghost"
                      onClick={() => setPendingTotp(null)}
                    >
                      Нет
                    </button>
                  </span>
                ) : (
                  <span className="invite-actions">
                    <button
                      type="button"
                      className="ghost small-btn"
                      disabled={busy}
                      onClick={() => void issueRecovery(user)}
                    >
                      Сброс пароля
                    </button>
                    {user.totp_enabled && (
                      <button
                        type="button"
                        className="ghost small-btn danger-text"
                        disabled={busy}
                        onClick={() => setPendingTotp(user.user_id)}
                      >
                        Сбросить 2FA
                      </button>
                    )}
                    {user.user_id !== meId && (
                      <button
                        type="button"
                        className={`ghost small-btn${user.banned ? "" : " danger-text"}`}
                        disabled={busy}
                        onClick={() => void setUserBanned(user, !user.banned)}
                      >
                        {user.banned ? "Разбанить" : "Забанить"}
                      </button>
                    )}
                  </span>
                )}
              </div>
            </div>
          ))}
          {!users.length && <div className="muted small">Пока никого нет</div>}
        </div>
        {adminNotice && (
          <div className="muted small" role="status">
            {adminNotice}
          </div>
        )}
      </div>

      {recovery && (
        <div
          className="modal-backdrop"
          role="dialog"
          aria-modal="true"
          aria-label="Код восстановления"
        >
          <div className="modal">
            <div className="modal-head">
              <h3>Код восстановления доступа</h3>
              <button
                type="button"
                className="icon"
                onClick={() => setRecovery(null)}
              >
                <Icon name="x" size={18} />
              </button>
            </div>
            <p className="muted small">
              Передайте этот одноразовый код пользователю @{recovery.username} по
              доверенному каналу. Код действует до {formatDate(recovery.expiresAt)} и
              работает один раз.
            </p>
            <div className="totp-secret">
              <code className="mono">{recovery.code}</code>
              <button
                type="button"
                className="ghost small-btn"
                onClick={() => void copy(recovery.code, "recovery")}
              >
                {copied === "recovery" ? "Скопировано" : "Скопировать"}
              </button>
            </div>
            <div className="modal-actions">
              <button
                type="button"
                className="ghost danger-text"
                disabled={busy}
                onClick={() => void revokeRecoveryCode(recovery.userId)}
              >
                Отозвать код
              </button>
              <button type="button" className="primary" onClick={() => setRecovery(null)}>
                Готово
              </button>
            </div>
          </div>
        </div>
      )}
    </div>
  );
}

function AdminNodePack({ platform, role }: { platform: string; role: "admin" | "user" }) {
  const [sidecar, setSidecar] = useState(false);
  const [copied, setCopied] = useState(false);
  const [pack, setPack] = useState<Pack>(() => normalizePack(null));
  const [target, setTarget] = useState("");
  const [ruleType, setRuleType] = useState<"allow" | "block">("allow");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [nodeUpdate, setNodeUpdate] = useState<NodeUpdateCheck | null>(null);
  const [updateBusy, setUpdateBusy] = useState(false);
  const [updateError, setUpdateError] = useState<string | null>(null);
  const fileRef = useRef<HTMLInputElement | null>(null);
  const importRef = useRef<HTMLInputElement | null>(null);
  type AuditEntry = { id: number; actor_user_id: string; action: string; target: string; details_json: string; created_at: number };
  const [entries, setEntries] = useState<AuditEntry[]>([]);
  const [more, setMore] = useState(false);
  const [note, setNote] = useState("");
  const readAudit = useCallback(async (before?: number) => {
    try {
      const page = await stage5<AuditEntry[]>("GET", `/api/admin/audit-log?limit=20${before ? `&before=${before}` : ""}`);
      setEntries(old => before ? [...old, ...page] : page);
      setMore(page.length === 20);
    } catch (err) { setError(errorMessage(err)); }
  }, []);

  const load = useCallback(async () => {
    try {
      const [policies, branding, rules, legal] = await Promise.all([
        stage5<Pack["policies"]>("GET", "/api/admin/policies"),
        stage5<Pack["branding"]>("GET", "/api/admin/branding"),
        stage5<FederationRule[]>("GET", "/api/admin/federation/rules"),
        stage5<LegalDocs>("GET", "/api/admin/legal"),
      ]);
      setPack(normalizePack({ policies, branding, federation_rules: rules, legal }));
      setError(null);
      await readAudit();
    } catch (err) { setError(errorMessage(err)); }
  }, [readAudit]);

  const checkNodeUpdate = useCallback(async () => {
    setUpdateBusy(true);
    setUpdateError(null);
    setNodeUpdate(null);
    try {
      setCopied(false);
      const [update, node, local] = await Promise.all([
        stage5<NodeUpdateCheck>("GET", "/api/admin/update-check"),
        stage5<{ version: string; node_id: string }>("GET", "/api/node/info"),
        isWindowsDesktop(platform) ? localServerStatus().catch(() => null) : null,
      ]);
      setSidecar(Boolean(local?.running && node.node_id && node.node_id === local.node_id));
      setNodeUpdate({ ...update, current_version: node.version });
    } catch (err) {
      setUpdateError(errorMessage(err));
    } finally {
      setUpdateBusy(false);
    }
  }, [platform]);
  useEffect(() => { void load(); }, [load]);
  useEffect(() => { if (platform && role === "admin") void checkNodeUpdate(); }, [checkNodeUpdate, platform, role]);
  const notice = serverUpdateForAdmin(nodeUpdate && {
    server: { version: nodeUpdate.latest_version, notes: nodeUpdate.notes ?? "" },
  }, nodeUpdate?.current_version ?? "", role);

  function updateBrand(key: keyof typeof DEFAULT_BRANDING, value: string) {
    setPack((current) => ({ ...current, branding: { ...current.branding, [key]: value } }));
  }
  const legal = pack.legal ?? DEFAULT_LEGAL;
  function updateLegal<K extends keyof LegalDocs>(key: K, value: LegalDocs[K]) {
    setPack((current) => ({ ...current, legal: { ...(current.legal ?? DEFAULT_LEGAL), [key]: value } }));
  }
  async function save() {
    setBusy(true); setError(null);
    try {
      await Promise.all([
        stage5("PATCH", "/api/admin/policies", pack.policies),
        stage5("PATCH", "/api/admin/branding", pack.branding),
        pack.legal ? stage5("PATCH", "/api/admin/legal", pack.legal) : Promise.resolve(null),
      ]);
      await load();
    } catch (err) { setError(errorMessage(err)); } finally { setBusy(false); }
  }
  async function addRule(event: React.FormEvent) {
    event.preventDefault();
    const value = target.trim(); if (!value) return;
    setBusy(true); setError(null);
    try {
      const rule = await stage5<FederationRule>("POST", "/api/admin/federation/rules", { target: value, rule_type: ruleType, note });
      setPack(old => ({ ...old, federation_rules: [...old.federation_rules.filter(r => r.target !== rule.target), rule] }));
      setTarget(""); setNote(""); await readAudit();
    }
    catch (err) { setError(errorMessage(err)); } finally { setBusy(false); }
  }
  async function removeRule(rule: FederationRule) {
    setBusy(true); setError(null);
    try {
      await stage5("DELETE", "/api/admin/federation/rules", { target: rule.target });
      setPack(old => ({ ...old, federation_rules: old.federation_rules.filter(r => r.target !== rule.target) }));
      await readAudit();
    }
    catch (err) { setError(errorMessage(err)); } finally { setBusy(false); }
  }
  async function exportPack() {
    setBusy(true); setError(null);
    try {
      const profile = await stage5<unknown>("GET", "/api/admin/pack/export");
      const blob = new Blob([JSON.stringify(profile, null, 2)], { type: "application/json" });
      const url = URL.createObjectURL(blob); const link = document.createElement("a");
      link.href = url; link.download = "svyaz-node-profile.json"; link.click(); URL.revokeObjectURL(url);
    } catch (err) { setError(errorMessage(err)); } finally { setBusy(false); }
  }
  async function importPack(file?: File) {
    if (!file) return;
    setError(null);
    try {
      const parsed: unknown = JSON.parse(await file.text());
      await stage5("POST", "/api/admin/pack/import", parsed);
      await load();
    } catch (err) { setError(`Не удалось импортировать набор настроек: ${errorMessage(err)}`); }
  }
  async function uploadLogo(file?: File) {
    if (!file) return;
    setError(null);
    if (!/^image\/(png|jpeg|webp)$/.test(file.type) || file.size > 2 * 1024 * 1024) { setError("Выберите PNG, JPEG или WebP до 2 МиБ."); return; }
    try {
      const base64 = await new Promise<string>((resolve, reject) => {
        const reader = new FileReader(); reader.onerror = () => reject(new Error("Не удалось прочитать файл"));
        reader.onload = () => resolve(String(reader.result).split(",", 2)[1] ?? ""); reader.readAsDataURL(file);
      });
      await stage5("POST", "/api/admin/branding/logo", { mime: file.type, base64 });
      updateBrand("logo_url", "/api/node/logo");
      setError(null);
    } catch (err) { setError(errorMessage(err)); }
  }

  return <div className="card admin-node-pack">
    <div className="setting-title">Политики и Админ-пак</div>
    <p className="muted small">Публичное оформление, правила узла, доступ и хранение данных.</p>
    {error && <div className="login-error">{error}</div>}
    <div className="segmented" role="group" aria-label="Пресет правил">
      {PACK_PRESETS.map((preset) => <button key={preset.id} type="button" title={preset.preview} onClick={() => setPack((current) => ({ ...current, policies: { ...applyPackPreset(preset.id), official_news_enabled: current.policies.official_news_enabled }, legal: { ...(current.legal ?? DEFAULT_LEGAL), require_acceptance: presetRequiresLegal(preset.id) } }))}>{preset.label}<span className="muted small">{preset.preview}</span></button>)}
    </div>
    <div className="invite-create">
      <label className="field compact"><span className="muted small">Публичное имя</span><input value={pack.branding.display_name} maxLength={120} onChange={(event) => updateBrand("display_name", event.target.value)} /></label>
      <label className="field compact"><span className="muted small">Описание</span><textarea value={pack.branding.description} maxLength={1000} onChange={(event) => updateBrand("description", event.target.value)} /></label>
      <label className="field compact"><span className="muted small">Правила (Markdown, отображаются как текст)</span><textarea value={pack.branding.rules_markdown} maxLength={12000} rows={5} onChange={(event) => updateBrand("rules_markdown", event.target.value)} /></label>
      <label className="field compact"><span className="muted small">Акцентный цвет</span><input type="color" value={pack.branding.accent_color} onChange={(event) => updateBrand("accent_color", event.target.value)} /></label>
      <label className="field compact"><span className="muted small">Поддержка (только HTTPS)</span><input value={pack.branding.support_url} maxLength={500} placeholder="https://…" onChange={(event) => updateBrand("support_url", event.target.value)} /></label>
      <label className="field compact"><span className="muted small">Название ссылки поддержки</span><input value={pack.branding.support_label} maxLength={80} onChange={(event) => updateBrand("support_label", event.target.value)} /></label>
    </div>
    {pack.branding.logo_url && <button className="ghost" type="button" onClick={() => updateBrand("logo_url", "")}>Скрыть логотип</button>}
    <div className="setting-title" style={{ marginTop: 18 }}>Правовые документы (ToS / Приватность)</div>
    <p className="muted small">
      Текст показывается на экране подключения, в регистрации, гостевым участникам звонка и в разделе «О сервере».
      Редакция {legal.version || "—"} увеличивается автоматически при изменении текста; уже созданные аккаунты увидят плашку принятия.
    </p>
    <div className="invite-create">
      <label className="field compact"><span className="muted small">Условия использования (Markdown)</span><textarea value={legal.terms_markdown} maxLength={32768} rows={6} onChange={(event) => updateLegal("terms_markdown", event.target.value)} /></label>
      <label className="field compact"><span className="muted small">Политика конфиденциальности (Markdown)</span><textarea value={legal.privacy_markdown} maxLength={32768} rows={6} onChange={(event) => updateLegal("privacy_markdown", event.target.value)} /></label>
      <label className="field compact"><span className="muted small">Контакт для жалоб и запросов</span><input value={legal.contact} maxLength={256} placeholder="например, abuse@example.org" onChange={(event) => updateLegal("contact", event.target.value)} /></label>
      <label className="node-trust"><input type="checkbox" checked={legal.require_acceptance} onChange={(event) => updateLegal("require_acceptance", event.target.checked)} />Требовать согласие при регистрации</label>
    </div>
    <input ref={fileRef} type="file" accept="image/png,image/jpeg,image/webp" hidden onChange={(event) => { void uploadLogo(event.target.files?.[0]); event.target.value = ""; }} />
    <input ref={importRef} type="file" accept="application/json,.json" hidden onChange={(event) => { void importPack(event.target.files?.[0]); event.target.value = ""; }} />
    <button className="ghost" type="button" onClick={() => fileRef.current?.click()}>Загрузить логотип</button>
    <div className="invite-create">
      <label className="field compact"><span className="muted small">Регистрация</span><select value={pack.policies.registration_mode} onChange={(event) => setPack((current) => ({ ...current, policies: { ...current.policies, registration_mode: event.target.value as Pack["policies"]["registration_mode"] } }))}><option value="invite_only">По приглашениям</option><option value="open">Открытая</option><option value="closed">Закрыта</option></select></label>
      <label className="field compact"><span className="muted small">Федерация</span><select value={pack.policies.federation_policy} onChange={(event) => setPack((current) => ({ ...current, policies: { ...current.policies, federation_policy: event.target.value as Pack["policies"]["federation_policy"] } }))}><option value="disabled">Отключена</option><option value="allowlist">По списку</option><option value="blocklist">С блок-листом</option><option value="open">Открытая</option></select></label>
      <label className="node-trust"><input type="checkbox" checked={pack.policies.guest_calls_enabled} onChange={(event) => setPack((current) => ({ ...current, policies: { ...current.policies, guest_calls_enabled: event.target.checked } }))} />Гостевые звонки разрешены</label>
      <label className="node-trust"><input type="checkbox" checked={pack.policies.official_news_enabled} onChange={(event) => {
        const { checked } = event.target;
        setPack((current) => ({ ...current, policies: { ...current.policies, official_news_enabled: checked } }));
      }} />Получать официальные новости Связи</label>
      <label className="field compact"><span className="muted small">Макс. загрузка, МиБ</span><input type="number" min="1" max="200" value={pack.policies.max_upload_mb} onChange={(event) => setPack((current) => ({ ...current, policies: { ...current.policies, max_upload_mb: Number(event.target.value) } }))} /></label>
      <label className="field compact"><span className="muted small">Срок хранения медиа, дней (пусто — без срока)</span><input type="number" min="1" max="3650" value={pack.policies.media_retention_days ?? ""} onChange={(event) => setPack((current) => ({ ...current, policies: { ...current.policies, media_retention_days: event.target.value ? Number(event.target.value) : null } }))} /></label>
      <label className="field compact"><span className="muted small">Макс. пользователей (пусто — без лимита)</span><input type="number" min="1" value={pack.policies.max_users ?? ""} onChange={(event) => setPack((current) => ({ ...current, policies: { ...current.policies, max_users: event.target.value ? Number(event.target.value) : null } }))} /></label>
    </div>
    <button type="button" className="primary" disabled={busy} onClick={() => void save()}>{busy ? "Сохранение…" : "Сохранить правила и оформление"}</button>
    <form className="invite-create" onSubmit={(event) => void addRule(event)}>
      <label className="field compact"><span className="muted small">Узел федерации</span><input value={target} maxLength={256} onChange={(event) => setTarget(event.target.value)} placeholder="node-id или адрес узла" /></label>
      <select value={ruleType} onChange={(event) => setRuleType(event.target.value as "allow" | "block")} aria-label="Тип правила"><option value="allow">Разрешить</option><option value="block">Заблокировать</option></select>
      <input value={note} aria-label="Примечание" placeholder="Примечание" maxLength={256} onChange={event => setNote(event.target.value)} />
      <button className="ghost" disabled={busy || !target.trim()}>Добавить правило</button>
    </form>
    <div className="invite-list">{pack.federation_rules.map(rule => <div className="invite-row" key={rule.target}>
      <span>{rule.rule_type === "allow" ? "Разрешён" : "Заблокирован"}: {rule.target} {rule.note}</span>
      <button className="ghost danger-text" type="button" disabled={busy} onClick={() => void removeRule(rule)}>Удалить</button>
    </div>)}</div>
    <div className="node-connect-actions">
      <button className="ghost" type="button" disabled={busy} onClick={() => void exportPack()}>Экспорт профиля узла (.json)</button>
      <button className="ghost" type="button" disabled={busy} onClick={() => importRef.current?.click()}>Импорт профиля</button>
      <button className="ghost" type="button" onClick={() => void readAudit()}>Обновить аудит</button>
    </div>
    <div className="admin-users"><div className="setting-title">Обновления узла</div>
      <p className="muted small">
        При открытии настроек узел проверяет свою ленту релизов.
      </p>
      <button className="ghost" type="button" disabled={updateBusy} onClick={() => void checkNodeUpdate()}>
        {updateBusy ? "Проверяем…" : "Проверить обновления узла"}
      </button>
      {nodeUpdate && (
        <div className="muted small" style={{ marginTop: 8 }}>
          {notice ? <>
            <strong>Доступно обновление сервера v{notice.version}</strong>
            {notice.notes && <p>{notice.notes}</p>}
            {sidecar ? <p>Чтобы обновить локальный узел, обновите приложение «Связь».</p> : (
              <button className="ghost small-btn" type="button" onClick={async () => {
                try {
                  await navigator.clipboard.writeText("sudo svyaz-update");
                  setCopied(true);
                } catch { setUpdateError("Скопируйте команду вручную: sudo svyaz-update"); }
              }}>{copied ? "Команда скопирована" : "Скопировать sudo svyaz-update"}</button>
            )}
          </> : `Узел обновлён: ${nodeUpdate.current_version}.`}
          {nodeUpdate.sha256 ? ` · sha256 ${nodeUpdate.sha256.slice(0, 12)}…` : ""}
          {nodeUpdate.release_url && (
            <button className="ghost small-btn" type="button" onClick={() => void openExternal(nodeUpdate.release_url as string, setUpdateError)}>
              Открыть страницу релиза
            </button>
          )}
        </div>
      )}
      {updateError && <div className="login-error">{updateError}</div>}
    </div>
    <div className="admin-users"><div className="setting-title">Журнал аудита</div>
      {entries.map(entry => <div className="muted small" key={entry.id}>
        {new Date(entry.created_at).toLocaleString()} · {entry.actor_user_id} · {entry.action} · {entry.target}
      </div>)}
      {more && <button className="ghost" onClick={() => void readAudit(entries[entries.length - 1]?.id)}>Показать ещё</button>}
    </div>
  </div>;
}

function UpdateSettings() {
  const [platform, setPlatform] = useState("");
  const [currentVersion, setCurrentVersion] = useState("");
  const [feedUrl, setFeedUrl] = useState(DEFAULT_UPDATE_FEED);
  const [autoCheck, setAutoCheck] = useState(true);
  const [update, setUpdate] = useState<AppUpdateInfo | null>(null);
  const [checked, setChecked] = useState(false);
  const [busy, setBusy] = useState(false);
  const [installing, setInstalling] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);

  useEffect(() => {
    void invoke<string>("current_platform")
      .then(setPlatform)
      .catch(() => setPlatform("windows"));
  }, []);

  useEffect(() => {
    void invoke<string>("app_version")
      .then(setCurrentVersion)
      .catch(() => setCurrentVersion(""));
  }, []);

  useEffect(() => {
    void Promise.all([
      invoke<string | null>("get_setting", { key: "update_feed_url" }),
      invoke<string | null>("get_setting", { key: "auto_update_check" }),
    ])
      .then(([savedFeed, savedAuto]) => {
        if (savedFeed && isSafeUpdateUrl(savedFeed, true)) setFeedUrl(savedFeed);
        // Absent setting keeps the historical behaviour (check on start).
        setAutoCheck(savedAuto !== "0");
      })
      .catch(() => undefined);
  }, []);

  async function setAuto(value: boolean) {
    setAutoCheck(value);
    try {
      await invoke("set_setting", { key: "auto_update_check", value: value ? "1" : "0" });
    } catch (err) {
      diag.error("updates", "set auto_update_check failed", { error: String(err) });
    }
  }

  async function saveFeed(value: string) {
    const trimmed = value.trim();
    if (!isSafeUpdateUrl(trimmed, true)) {
      setError("Лента обновлений должна быть HTTPS-адресом файла latest.json.");
      return;
    }
    setFeedUrl(trimmed);
    setError(null);
    try {
      await invoke("set_setting", { key: "update_feed_url", value: trimmed });
      setNotice("Источник обновлений сохранён.");
    } catch (err) {
      setError(errorMessage(err));
    }
  }

  async function check() {
    setBusy(true);
    setError(null);
    setNotice(null);
    setUpdate(null);
    setChecked(false);
    try {
      if (!isTauri() && feedUrl === DEFAULT_UPDATE_FEED) {
        const response = await fetch(PWA_RELEASE_API, { cache: "no-store", credentials: "omit", redirect: "error" });
        if (!response.ok) throw new Error(`HTTP ${response.status}`);
        const version = currentVersion || (await invoke<string>("app_version"));
        setCurrentVersion(version);
        setUpdate(webReleaseInfo(await response.json(), version));
        setChecked(true);
        return;
      }
      let text: string;
      if (isTauri()) {
        text = await invoke<string>("check_app_update", { feedUrl });
      } else {
        const response = await fetch(feedUrl, { cache: "no-store", headers: { Accept: "application/json" } });
        if (!response.ok) throw new Error(`HTTP ${response.status}`);
        text = await response.text();
      }
      const manifest = parseUpdateManifest(JSON.parse(text), { allowHttp: true });
      if (!manifest) throw new Error("манифест не содержит файлов обновления");
      const version = currentVersion || (await invoke<string>("app_version"));
      if (!currentVersion) setCurrentVersion(version);
      const target = platform === "android" ? "android" : "desktop";
      const info = resolveAppUpdate(manifest, version, target, platform || "windows");
      if (!info) throw new Error("в манифесте нет сборки для этой платформы");
      setUpdate(info);
      setChecked(true);
    } catch (err) {
      diag.error("updates", "check_app_update failed", { error: String(err) });
      setError(
        "Не удалось проверить обновления. Проверьте подключение к интернету и адрес ленты обновлений.",
      );
    } finally {
      setBusy(false);
    }
  }

  async function install() {
    if (!update) return;
    setInstalling(true);
    setError(null);
    setNotice(null);
    try {
      const filename = fileNameFromUrl(update.url);
      const path = await invoke<string>("download_app_update", {
        url: update.url,
        filename,
        sha256: update.sha256 || null,
      });
      await invoke("install_update", { path });
      setNotice("Установщик загружен и запущен. Приложение закроется для обновления.");
    } catch (err) {
      diag.error("updates", "download_app_update failed", { error: String(err) });
      setError(errorMessage(err));
    } finally {
      setInstalling(false);
    }
  }

  const canInstall = update?.available && isTauri() && platform !== "android" && isInstallableAsset(update.url);

  return (
    <div className="card" id="settings-updates">
      <div className="setting-title">О приложении и обновлениях</div>
      <p className="muted small">
        Связь обновляется независимо от узла: приложение читает подписанный манифест
        релизов и проверяет SHA-256 перед установкой. Версия приложения:{" "}
        <strong>{currentVersion || "—"}</strong>
        {platform && <> · платформа: {platform}</>}
      </p>
      <label className="node-trust">
        <input type="checkbox" checked={autoCheck} onChange={(event) => void setAuto(event.target.checked)} />
        Проверять обновления при запуске
      </label>
      <p className="muted small">
        {autoCheck
          ? "Один запрос к ленте релизов при старте; подпись проверяется до предложения обновления."
          : "Фоновых запросов нет — обновления проверяются только вручную."}
      </p>
      <label className="field compact">
        <span className="muted small">Источник релизов (latest.json)</span>
        <input
          value={feedUrl}
          spellCheck={false}
          onChange={(event) => setFeedUrl(event.target.value)}
          onBlur={(event) => void saveFeed(event.target.value)}
        />
      </label>
      <div className="profile-actions">
        <button className="ghost" disabled={busy || !platform} onClick={() => void check()}>
          {busy ? "Проверяем…" : "Проверить обновления"}
        </button>
        <button className="ghost" type="button" onClick={() => void saveFeed(feedUrl)}>
          Сохранить источник
        </button>
      </div>
      {checked && update && !update.available && (
        <div className="muted small">{currentVersionMessage(update.current)}</div>
      )}
      {update?.available && (
        <div className="update-panel">
          <div className="muted small">
            Доступна версия {update.latest} (у вас {update.current || "—"})
            {update.pubDate ? ` · ${new Date(update.pubDate).toLocaleDateString()}` : ""}
            {update.sha256 ? ` · sha256 ${update.sha256.slice(0, 12)}…` : ""}
          </div>
          {update.notes && <p className="muted small">{update.notes}</p>}
          <div className="profile-actions">
            {canInstall && (
              <button className="primary" disabled={installing} onClick={() => void install()}>
                {installing ? "Загружаем…" : "Скачать и установить"}
              </button>
            )}
            <button className="ghost" type="button" onClick={() => void openExternal(update.releasePage, setError)}>
              Открыть страницу релиза
            </button>
            {platform === "android" && (
              <button className="primary" type="button" onClick={() => void openExternal(update.url, setError)}>
                Скачать APK
              </button>
            )}
          </div>
          {platform === "android" && (
            <p className="muted small">
              APK загружается в браузере по HTTPS; перед установкой сверьте SHA-256 с указанным выше.
            </p>
          )}
        </div>
      )}
      {notice && <div className="muted small">{notice}</div>}
      {error && <div className="login-error">{error}</div>}
    </div>
  );
}

export default function SettingsScreen({
  stats,
  limits,
  me,
  node,
  onChangeNode,
  theme,
  notifySound,
  notifyShowText,
  desktopToastEnabled,
  onTheme,
  onNotify,
  onNotifyShowText,
  onDesktopToast,
  onAvatarUpload,
  onAvatarDelete,
  onSaveProfile,
  onPerkUpdate,
  onReadReceipts,
  onLogout,
  onBlockedChanged,
  onLimit,
  onClear,
  onClearFiltered,
  onBack,
}: {
  stats: StorageStats | null;
  limits: number[];
  me: UserDto | null;
  node: PinnedNode | null;
  onChangeNode: () => void;
  theme: Theme;
  notifySound: boolean;
  notifyShowText: boolean;
  desktopToastEnabled: boolean;
  onTheme: (theme: Theme) => void;
  onNotify: (enabled: boolean) => void;
  onNotifyShowText: (enabled: boolean) => void;
  onDesktopToast: (enabled: boolean) => void;
  onAvatarUpload: (file: File) => void;
  onAvatarDelete: () => void;
  onSaveProfile: (displayName: string, bio: string) => Promise<void>;
  onPerkUpdate: (user: UserDto) => void;
  onReadReceipts: (enabled: boolean) => void;
  onLogout: () => Promise<void>;
  onBlockedChanged: () => void;
  onLimit: (bytes: number) => Promise<void>;
  onClear: () => Promise<void>;
  onClearFiltered: (
    chatId: string | null,
    types: string[],
    includeProtected: boolean,
  ) => Promise<void>;
  onBack: () => void;
}) {
  const limit = stats?.limit_bytes ?? 1;
  const avatarInputRef = useRef<HTMLInputElement | null>(null);
  const bodyRef = useRef<HTMLDivElement | null>(null);
  const [displayNameDraft, setDisplayNameDraft] = useState(me?.display_name ?? "");
  const [bioDraft, setBioDraft] = useState(me?.bio ?? "");
  const [profileBusy, setProfileBusy] = useState(false);
  const [platform, setPlatform] = useState<string>("");
  const [notifyStatus, setNotifyStatus] = useState<NotificationStatus | null>(null);
  const [mediaPerms, setMediaPerms] = useState<AndroidPermissionsStatus | null>(null);
  const [backgroundEnabled, setBackgroundEnabled] = useState(true);
  const [closeToTray, setCloseToTray] = useState(true);
  const [coldTray, setColdTray] = useState(true);
  const [autostart, setAutostart] = useState(false);
  const [autostartBusy, setAutostartBusy] = useState(false);
  const [notifyError, setNotifyError] = useState<string | null>(null);
  const [webPush, setWebPush] = useState<WebPushState | null>(null);
  const [webPushBusy, setWebPushBusy] = useState(false);
  const [webPushError, setWebPushError] = useState<string | null>(null);
  const [webPushDiag, setWebPushDiag] = useState<{
    supported: boolean;
    standalone: boolean;
    permission: string;
    subscribed: boolean;
    serverEnabled: boolean | null;
  } | null>(null);
  const [testInfo, setTestInfo] = useState<string | null>(null);
  // The cache limit is persisted asynchronously (`set_cache_limit` → stats), so
  // a controlled slider bound straight to `stats.limit_bytes` snaps back to the
  // previous option between the drag event and the round trip. Keep the option
  // the user is on while dragging and let the confirmed value take over after.
  const [limitDraft, setLimitDraft] = useState<number | null>(null);
  const limitDragging = useRef(false);

  useEffect(() => {
    setDisplayNameDraft(me?.display_name ?? "");
    setBioDraft(me?.bio ?? "");
  }, [me?.display_name, me?.bio]);

  // The screen is remounted on every visit, but Safari keeps the previous scroll
  // offset on a recycled layer; starting at the very top keeps the profile card
  // in view and matches the header being pinned above the cards.
  useEffect(() => {
    if (bodyRef.current) bodyRef.current.scrollTop = 0;
  }, []);

  const refreshNotifyStatus = useCallback(async () => {
    setNotifyStatus(await getNotificationStatus().catch(() => null));
    setMediaPerms(await readAndroidMediaPermissions());
  }, []);

  useEffect(() => {
    void invoke<string>("current_platform")
      .then((value) => {
        setPlatform(value);
        if (value === "web") {
          void invoke<WebPushState>("web_push_state")
            .then(setWebPush)
            .catch(() => undefined);
          void refreshWebPushDiag();
        }
      })
      .catch(() => undefined);
    void refreshNotifyStatus();
    void invoke<string | null>("get_setting", { key: "background_service_enabled" })
      .then((value) => setBackgroundEnabled(value !== "0"))
      .catch(() => undefined);
    void invoke<string | null>("get_setting", { key: "close_to_tray" })
      .then((value) => setCloseToTray(value !== "0"))
      .catch(() => undefined);
    void invoke<string | null>("get_setting", { key: "cold_tray" })
      .then((value) => setColdTray(value !== "0"))
      .catch(() => undefined);
    // The switch always reflects the real `HKCU\...\Run` state, so a value
    // written by the installer or removed by hand shows up on every open.
    void invoke<boolean>("get_autostart_enabled")
      .then(setAutostart)
      .catch(() => undefined);
    const onFocus = () => void refreshNotifyStatus();
    window.addEventListener("focus", onFocus);
    window.addEventListener("svyaz-node-android-resume", onFocus);
    document.addEventListener("visibilitychange", onFocus);
    return () => {
      window.removeEventListener("focus", onFocus);
      window.removeEventListener("svyaz-node-android-resume", onFocus);
      document.removeEventListener("visibilitychange", onFocus);
    };
  }, [refreshNotifyStatus]);

  async function enableNotifications() {
    setNotifyError(null);
    try {
      const status = await requestNotificationPermission();
      if (status === "denied") openSystemNotificationSettings();
      await refreshNotifyStatus();
      if (status === "granted" && isNativeAndroid()) setBackgroundServiceEnabled(true);
    } catch (err) {
      setNotifyError(errorMessage(err));
    }
  }

  async function refreshWebPushDiag() {
    setWebPushDiag(await invoke<NonNullable<typeof webPushDiag>>("web_push_diagnostics").catch(() => null));
  }

  async function sendTestNotification() {
    setTestInfo(null);
    setNotifyError(null);
    try {
      if (platform === "web") {
        await invoke("web_push_resync").catch(() => undefined);
        await invoke("web_push_test");
        await refreshWebPushDiag();
      } else if (!showNativeTestNotification()) {
        await invoke("notify", { title: "Связь", body: "Тестовое уведомление: всё работает" });
      }
      setTestInfo("Тестовое уведомление отправлено. Если вы его не видите — проверьте настройки системы.");
    } catch (err) {
      setNotifyError(errorMessage(err));
    }
  }

  async function toggleWebPush() {
    setWebPushBusy(true);
    setWebPushError(null);
    try {
      const next = await invoke<WebPushState>(
        webPush?.status === "subscribed" ? "disable_web_push" : "enable_web_push",
      );
      setWebPush(next);
      void refreshWebPushDiag();
    } catch (err) {
      setWebPushError(errorMessage(err));
    } finally {
      setWebPushBusy(false);
    }
  }

  async function toggleAutostart(next: boolean) {
    setNotifyError(null);
    setAutostartBusy(true);
    try {
      // The command returns the state the registry actually holds, not the
      // requested one, so a failed delete can never leave the switch “on”.
      const effective = await invoke<boolean>("set_autostart_enabled", { enabled: next });
      setAutostart(effective);
    } catch (err) {
      setNotifyError(`Не удалось изменить автозапуск: ${errorMessage(err)}`);
    } finally {
      setAutostartBusy(false);
    }
  }

  const index = useMemo(() => {
    if (!limits.length) return 0;
    let best = 0;
    let bestDelta = Number.MAX_SAFE_INTEGER;
    limits.forEach((value, i) => {
      const delta = Math.abs(value - limit);
      if (delta < bestDelta) {
        best = i;
        bestDelta = delta;
      }
    });
    return best;
  }, [limits, limit]);

  // A confirmed option (or any external change) clears the draft once the
  // pointer is released; while dragging the draft always wins.
  useEffect(() => {
    if (!limitDragging.current) setLimitDraft(null);
  }, [index]);

  const sliderMax = Math.max(0, limits.length - 1);
  const sliderIndex = Math.min(Math.max(limitDraft ?? index, 0), sliderMax);
  // Recomputed on every render from the option the thumb is actually on.
  const sliderPct =
    sliderMax > 0 ? ((sliderIndex - 0) / (sliderMax - 0)) * 100 : 0;

  return (
    <div className="settings">
      <header className="settings-head">
        <button
          type="button"
          className="settings-back"
          onClick={onBack}
          aria-label="Вернуться к чатам"
        >
          <ChevronLeftIcon size={20} />
          <span>К чатам</span>
        </button>
        <h2 className="settings-title">Настройки</h2>
      </header>

      <div className="settings-body" ref={bodyRef}>
        <div className="card profile-card">
        <Avatar
          className="profile-avatar-large"
          user={me}
          avatarId={me?.avatar_id}
          hash={me?.avatar_hash}
          name={me?.username ?? "Профиль"}
        />
        <div className="profile-card-body">
          <div className="setting-title">{me?.display_name || me?.username || "Профиль"}<PerkBadge user={me} /></div>
          <p className="muted small">
            Фото сжимается на этом устройстве до 256×256 JPEG и только потом отправляется.
          </p>
          <div className="profile-actions">
            <button className="ghost" onClick={() => avatarInputRef.current?.click()}>
              Загрузить фото
            </button>
            {(me?.avatar_id || me?.avatar_hash) && (
              <button className="ghost" onClick={onAvatarDelete}>
                Удалить
              </button>
            )}
            <input
              ref={avatarInputRef}
              type="file"
              accept="image/*"
              hidden
              onChange={(event) => {
                const file = event.target.files?.[0];
                if (file) onAvatarUpload(file);
                event.target.value = "";
              }}
            />
          </div>
          <form
            className="profile-edit"
            onSubmit={async (event) => {
              event.preventDefault();
              if (profileBusy) return;
              setProfileBusy(true);
              try {
                await onSaveProfile(displayNameDraft.trim(), bioDraft.trim());
              } finally {
                setProfileBusy(false);
              }
            }}
          >
            <label>
              <span className="muted small">Имя</span>
              <input
                value={displayNameDraft}
                maxLength={64}
                placeholder="Отображаемое имя"
                onChange={(event) => setDisplayNameDraft(event.target.value)}
              />
            </label>
            <label>
              <span className="muted small">О себе</span>
              <textarea
                value={bioDraft}
                maxLength={300}
                rows={3}
                placeholder="Немного о себе (до 300 символов)"
                onChange={(event) => setBioDraft(event.target.value)}
              />
            </label>
            <div className="profile-edit-actions">
              <span className="muted small">{bioDraft.length}/300</span>
              <button
                type="submit"
                className="ghost small-btn"
                disabled={
                  profileBusy ||
                  !displayNameDraft.trim() ||
                  (displayNameDraft.trim() === (me?.display_name ?? "") &&
                    bioDraft.trim() === (me?.bio ?? ""))
                }
              >
                Сохранить профиль
              </button>
            </div>
          </form>
        </div>
      </div>

      <TransportSettingsCard />

      <h3 className="section-title">О сервере</h3>
      <div className="card node-settings-card">
        <div className="node-card-head">
          <div>
            <div className="setting-title">{node?.nodeName || "Узел Связь"}</div>
            <div className="muted small">{node?.url || "адрес не сохранён"}</div>
          </div>
          <span
            className={
              node?.registrationMode === "open" ? "node-badge open" : "node-badge"
            }
          >
            {node?.registrationMode === "open"
              ? "Открытая регистрация"
              : node?.registrationMode === "closed" ? "Регистрация закрыта" : "По приглашениям"}
          </span>
        </div>
        <div className="node-fingerprint-row">
          <span className="muted small">Отпечаток ключа</span>
          <span className="node-fingerprint">{node?.fingerprint || "—"}</span>
        </div>
        <p className="muted small">
          Ключ узла проверяется при каждом подключении. Смена ключа потребует
          подтверждения, а вход на другой узел завершит текущую сессию.
        </p>
        <div className="node-connect-actions">
          <button type="button" className="ghost" onClick={onChangeNode}>
            Сменить узел
          </button>
        </div>
        <NodePackSummary base={node?.url} branding={node?.branding} policies={node?.policies} legal={node?.legal} />
      </div>

      <LocalServerPanel isAdmin={Boolean(me?.is_server_admin)} />

      <h3 className="section-title">Внешний вид и уведомления</h3>
      <div className="card">
        <div className="settings-row">
          <div>
            <div className="setting-title">Тема оформления</div>
            <div className="muted small">
              <Icon name="moon" size={13} /> Тёмная или <Icon name="sun" size={13} /> светлая.
            </div>
          </div>
          <div className="segmented" role="group" aria-label="Тема">
            <button
              type="button"
              className={theme === "dark" ? "active" : ""}
              onClick={() => onTheme("dark")}
            >
              <Icon name="moon" size={14} /> Тёмная
            </button>
            <button
              type="button"
              className={theme === "light" ? "active" : ""}
              onClick={() => onTheme("light")}
            >
              <Icon name="sun" size={14} /> Светлая
            </button>
          </div>
        </div>

        <div className="settings-row">
          <div>
            <div className="setting-title">Звук уведомлений</div>
            <div className="muted small">Мягкий сигнал для входящих в неактивном чате.</div>
          </div>
          <button
            type="button"
            role="switch"
            aria-checked={notifySound}
            className={`switch ${notifySound ? "on" : ""}`}
            onClick={() => onNotify(!notifySound)}
          >
            <span className="switch-knob" />
          </button>
        </div>

        <div className="settings-row">
          <div>
            <div className="setting-title">Текст в уведомлениях</div>
            <div className="muted small">
              По умолчанию на компьютере видно имя чата и текст сообщения; на телефоне
              — только «Новое сообщение». Выключите, чтобы скрыть текст.
            </div>
          </div>
          <button
            type="button"
            role="switch"
            aria-checked={notifyShowText}
            className={`switch ${notifyShowText ? "on" : ""}`}
            onClick={() => onNotifyShowText(!notifyShowText)}
          >
            <span className="switch-knob" />
          </button>
        </div>

        <div className="settings-row">
          <div>
            <div className="setting-title">Отчёты о прочтении</div>
            <div className="muted small">
              Собеседники видят «✓✓», когда вы прочитали сообщение. Если выключить,
              ваши отметки перестанут отправляться, но чужие вы всё равно увидите.
            </div>
          </div>
          <button
            type="button"
            role="switch"
            aria-checked={me?.read_receipts_enabled ?? true}
            className={`switch ${me?.read_receipts_enabled ?? true ? "on" : ""}`}
            onClick={() => onReadReceipts(!(me?.read_receipts_enabled ?? true))}
          >
            <span className="switch-knob" />
          </button>
        </div>
      </div>

      <h3 className="section-title">Приватность</h3>
      <DirectoryPrivacyCard />

      <h3 className="section-title">Уведомления</h3>
      <div className="card">
        <div className="settings-row">
          <div>
            <div className="setting-title">Системные уведомления</div>
            <div className="muted small">
              {notifyStatus?.permission === "granted"
                ? "Уведомления включены"
                : notifyStatus
                  ? "Уведомления отключены в системе"
                  : "Проверяем…"}
            </div>
          </div>
          {notifyStatus?.permission === "prompt" ? (
            <button
              type="button"
              className="primary small-btn"
              onClick={() => void enableNotifications()}
            >
              Включить
            </button>
          ) : (
            <button
              type="button"
              className="ghost small-btn"
              onClick={openSystemNotificationSettings}
            >
              Открыть настройки системы
            </button>
          )}
        </div>

        {platform === "web" && (
          <div className="settings-row">
            <div>
              <div className="setting-title">Push-уведомления в браузере</div>
              <div className="muted small">
                {webPush?.status === "subscribed"
                  ? "Приходят, даже когда вкладка закрыта."
                  : webPush?.iosNeedsInstall
                    ? "На iPhone: «Поделиться» → «На экран «Домой»», затем включите здесь."
                    : webPush?.status === "denied"
                      ? "Уведомления запрещены в настройках браузера."
                      : webPush?.status === "unsupported"
                        ? "Браузер не поддерживает push-уведомления."
                        : "Сообщения и звонки, когда приложение закрыто."}
              </div>
            </div>
            <button
              type="button"
              className={
                webPush?.status === "subscribed" ? "ghost small-btn" : "primary small-btn"
              }
              disabled={
                webPushBusy ||
                webPush?.status === "unsupported" ||
                webPush?.status === "denied" ||
                webPush?.iosNeedsInstall === true
              }
              onClick={() => void toggleWebPush()}
            >
              {webPushBusy
                ? "…"
                : webPush?.status === "subscribed"
                  ? "Отключить"
                  : "Включить"}
            </button>
          </div>
        )}

        {webPushError && <div className="login-error">{webPushError}</div>}

        {platform === "web" && webPushDiag && (
          <div className="settings-row">
            <div className="muted small">
              Разрешение: {webPushDiag.permission === "granted" ? "выдано" : webPushDiag.permission === "denied" ? "запрещено" : "не выдано"}
              {" · "}
              Подписка: {webPushDiag.subscribed ? "есть" : "нет"}
              {" · "}
              Сервер: {webPushDiag.serverEnabled === null ? "нет ответа" : webPushDiag.serverEnabled ? "push включён" : "push не настроен"}
              {" · "}
              {webPushDiag.standalone ? "установленное приложение" : "вкладка браузера"}
            </div>
          </div>
        )}

        {(platform === "web" || platform === "android") && (
          <div className="settings-row">
            <div>
              <div className="setting-title">Проверка уведомлений</div>
              <div className="muted small">
                {testInfo ?? "Покажет тестовое уведомление на этом устройстве."}
              </div>
            </div>
            <button
              type="button"
              className="ghost small-btn"
              onClick={() => void sendTestNotification()}
            >
              Отправить тестовое уведомление
            </button>
          </div>
        )}

        {platform === "android" && (
          <>
            <div className="settings-row">
              <div>
                <div className="setting-title">Звонки на весь экран поверх блокировки</div>
                <div className="muted small">
                  {notifyStatus?.fullScreenIntent !== false
                    ? "Разрешено: входящий звонок откроется на весь экран."
                    : "Не разрешено: звонок придёт только уведомлением в шторке."}
                </div>
              </div>
              {notifyStatus?.fullScreenIntent === false && (
                <button
                  type="button"
                  className="primary small-btn"
                  onClick={openFullScreenIntentSettings}
                >
                  Разрешить
                </button>
              )}
            </div>
            <div className="settings-row">
              <div>
                <div className="setting-title">Работа в фоне (батарея)</div>
                <div className="muted small">
                  {notifyStatus?.batteryUnrestricted
                    ? "Система не ограничивает работу приложения."
                    : "Система может останавливать приложение, чтобы экономить заряд."}
                </div>
              </div>
              {!notifyStatus?.batteryUnrestricted && (
                <button
                  type="button"
                  className="primary small-btn"
                  onClick={requestIgnoreBatteryOptimizations}
                >
                  Разрешить в фоне
                </button>
              )}
            </div>
            <div className="settings-row">
              <div>
                <div className="setting-title">Микрофон и камера</div>
                <div className="muted small">
                  {mediaPerms === null || (mediaPerms.microphone && mediaPerms.camera)
                    ? "Разрешено: голосовые, кружки и звонки работают."
                    : "Не разрешено: звонки и запись голосовых не заработают."}
                </div>
              </div>
              {mediaPerms && !(mediaPerms.microphone && mediaPerms.camera) && (
                <button
                  type="button"
                  className="primary small-btn"
                  onClick={() =>
                    void requestAndroidRuntimePermissions().then((next) => {
                      setMediaPerms(next);
                      if (!(next.microphone && next.camera)) openAppSettings();
                      void refreshNotifyStatus();
                    })
                  }
                >
                  Разрешить
                </button>
              )}
            </div>
            <div className="settings-row">
              <div>
                <div className="setting-title">Держать связь в фоне</div>
                <div className="muted small">
                  Тихая строка в шторке: сообщения и звонки приходят, пока приложение
                  свёрнуто.
                </div>
              </div>
              <button
                type="button"
                role="switch"
                aria-checked={backgroundEnabled}
                className={`switch ${backgroundEnabled ? "on" : ""}`}
                onClick={() => {
                  const next = !backgroundEnabled;
                  setBackgroundEnabled(next);
                  setBackgroundServiceEnabled(next);
                  void invoke("set_setting", {
                    key: "background_service_enabled",
                    value: next ? "1" : "0",
                  }).catch(() => undefined);
                }}
              >
                <span className="switch-knob" />
              </button>
            </div>
          </>
        )}

        {isWindowsDesktop(platform) && (
          <>
            <div className="settings-row">
              <div>
                <div className="setting-title">Всплывающие уведомления в углу экрана</div>
                <div className="muted small">
                  Карточки в правом нижнем углу поверх других окон: клик открывает диалог,
                  крестик — только закрывает карточку.
                </div>
              </div>
              <button
                type="button"
                role="switch"
                aria-checked={desktopToastEnabled}
                className={`switch ${desktopToastEnabled ? "on" : ""}`}
                onClick={() => onDesktopToast(!desktopToastEnabled)}
              >
                <span className="switch-knob" />
              </button>
            </div>
            <div className="settings-row">
              <div>
                <div className="setting-title">Сворачивать в трей при закрытии окна</div>
                <div className="muted small">
                  Приложение продолжает работать и получать сообщения без окна.
                </div>
              </div>
              <button
                type="button"
                role="switch"
                aria-checked={closeToTray}
                className={`switch ${closeToTray ? "on" : ""}`}
                onClick={() => {
                  const next = !closeToTray;
                  setCloseToTray(next);
                  void invoke("set_setting", {
                    key: "close_to_tray",
                    value: next ? "1" : "0",
                  }).catch(() => undefined);
                }}
              >
                <span className="switch-knob" />
              </button>
            </div>
            <div className="settings-row">
              <div>
                <div className="setting-title">Холодный трей (экономия ОЗУ)</div>
                <div className="muted small">
                  Выгружать интерфейс при закрытии окна, оставляя в фоне только лёгкое
                  ядро для сообщений и звонков.
                </div>
              </div>
              <button
                type="button"
                role="switch"
                aria-checked={coldTray}
                className={`switch ${coldTray ? "on" : ""}`}
                onClick={() => {
                  const next = !coldTray;
                  setColdTray(next);
                  void invoke("set_setting", {
                    key: "cold_tray",
                    value: next ? "1" : "0",
                  }).catch(() => undefined);
                }}
              >
                <span className="switch-knob" />
              </button>
            </div>
            <div className="settings-row">
              <div>
                <div className="setting-title">Запускать при старте Windows</div>
                <div className="muted small">
                  Тихо открывать в трее при включении компьютера.
                </div>
              </div>
              <button
                type="button"
                role="switch"
                aria-checked={autostart}
                aria-busy={autostartBusy}
                disabled={autostartBusy}
                className={`switch ${autostart ? "on" : ""}`}
                onClick={() => void toggleAutostart(!autostart)}
              >
                <span className="switch-knob" />
              </button>
            </div>
          </>
        )}

        {notifyError && <div className="login-error">{notifyError}</div>}
      </div>

      <h3 className="section-title">Хранилище и кэш</h3>
      <StorageSettings
        stats={stats}
        onClearFiltered={onClearFiltered}
        onClearAll={onClear}
      />
      <div className="card">
        <div className="slider-head">
          <span>Максимальный объём кэша</span>
          <strong>{formatBytes(limits[sliderIndex] ?? limit)}</strong>
        </div>
        <input
          className="slider"
          type="range"
          min={0}
          max={sliderMax}
          step={1}
          value={sliderIndex}
          style={{ "--range-pct": `${sliderPct}%` } as CSSProperties}
          onPointerDown={() => {
            limitDragging.current = true;
          }}
          onPointerUp={() => {
            limitDragging.current = false;
          }}
          onPointerCancel={() => {
            limitDragging.current = false;
          }}
          onBlur={() => {
            limitDragging.current = false;
          }}
          onChange={(event) => {
            const next = Number(event.target.value);
            setLimitDraft(next);
            const bytes = limits[next];
            if (bytes) void onLimit(bytes);
          }}
        />
        <div className="slider-stops">
          {limits.map((value) => (
            <span key={value} className="small muted">
              {formatBytes(value).replace(".0 ", " ")}
            </span>
          ))}
        </div>
        <p className="muted small">
          При уменьшении лимита самые старые файлы удаляются сразу. Сообщения остаются с
          заглушкой.
        </p>
      </div>

      <h3 className="section-title">Звонки</h3>
      <div className="card">
        <div className="setting-title call-card-title">
          <span className="icon-badge kind-call">
            <Icon name="headphones" size={16} />
          </span>
          Защищённый звонок
        </div>
        <p className="muted small">
          Аудио и видео идут напрямую между устройствами и защищены шифрованием. Сервер
          только помогает установить соединение.
        </p>
      </div>

      <AudioSettingsCard />

      <h3 className="section-title">Безопасность</h3>
      <div className="card">
        <div className="setting-title call-card-title">
          <span className="icon-badge kind-photo">
            <Icon name="shield" size={16} />
          </span>
          Фото очищаются до отправки
        </div>
        <p className="muted small">
          Перед шифрованием «Связь» удаляет из фотографий EXIF, GPS-координаты, модель
          камеры и прочие метаданные, а слишком большие снимки уменьшает. Всё происходит
          на этом устройстве — сервер получает только уже очищенное изображение.
        </p>
      </div>
      <PasswordAndDevices onLogout={onLogout} />
      <SecuritySettings onChangeNode={onChangeNode} />
      <PinAndBlocked onBlockedChanged={onBlockedChanged} />

      <div className="settings-brand">
        <BrandLogo size={44} />
        <div>
          <strong>Связь</strong>
          <span className="muted small">Простой и безопасный мессенджер</span>
        </div>
      </div>

      <SupportProjectCard />
      <BoostyPerksCard />
      {me && <PerkSettings key={me.id} me={me} onUpdate={onPerkUpdate} />}

      <h3 className="section-title">Обновление приложения</h3>
      <UpdateSettings />

      <h3 className="section-title">Поддержка</h3>
      <FeedbackCard />
      <DiagnosticsPanel />

      {me?.is_server_admin && (
        <>
          <h3 className="section-title">Приглашения и доступ</h3>
          <DirectoryNodeCard />
          <AdminNodePack platform={platform} role={me.is_server_admin ? "admin" : "user"} />
          <MediaStorageCard />
          <BridgeSettings />
          <AdminAccess meId={me?.id ?? null} />
          <AdminFeedback />
        </>
      )}
      </div>
    </div>
  );
}
