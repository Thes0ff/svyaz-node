import { locale } from "../i18n.ts";
import LanguageSelect from "./LanguageSelect";
import { t as tr } from "../i18n.ts";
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
  SecurityStatus,
  SessionInfo,
  StoragePruneResult,
  StorageStats,
  Theme,
  UserDto,
} from "../types";
import type { PushState as WebPushState } from "../web/push";
import StorageSettings from "./StorageSettings";
import TransportSettingsCard, { HomeNodeSettings } from "./TransportSettings";
import AudioSettingsCard from "./AudioSettingsCard";
import { AdminFeedback, DiagnosticsPanel, FeedbackCard } from "./SupportSettings";
import DeveloperInbox from "./DeveloperInbox";
import { readerDesktop } from "../developerInbox";
import { BoostyPerksCard } from "./SupportProject";
import PerkSettings from "./PerkSettings";
import PerkBadge from "./PerkBadge";
import LocalServerPanel from "./LocalServerPanel";
import NodePackSummary from "./NodePackSummary";
import BridgeSettings from "./BridgeSettings";
import SecuritySettings from "./SecuritySettings";
import Avatar from "./Avatar";
import { profileName } from "../chatAvatar";
import { categories, parameters, settingsResults, type Destination } from "../settingsNavigation";
import "../settings.css";
import "../adminSettings.css";
import "../deviceSettings.css";
import Icon from "./Icon";
import { currentVersionMessage } from "../updateCheck";
import { UpdatePanel } from "./UpdateModal";
import {
  DEFAULT_UPDATE_FEED,
  DEFAULT_RELEASES_PAGE,
  PWA_RELEASE_API,
  webReleaseInfo,
  fetchWebManifest,
  desktopRelease,
  isSafeUpdateUrl,
  parseUpdateManifest,
  resolveAppUpdate,
  serverUpdateForAdmin,
  type AppUpdateInfo,
} from "../updateFeed";
import { openExternal } from "../links";
import { canRunLocalServer, localServerStatus } from "../localServer";
import { isWindowsDesktop } from "../windowsDesktop";
import type { PinnedNode, SetupLink } from "../nodeSetup";
import SshDeploy from "./SshDeploy";
import {
  DEFAULT_BRANDING,
  DEFAULT_LEGAL,
  MAX_UPLOAD_MIB,
  PACK_PRESETS,
  applyPackPreset,
  normalizePack,
  presetRequiresLegal,
  type LegalDocs,
  type Pack,
  type FederationRule,
} from "../pack";
import { stage5 } from "../stage5";
import { PermissionPanel, IncomingWarning } from "./PermissionPanel";
import { hintIncoming, reportPermissionError, requestAccess, watchForeground } from "../permissions.ts";
import UnifiedPushSettings from "./UnifiedPushSettings";

function formatDate(ms: number | null | undefined): string {
  if (!ms) return "—";
  return new Date(ms).toLocaleString(locale(), {
    day: "2-digit",
    month: "2-digit",
    year: "numeric",
    hour: "2-digit",
    minute: "2-digit",
  });
}

function PasswordAndDevices({ page }: { page: string }) {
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
      setPasswordError(tr("ForgotPasswordModal480"));
      return;
    }
    if (newPassword !== confirmNewPassword) {
      setPasswordError(tr("SettingsScreen1048"));
      return;
    }
    setPasswordBusy(true);
    try {
      await invoke("change_password", {
        currentPassword,
        newPassword,
        revokeOtherSessions: revokeOthers,
      });
      setPasswordMessage(revokeOthers ? tr("SettingsScreen1049") : tr("SettingsScreen1050"));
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

  if (page === "password")
    return (
      <div className="card">
        <form className="security-form" onSubmit={submitPassword}>
          <label className="field">
            <span className="muted small">{tr("SecuritySettings923")}</span>
            <input
              type="password"
              value={currentPassword}
              onChange={(event) => setCurrentPassword(event.target.value)}
              autoComplete="current-password"
            />
          </label>
          <label className="field">
            <span className="muted small">{tr("ForgotPasswordModal493")}</span>
            <input
              type="password"
              value={newPassword}
              onChange={(event) => setNewPassword(event.target.value)}
              placeholder={tr("ForgotPasswordModal494")}
              autoComplete="new-password"
            />
          </label>
          <label className="field">
            <span className="muted small">{tr("ForgotPasswordModal495")}</span>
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
            <span>{tr("SettingsScreen1051")}</span>
          </label>
          <button type="submit" className="primary" disabled={passwordBusy}>
            {passwordBusy ? tr("SettingsScreen1052") : tr("SettingsScreen1053")}
          </button>
          {passwordError && <div className="login-error">{passwordError}</div>}
          {passwordMessage && <div className="muted small">{passwordMessage}</div>}
        </form>
      </div>
    );

  const ordered = [...sessions].sort((a, b) => Number(b.is_current) - Number(a.is_current));
  return (
    <div className="card">
      <p className="muted small">
        {tr("SettingsScreen1054")}
      </p>
      {sessionsError && <div className="login-error">{sessionsError}</div>}
      <div className="session-list">
        {ordered.map((session) => (
          <div className="session-row" key={session.id}>
            <div className="session-main">
              <div className="session-name">
                {session.device_name || tr("SettingsScreen1055")}
                {session.is_current && <span className="session-badge">{tr("SettingsScreen1056")}</span>}
                {session.has_e2e_key === false && (
                  <span
                    className="session-badge session-badge-warn"
                    title={tr("SettingsScreen1057")}
                  >
                    {tr("SettingsScreen1058")}
                  </span>
                )}
              </div>
              <div className="muted small">
                {tr("SettingsScreen1059")} {formatDate(session.created_at)}
                {session.last_used_at ? tr("SettingsScreen1060", { v0: formatDate(session.last_used_at) }) : ""}
              </div>
            </div>
            {!session.is_current && (
              <button
                type="button"
                className="ghost"
                disabled={sessionsBusy}
                onClick={() => void revokeSession(session)}
              >
                {tr("SettingsScreen1061")}
              </button>
            )}
          </div>
        ))}
        {!sessions.length && !sessionsError && (
          <div className="muted small">{sessionsBusy ? tr("ChannelComments234") : tr("SettingsScreen1062")}</div>
        )}
      </div>
    </div>
  );
}

function PinAndBlocked({ page, onBlockedChanged }: { page: string; onBlockedChanged: () => void }) {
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
    if (page === "blocked") void loadBlocked();
    else
      void invoke<boolean>("pin_status")
        .then(setPinEnabled)
        .catch(() => undefined);
  }, [page]);

  async function enablePin(event: React.FormEvent) {
    event.preventDefault();
    setPinError(null);
    setPinMessage(null);
    if (!/^\d{4,8}$/.test(pin)) {
      setPinError(tr("SettingsScreen1063"));
      return;
    }
    if (pin !== pinConfirm) {
      setPinError(tr("SettingsScreen1064"));
      return;
    }
    setPinBusy(true);
    try {
      await invoke("set_pin", { pin });
      setPinEnabled(true);
      setPin("");
      setPinConfirm("");
      setPinMessage(tr("SettingsScreen1065"));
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
        setPinError(tr("PinLockOverlay905"));
        return;
      }
      setPinEnabled(false);
      setPinCurrent("");
      setPinMessage(tr("SettingsScreen1066"));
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

  if (page === "pin")
    return (
      <div className="card">
        <p className="muted small">
          {tr("SettingsScreen1067")}
        </p>
        {pinEnabled ? (
          <div className="security-form">
            <label className="field">
              <span className="muted small">{tr("SettingsScreen1068")}</span>
              <input
                type="password"
                inputMode="numeric"
                maxLength={8}
                value={pinCurrent}
                onChange={(event) => setPinCurrent(event.target.value.replace(/\D/g, "").slice(0, 8))}
              />
            </label>
            <button
              className="danger"
              disabled={pinBusy || pinCurrent.length < 4}
              onClick={() => void disablePin()}
            >
              {tr("SettingsScreen1069")}
            </button>
          </div>
        ) : (
          <form className="security-form" onSubmit={enablePin}>
            <label className="field">
              <span className="muted small">{tr("SettingsScreen1070")}</span>
              <input
                type="password"
                inputMode="numeric"
                maxLength={8}
                value={pin}
                onChange={(event) => setPin(event.target.value.replace(/\D/g, "").slice(0, 8))}
              />
            </label>
            <label className="field">
              <span className="muted small">{tr("SettingsScreen1071")}</span>
              <input
                type="password"
                inputMode="numeric"
                maxLength={8}
                value={pinConfirm}
                onChange={(event) => setPinConfirm(event.target.value.replace(/\D/g, "").slice(0, 8))}
              />
            </label>
            <button type="submit" className="primary" disabled={pinBusy}>
              {pinBusy ? tr("SettingsScreen1052") : tr("SettingsScreen1072")}
            </button>
          </form>
        )}
        {pinError && <div className="login-error">{pinError}</div>}
        {pinMessage && <div className="muted small">{pinMessage}</div>}
      </div>
    );
  return (
    <div className="card">
      <p className="muted small">
        {tr("SettingsScreen1073")}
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
              {tr("chatMenu107")}
            </button>
          </div>
        ))}
        {!blocked.length && <div className="muted small">{tr("SettingsScreen1074")}</div>}
      </div>
    </div>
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
          <div className="setting-title">{tr("SettingsScreen1075")}</div>
          <div className="muted small">
            {tr("SettingsScreen1076")}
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
          <div className="setting-title">{tr("SettingsScreen1077")}</div>
          <div className="muted small">
            {tr("SettingsScreen1078")}
          </div>
        </div>
        <select
          className="privacy-select"
          value={dmPrivacy}
          disabled={busy || !settings}
          onChange={(event) => void save(undefined, event.target.value)}
        >
          <option value="everyone">{tr("SettingsScreen1079")}</option>
          <option value="trusted_nodes">{tr("SettingsScreen1080")}</option>
          <option value="contacts_only">{tr("SettingsScreen1081")}</option>
        </select>
      </div>
      {error && <div className="muted small">{error}</div>}
    </div>
  );
}

function SettingsLinks({
  category,
  open,
  reader = false,
}: {
  category: Destination["category"];
  open: (page: string) => void;
  reader?: boolean;
}) {
  const [statuses, setStatuses] = useState<Record<string, string>>({});
  useEffect(() => {
    let active = true;
    function status(key: string, value: string) {
      if (active) setStatuses((previous) => ({ ...previous, [key]: value }));
    }
    if (category === "security") {
      void invoke<SecurityStatus>("security_status")
        .then((data) => {
          status("totp", data.totp_enabled ? tr("SettingsScreen1082") : tr("SettingsScreen1083"));
          status("recovery", data.has_recovery_key ? tr("SecuritySettings1016") : tr("SettingsScreen1084"));
        })
        .catch(() => undefined);
      void invoke<boolean>("pin_status")
        .then((on) => status("pin", on ? tr("SettingsScreen1085") : tr("SettingsScreen1086")))
        .catch(() => undefined);
      void invoke<SessionInfo[]>("list_sessions")
        .then((list) => status("devices", String(list.length)))
        .catch(() => undefined);
    } else if (category === "privacy") {
      void invoke<BlockedUserDto[]>("list_blocked_users")
        .then((list) => status("blocked", String(list.length)))
        .catch(() => undefined);
    }
    return () => {
      active = false;
    };
  }, [category]);

  return (
    <div className="card settings-links">
      {parameters.map(
        ({ category: group, page, title, icon, native }) =>
          group === category &&
          (page !== "developerInbox" || reader) &&
          (!native || isTauri()) &&
          page && (
            <button key={page} className="settings-link" onClick={() => open(page)}>
              <Icon name={icon} size={19} />
              <span>{title}</span>
              <small>{statuses[page]}</small>
              <Icon name="chevron-right" size={16} />
            </button>
          ),
      )}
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
          <div className="setting-title">{tr("SettingsScreen1087")}</div>
          <div className="muted small">
            {tr("SettingsScreen1088")}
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
function MediaStorageCard({ uploadMiB }: { uploadMiB: number }) {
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
      if (!Number.isInteger(maxDiskGb) || maxDiskGb < 1 || maxDiskGb > 1_000_000) {
        throw new Error(tr("SettingsScreen1089"));
      }
      if (!Number.isInteger(ttlDays) || ttlDays < 1 || ttlDays > 3650) {
        throw new Error(tr("SettingsScreen1090"));
      }
      const next = await invoke<NodeSettings>("admin_set_media_retention", {
        mode,
        maxDiskGb,
        ttlDays,
      });
      apply(next);
      setStats(await invoke<AdminStorageStats>("admin_storage_stats"));
      setNotice(tr("SettingsScreen1091"));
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
        tr("SettingsScreen1092", { v0: result.removed_originals, v1: result.removed_previews }) +
          tr("SettingsScreen1093", { v0: formatBytes(result.freed_bytes) }),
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
  const disk = stats?.data_dir;
  const diskPercent = disk && disk.total_bytes > 0
    ? (disk.used_bytes / disk.total_bytes) * 100
    : 0;
  const diskWarning = disk?.low_space || disk?.critical_space;
  const cleanup = <button type="button" className="ghost" disabled={busy} onClick={() => void prune()}>
    {tr("SettingsScreen1094")}
  </button>;
  const modeHelp =
    mode === "forever"
      ? tr("SettingsScreen1095")
      : mode === "ttl_days"
        ? tr("SettingsScreen1096")
        : tr("SettingsScreen1097");

  return (
    <div className="card" id="media-storage">
      <div className="setting-title">{tr("SettingsScreen1098")}</div>
      <p className="muted small">
        {tr("SettingsScreen1099")}
      </p>
      <div className="usage-line">
        <span className="usage-value">{formatBytes(used)}</span>
        <span className="muted"> / {limit > 0 ? formatBytes(limit) : tr("SettingsScreen1100")}</span>
      </div>
      <div className="storage-bar" role="img" aria-label={tr("SettingsScreen1101", { v0: percent })}>
        <span className="storage-seg" style={{ width: `${limit > 0 ? percent : used > 0 ? 100 : 0}%` }} />
      </div>
      <div className="muted small">
        {tr("SettingsScreen1102")} {stats?.originals_count ?? 0} ({formatBytes(stats?.originals_bytes ?? 0)}{tr("SettingsScreen1103")}{" "}
        {stats?.previews_count ?? 0} ({formatBytes(stats?.previews_bytes ?? 0)})
      </div>
      {disk && (
        <div className="small">
          {tr("SettingsScreen1104")} {formatBytes(disk.free_bytes)} {tr("SettingsScreen1105")} {formatBytes(disk.total_bytes)}
          <div className="storage-bar" role="img" aria-label={tr("SettingsScreen1106", { v0: Math.round(diskPercent) })}>
            <span
              className="storage-seg"
              style={{ width: `${diskPercent}%`, background: disk.critical_space ? "var(--danger)" : diskWarning ? "var(--warning, #d89b18)" : undefined }}
            />
          </div>
          {diskWarning && <div className="node-note" role="alert">
            <strong>{disk.critical_space ? tr("SettingsScreen1107") : tr("SettingsScreen1108")}</strong>
            <div>{tr("SettingsScreen1109")}</div>
            {cleanup}
          </div>}
        </div>
      )}

      <label className="field">
        <span className="muted small">{tr("SettingsScreen1110")}</span>
        <select value={mode} onChange={(event) => setMode(event.target.value)}>
          <option value="max_disk_gb">{tr("SettingsScreen1111")}</option>
          <option value="ttl_days">{tr("SettingsScreen1112")}</option>
          <option value="forever">{tr("SettingsScreen1113")}</option>
        </select>
      </label>
      <p className="muted small">{modeHelp}</p>
      {mode === "max_disk_gb" && (
        <label className="field">
          <span className="muted small">{tr("SettingsScreen1114")}</span>
          <input
            type="number"
            min={1}
            value={maxDiskGb}
            max={1_000_000}
            onChange={(event) => setMaxDiskGb(Number(event.target.value))}
          />
          {settings && uploadMiB > maxDiskGb * 1024 && (
            <span className="small danger-text" role="status">
              {tr("SettingsScreen1115")}{maxDiskGb * 1024} {tr("SettingsScreen1116")}
            </span>
          )}
        </label>
      )}
      {mode === "ttl_days" && (
        <label className="field">
          <span className="muted small">{tr("SettingsScreen1117")}</span>
          <input
            type="number"
            min={1}
            value={ttlDays}
            max={3650}
            onChange={(event) => setTtlDays(Number(event.target.value))}
          />
        </label>
      )}
      <div className="row-actions">
        {!settings && <span className="muted small">{tr("SettingsScreen1118")}</span>}
        <button type="button" disabled={busy || !settings} onClick={() => void save()}>
          {busy ? tr("SettingsScreen1052") : tr("SettingsScreen1119")}
        </button>
        {!diskWarning && cleanup}
      </div>
      {notice && <div className="muted small">{notice}</div>}
      {error && <div className="muted small">{error}</div>}
    </div>
  );
}

function AdminAccess({ meId, usersOnly }: { meId: string | null; usersOnly: boolean }) {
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
      setError(tr("SettingsScreen1120"));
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
      const response = await invoke<{ code: string; expires_at: number }>("admin_issue_recovery_code", {
        userId: user.user_id,
      });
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
      setAdminNotice(tr("SettingsScreen1121", { v0: username }));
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
      setAdminNotice(tr("SettingsScreen1122"));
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
      await stage5(banned ? "POST" : "DELETE", `/api/admin/users/${encodeURIComponent(user.user_id)}/ban`);
      setUsers(await invoke<AdminUserDto[]>("admin_users"));
      setAdminNotice(
        banned ? tr("SettingsScreen1123", { v0: user.username }) : tr("SettingsScreen1124", { v0: user.username }),
      );
    } catch (err) {
      setError(errorMessage(err));
    } finally {
      setBusy(false);
    }
  }

  return (
    <div className="card admin-access" id="settings-invites">
      {error && <div className="login-error">{error}</div>}
      {!usersOnly ? (
        <>
          <div className="invite-create">
            <label className="field compact invite-label-field">
              <span className="muted small">{tr("SettingsScreen1125")}</span>
              <input
                value={label}
                onChange={(event) => setLabel(event.target.value)}
                maxLength={64}
                placeholder={tr("SettingsScreen1126")}
              />
            </label>
            <div className="field compact">
              <span className="muted small">{tr("SettingsScreen1127")}</span>
              <div className="segmented" role="group" aria-label={tr("SettingsScreen1128")}>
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
              <span className="muted small">{tr("SettingsScreen1129")}</span>
              <div className="segmented" role="group" aria-label={tr("SettingsScreen1130")}>
                {[
                  { hours: 24, label: tr("ChatInfoModal279") },
                  { hours: 168, label: tr("ChatInfoModal280") },
                  { hours: null, label: tr("SettingsScreen1131") },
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
            {busy ? tr("SettingsScreen1132") : tr("SettingsScreen1133")}
          </button>

          {created && (
            <div className="invite-created">
              <div className="muted small">{tr("SettingsScreen1134")}</div>
              <div className="invite-link-row">
                <span className="mono invite-link-text">{inviteLink(created)}</span>
                <button
                  type="button"
                  className="ghost"
                  onClick={() => void copy(inviteLink(created), created.code)}
                >
                  {copied === created.code ? tr("CreateServerWizard443") : tr("BridgeSettings149")}
                </button>
              </div>
            </div>
          )}

          <div className="invite-list">
            {active.map((invite) => (
              <div className="invite-row" key={invite.code}>
                <div className="invite-row-main">
                  <div className="invite-row-title">
                    {invite.label?.trim() || tr("SettingsScreen1135")}
                    <span className="muted small">
                      {" "}
                      · {invite.uses}/{invite.max_uses}
                      {invite.expires_at ? tr("SettingsScreen1136", { v0: formatDate(invite.expires_at) }) : tr("SettingsScreen1137")}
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
                    {copied === invite.code ? tr("CreateServerWizard443") : tr("BridgeSettings149")}
                  </button>
                  <button
                    type="button"
                    className="ghost danger-text"
                    disabled={busy}
                    onClick={() => void revoke(invite.code)}
                  >
                    {tr("GuestInvites582")}
                  </button>
                </div>
              </div>
            ))}
            {!active.length && <div className="muted small">{tr("SettingsScreen1138")}</div>}
          </div>
        </>
      ) : (
        <div className="admin-users">
          <div className="setting-title">{tr("SettingsScreen1139")}{users.length})</div>
          <div className="admin-users-list">
            {users.map((user) => (
              <div className="admin-user-row" key={user.user_id}>
                <div className="admin-user-main">
                  <span className="admin-user-name">{user.display_name || user.username}</span>
                  <span className="muted small">@{user.username}</span>
                  {user.is_server_admin && <span className="session-badge">{tr("GroupInfoModal533")}</span>}
                  {user.totp_enabled && <span className="session-badge">2FA</span>}
                  {user.backup_mode === "strict" && <span className="session-badge">{tr("SettingsScreen1140")}</span>}
                  {user.banned && <span className="session-badge danger-text">{tr("SettingsScreen1141")}</span>}
                </div>
                <div className="admin-user-actions">
                  <span className="muted small">{formatDate(user.created_at)}</span>
                  {pendingTotp === user.user_id ? (
                    <span className="invite-actions">
                      <span className="muted small">{tr("SettingsScreen1142")}</span>
                      <button
                        type="button"
                        className="ghost danger-text"
                        disabled={busy}
                        onClick={() => void resetTotp(user.user_id, user.username)}
                      >
                        {tr("SettingsScreen1143")}
                      </button>
                      <button type="button" className="ghost" onClick={() => setPendingTotp(null)}>
                        {tr("SettingsScreen1144")}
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
                        {tr("SettingsScreen1145")}
                      </button>
                      {user.totp_enabled && (
                        <button
                          type="button"
                          className="ghost small-btn danger-text"
                          disabled={busy}
                          onClick={() => setPendingTotp(user.user_id)}
                        >
                          {tr("SettingsScreen1146")}
                        </button>
                      )}
                      {user.user_id !== meId && (
                        <button
                          type="button"
                          className={`ghost small-btn${user.banned ? "" : " danger-text"}`}
                          disabled={busy}
                          onClick={() => void setUserBanned(user, !user.banned)}
                        >
                          {user.banned ? tr("SettingsScreen1147") : tr("SettingsScreen1148")}
                        </button>
                      )}
                    </span>
                  )}
                </div>
              </div>
            ))}
            {!users.length && <div className="muted small">{tr("SettingsScreen1149")}</div>}
          </div>
          {adminNotice && (
            <div className="muted small" role="status">
              {adminNotice}
            </div>
          )}
        </div>
      )}

      {recovery && (
        <div className="modal-backdrop" role="dialog" aria-modal="true" aria-label={tr("ForgotPasswordModal491")}>
          <div className="modal">
            <div className="modal-head">
              <h3>{tr("SettingsScreen1150")}</h3>
              <button type="button" className="icon" onClick={() => setRecovery(null)}>
                <Icon name="x" size={18} />
              </button>
            </div>
            <p className="muted small">
              {tr("SettingsScreen1151")}{recovery.username} {tr("SettingsScreen1152")} {formatDate(recovery.expiresAt)} {tr("SettingsScreen1153")}
            </p>
            <div className="totp-secret">
              <code className="mono">{recovery.code}</code>
              <button
                type="button"
                className="ghost small-btn"
                onClick={() => void copy(recovery.code, "recovery")}
              >
                {copied === "recovery" ? tr("CreateServerWizard443") : tr("BridgeSettings149")}
              </button>
            </div>
            <div className="modal-actions">
              <button
                type="button"
                className="ghost danger-text"
                disabled={busy}
                onClick={() => void revokeRecoveryCode(recovery.userId)}
              >
                {tr("SettingsScreen1154")}
              </button>
              <button type="button" className="primary" onClick={() => setRecovery(null)}>
                {tr("FeedbackModal473")}
              </button>
            </div>
          </div>
        </div>
      )}
    </div>
  );
}

function AdminNodePack({
  platform,
  role,
  meId,
  tab,
  onTab,
  pane,
  onPane,
}: {
  platform: string;
  role: "admin" | "user";
  meId: string | null;
  tab: string;
  pane?: string;
  onPane: (value: string) => void;
  onTab: (page: string) => void;
}) {
  const [docTab, setDocTab] = useState<"terms" | "privacy">("terms");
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
  type AuditEntry = {
    id: number;
    actor_user_id: string;
    action: string;
    target: string;
    details_json: string;
    created_at: number;
  };
  const [entries, setEntries] = useState<AuditEntry[]>([]);
  const [more, setMore] = useState(false);
  const [note, setNote] = useState("");
  const readAudit = useCallback(async (before?: number) => {
    try {
      const page = await stage5<AuditEntry[]>(
        "GET",
        `/api/admin/audit-log?limit=20${before ? `&before=${before}` : ""}`,
      );
      setEntries((old) => (before ? [...old, ...page] : page));
      setMore(page.length === 20);
    } catch (err) {
      setError(errorMessage(err));
    }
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
    } catch (err) {
      setError(errorMessage(err));
    }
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
  useEffect(() => {
    void load();
  }, [load]);
  useEffect(() => {
    if (platform && role === "admin") void checkNodeUpdate();
  }, [checkNodeUpdate, platform, role]);
  const notice = serverUpdateForAdmin(
    nodeUpdate && {
      server: { version: nodeUpdate.latest_version, notes: nodeUpdate.notes ?? "" },
    },
    nodeUpdate?.current_version ?? "",
    role,
  );

  function updateBrand(key: keyof typeof DEFAULT_BRANDING, value: string) {
    setPack((current) => ({ ...current, branding: { ...current.branding, [key]: value } }));
  }
  const legal = pack.legal ?? DEFAULT_LEGAL;
  function updateLegal<K extends keyof LegalDocs>(key: K, value: LegalDocs[K]) {
    setPack((current) => ({ ...current, legal: { ...(current.legal ?? DEFAULT_LEGAL), [key]: value } }));
  }
  async function save() {
    setBusy(true);
    setError(null);
    try {
      await Promise.all([
        stage5("PATCH", "/api/admin/policies", pack.policies),
        stage5("PATCH", "/api/admin/branding", pack.branding),
        pack.legal ? stage5("PATCH", "/api/admin/legal", pack.legal) : Promise.resolve(null),
      ]);
      await load();
    } catch (err) {
      setError(errorMessage(err));
    } finally {
      setBusy(false);
    }
  }
  async function addRule(event: React.FormEvent) {
    event.preventDefault();
    const value = target.trim();
    if (!value) return;
    setBusy(true);
    setError(null);
    try {
      const rule = await stage5<FederationRule>("POST", "/api/admin/federation/rules", {
        target: value,
        rule_type: ruleType,
        note,
      });
      setPack((old) => ({
        ...old,
        federation_rules: [...old.federation_rules.filter((r) => r.target !== rule.target), rule],
      }));
      setTarget("");
      setNote("");
      await readAudit();
    } catch (err) {
      setError(errorMessage(err));
    } finally {
      setBusy(false);
    }
  }
  async function removeRule(rule: FederationRule) {
    setBusy(true);
    setError(null);
    try {
      await stage5("DELETE", "/api/admin/federation/rules", { target: rule.target });
      setPack((old) => ({
        ...old,
        federation_rules: old.federation_rules.filter((r) => r.target !== rule.target),
      }));
      await readAudit();
    } catch (err) {
      setError(errorMessage(err));
    } finally {
      setBusy(false);
    }
  }
  async function exportPack() {
    setBusy(true);
    setError(null);
    try {
      const profile = await stage5<unknown>("GET", "/api/admin/pack/export");
      const blob = new Blob([JSON.stringify(profile, null, 2)], { type: "application/json" });
      const url = URL.createObjectURL(blob);
      const link = document.createElement("a");
      link.href = url;
      link.download = "svyaz-node-profile.json";
      link.click();
      URL.revokeObjectURL(url);
    } catch (err) {
      setError(errorMessage(err));
    } finally {
      setBusy(false);
    }
  }
  async function importPack(file?: File) {
    if (!file) return;
    setError(null);
    try {
      const parsed: unknown = JSON.parse(await file.text());
      await stage5("POST", "/api/admin/pack/import", parsed);
      await load();
    } catch (err) {
      setError(tr("SettingsScreen1155", { v0: errorMessage(err) }));
    }
  }
  async function uploadLogo(file?: File) {
    if (!file) return;
    setError(null);
    if (!/^image\/(png|jpeg|webp)$/.test(file.type) || file.size > 2 * 1024 * 1024) {
      setError(tr("SettingsScreen1156"));
      return;
    }
    try {
      const base64 = await new Promise<string>((resolve, reject) => {
        const reader = new FileReader();
        reader.onerror = () => reject(new Error(tr("SettingsScreen1157")));
        reader.onload = () => resolve(String(reader.result).split(",", 2)[1] ?? "");
        reader.readAsDataURL(file);
      });
      await stage5("POST", "/api/admin/branding/logo", { mime: file.type, base64 });
      updateBrand("logo_url", "/api/node/logo");
      setError(null);
    } catch (err) {
      setError(errorMessage(err));
    }
  }

  const tabs = parameters.filter((item) => item.category === "admin" && !item.pane);
  const views: Record<string, string[][]> = {
    access: [
      ["rules", tr("SettingsScreen1158")],
      ["invites", tr("SettingsScreen1159")],
      ["users", tr("ChatInfoModal292")],
    ],
    media: [
      ["storage", tr("SettingsScreen1160")],
      ["bridge", tr("SettingsScreen1161")],
      ["connect", tr("SettingsScreen1162")],
    ],
    audit: [
      ["updates", tr("SettingsScreen1163")],
      ["journal", tr("SettingsScreen1164")],
      ["feedback", tr("SettingsScreen1165")],
    ],
  };
  const view = pane ?? views[tab]?.[0][0];
  return (
    <section className="admin-pack">
      <nav className="admin-pack-tabs" aria-label={tr("SettingsScreen1166")}>
        {tabs.map(
          ({ page, title }) =>
            page && (
              <button
                key={page}
                type="button"
                className={tab === page ? "active" : ""}
                aria-current={tab === page ? "page" : undefined}
                onClick={() => onTab(page)}
              >
                {title}
              </button>
            ),
        )}
      </nav>
      {views[tab] && (
        <div className="segmented admin-views">
          {views[tab].map(([key, label]) => (
            <button
              key={key}
              type="button"
              className={view === key ? "active" : ""}
              aria-pressed={view === key}
              onClick={() => onPane(key)}
            >
              {label}
            </button>
          ))}
        </div>
      )}
      {error && (
        <div className="login-error" role="alert">
          {error}
        </div>
      )}
      {tab === "branding" && (
        <div className="card admin-node-pack">
          <div className="admin-pack-presets" role="group" aria-label={tr("SettingsScreen1167")}>
            {PACK_PRESETS.map((preset) => (
              <button
                key={preset.id}
                type="button"
                title={preset.preview}
                onClick={() =>
                  setPack((current) => ({
                    ...current,
                    policies: {
                      ...applyPackPreset(preset.id),
                      official_news_enabled: current.policies.official_news_enabled,
                      developer_feedback_enabled: current.policies.developer_feedback_enabled,
                    },
                    legal: {
                      ...(current.legal ?? DEFAULT_LEGAL),
                      require_acceptance: presetRequiresLegal(preset.id),
                    },
                  }))
                }
              >
                {preset.label}
                <span className="muted small">{preset.preview}</span>
              </button>
            ))}
          </div>
          <div className="admin-pack-fields">
            <label className="field compact">
              <span className="muted small">{tr("SettingsScreen1168")}</span>
              <input
                value={pack.branding.display_name}
                maxLength={120}
                onChange={(event) => updateBrand("display_name", event.target.value)}
              />
            </label>
            <label className="field compact">
              <span className="muted small">{tr("SettingsScreen1169")}</span>
              <input
                type="color"
                value={pack.branding.accent_color}
                onChange={(event) => updateBrand("accent_color", event.target.value)}
              />
            </label>
            <label className="field compact">
              <span className="muted small">{tr("SettingsScreen1170")}</span>
              <input
                value={pack.branding.support_url}
                maxLength={500}
                placeholder="https://…"
                onChange={(event) => updateBrand("support_url", event.target.value)}
              />
            </label>
            <label className="field compact">
              <span className="muted small">{tr("SettingsScreen1171")}</span>
              <input
                value={pack.branding.support_label}
                maxLength={80}
                onChange={(event) => updateBrand("support_label", event.target.value)}
              />
            </label>
            <label className="field compact">
              <span className="muted small">{tr("ChatInfoModal285")}</span>
              <textarea
                value={pack.branding.description}
                maxLength={1000}
                onChange={(event) => updateBrand("description", event.target.value)}
              />
            </label>
            <label className="field compact">
              <span className="muted small">{tr("SettingsScreen1172")}</span>
              <textarea
                value={pack.branding.rules_markdown}
                maxLength={12000}
                rows={5}
                onChange={(event) => updateBrand("rules_markdown", event.target.value)}
              />
            </label>
          </div>
          {pack.branding.logo_url && (
            <button className="ghost" type="button" onClick={() => updateBrand("logo_url", "")}>
              {tr("SettingsScreen1173")}
            </button>
          )}
          <input
            ref={fileRef}
            type="file"
            accept="image/png,image/jpeg,image/webp"
            hidden
            onChange={(event) => {
              void uploadLogo(event.target.files?.[0]);
              event.target.value = "";
            }}
          />
          <input
            ref={importRef}
            type="file"
            accept="application/json,.json"
            hidden
            onChange={(event) => {
              void importPack(event.target.files?.[0]);
              event.target.value = "";
            }}
          />
          <button className="ghost" type="button" onClick={() => fileRef.current?.click()}>
            {tr("SettingsScreen1174")}
          </button>
          <button className="ghost" type="button" disabled={busy} onClick={() => void exportPack()}>
            {tr("SettingsScreen1175")}
          </button>
          <button className="ghost" type="button" disabled={busy} onClick={() => importRef.current?.click()}>
            {tr("SettingsScreen1176")}
          </button>
        </div>
      )}
      {tab === "documents" && (
        <div className="card">
          <div className="setting-title">{tr("SettingsScreen1177")}</div>
          <p className="muted small">{tr("SettingsScreen1178")} {legal.version || "—"} {tr("SettingsScreen1179")}</p>
          <div className="segmented" role="group" aria-label={tr("SettingsScreen1180")}>
            <button
              type="button"
              className={docTab === "terms" ? "active" : ""}
              onClick={() => setDocTab("terms")}
            >
              ToS
            </button>
            <button
              type="button"
              className={docTab === "privacy" ? "active" : ""}
              onClick={() => setDocTab("privacy")}
            >
              {tr("SettingsScreen1140")}
            </button>
          </div>
          <label className="field admin-document-field">
            <span>
              {docTab === "terms"
                ? tr("SettingsScreen1181")
                : tr("SettingsScreen1182")}
            </span>
            <textarea
              value={docTab === "terms" ? legal.terms_markdown : legal.privacy_markdown}
              maxLength={32768}
              onChange={(event) =>
                updateLegal(docTab === "terms" ? "terms_markdown" : "privacy_markdown", event.target.value)
              }
            />
          </label>
          <label className="field compact">
            <span>{tr("SettingsScreen1183")}</span>
            <input
              value={legal.contact}
              maxLength={256}
              placeholder={tr("SettingsScreen1184")}
              onChange={(event) => updateLegal("contact", event.target.value)}
            />
          </label>
          <label className="field admin-document-field">
            <span>{tr("SettingsScreen1185")}</span>
            <textarea value={legal.processing_markdown ?? ""} maxLength={32768}
              onChange={(event) => updateLegal("processing_markdown", event.target.value)} />
            <span>{tr("SettingsScreen1186")}</span>
          </label>
          <label className="node-trust">
            <input
              type="checkbox"
              checked={legal.require_acceptance}
              onChange={(event) => updateLegal("require_acceptance", event.target.checked)}
            />
            {tr("SettingsScreen1187")}
          </label>
        </div>
      )}
      {tab === "access" &&
        (view === "rules" ? (
          <>
            <DirectoryNodeCard />
            <div className="card">
              <div className="admin-pack-fields">
                <label className="field compact">
                  <span className="muted small">{tr("LoginScreen756")}</span>
                  <select
                    value={pack.policies.registration_mode}
                    onChange={(event) =>
                      setPack((current) => ({
                        ...current,
                        policies: {
                          ...current.policies,
                          registration_mode: event.target.value as Pack["policies"]["registration_mode"],
                        },
                      }))
                    }
                  >
                    <option value="invite_only">{tr("SettingsScreen1188")}</option>
                    <option value="open">{tr("SettingsScreen1189")}</option>
                    <option value="closed">{tr("SettingsScreen1190")}</option>
                  </select>
                </label>
                <label className="field compact">
                  <span className="muted small">{tr("SettingsScreen1191")}</span>
                  <select
                    value={pack.policies.federation_policy}
                    onChange={(event) =>
                      setPack((current) => ({
                        ...current,
                        policies: {
                          ...current.policies,
                          federation_policy: event.target.value as Pack["policies"]["federation_policy"],
                        },
                      }))
                    }
                  >
                    <option value="disabled">{tr("SettingsScreen1192")}</option>
                    <option value="allowlist">{tr("SettingsScreen1193")}</option>
                    <option value="blocklist">{tr("SettingsScreen1194")}</option>
                    <option value="open">{tr("SettingsScreen1189")}</option>
                  </select>
                  <span className="muted small">{tr('federationHelp')}</span>
                </label>
                <label className="node-trust">
                  <input
                    type="checkbox"
                    checked={pack.policies.guest_calls_enabled}
                    onChange={(event) =>
                      setPack((current) => ({
                        ...current,
                        policies: { ...current.policies, guest_calls_enabled: event.target.checked },
                      }))
                    }
                  />
                  {tr("SettingsScreen1195")}
                </label>
                <label className="node-trust">
                  <input
                    type="checkbox"
                    checked={pack.policies.official_news_enabled}
                    onChange={(event) => {
                      const { checked } = event.target;
                      setPack((current) => ({
                        ...current,
                        policies: { ...current.policies, official_news_enabled: checked },
                      }));
                    }}
                  />
                  {tr("SettingsScreen1196")}
                </label>
                <label className="node-trust">
                  <input
                    type="checkbox"
                    checked={pack.policies.developer_feedback_enabled}
                    onChange={(event) => {
                      const { checked } = event.target;
                      setPack((current) => ({
                        ...current,
                        policies: { ...current.policies, developer_feedback_enabled: checked },
                      }));
                    }}
                  />
                  {tr("feedback.adminEnabled")}
                </label>
                <label className="field compact">
                  <span className="muted small">{tr("SettingsScreen1197")}</span>
                  <input
                    type="number"
                    min="1"
                    value={pack.policies.max_users ?? ""}
                    onChange={(event) =>
                      setPack((current) => ({
                        ...current,
                        policies: {
                          ...current.policies,
                          max_users: event.target.value ? Number(event.target.value) : null,
                        },
                      }))
                    }
                  />
                </label>
              </div>
              <form className="admin-pack-rule" onSubmit={(event) => void addRule(event)}>
                <label className="field compact">
                  <span className="muted small">{tr("SettingsScreen1198")}</span>
                  <input
                    value={target}
                    maxLength={256}
                    onChange={(event) => setTarget(event.target.value)}
                    placeholder={tr("SettingsScreen1199")}
                  />
                </label>
                <select
                  value={ruleType}
                  onChange={(event) => setRuleType(event.target.value as "allow" | "block")}
                  aria-label={tr("SettingsScreen1200")}
                >
                  <option value="allow">{tr("PermissionPanel883")}</option>
                  <option value="block">{tr("chatMenu108")}</option>
                </select>
                <input
                  value={note}
                  aria-label={tr("SettingsScreen1201")}
                  placeholder={tr("SettingsScreen1201")}
                  maxLength={256}
                  onChange={(event) => setNote(event.target.value)}
                />
                <button className="ghost" disabled={busy || !target.trim()}>
                  {tr("SettingsScreen1202")}
                </button>
              </form>
              <div className="invite-list">
                {pack.federation_rules.map((rule) => (
                  <div className="invite-row" key={rule.target}>
                    <span>
                      {rule.rule_type === "allow" ? tr("SettingsScreen1203") : tr("SettingsScreen1204")}: {rule.target} {rule.note}
                    </span>
                    <button
                      className="ghost danger-text"
                      type="button"
                      disabled={busy}
                      onClick={() => void removeRule(rule)}
                    >
                      {tr("BridgeSettings167")}
                    </button>
                  </div>
                ))}
              </div>
            </div>
          </>
        ) : (
          <AdminAccess meId={meId} usersOnly={view === "users"} />
        ))}
      {tab === "media" &&
        (view === "storage" ? (
          <>
            <div className="card admin-pack-fields">
              <label className="field compact">
                <span className="muted small">{tr("SettingsScreen1205")}</span>
                <input
                  type="number"
                  min="1"
                  max={MAX_UPLOAD_MIB}
                  value={pack.policies.max_upload_mb}
                  onChange={(event) =>
                    setPack((current) => ({
                      ...current,
                      policies: { ...current.policies, max_upload_mb: Number(event.target.value) },
                    }))
                  }
                />
                <span className="muted small" style={{ overflowWrap: "anywhere" }}>
                  1–{MAX_UPLOAD_MIB} {tr("SettingsScreen1206")}
                </span>
              </label>
              <label className="field compact">
                <span className="muted small">{tr("SettingsScreen1207")}</span>
                <input
                  type="number"
                  min="1"
                  max="3650"
                  value={pack.policies.media_retention_days ?? ""}
                  onChange={(event) =>
                    setPack((current) => ({
                      ...current,
                      policies: {
                        ...current.policies,
                        media_retention_days: event.target.value ? Number(event.target.value) : null,
                      },
                    }))
                  }
                />
              </label>
            </div>
          </>
        ) : (
          <BridgeSettings connect={view === "connect"} />
        ))}
      {(tab === "branding" || tab === "documents" || view === "rules" || view === "storage") && (
        <div className="admin-pack-actions">
          <button type="button" className="primary" disabled={busy} onClick={() => void save()}>
            {busy ? tr("SettingsScreen1052") : view === "storage" ? tr("SettingsScreen1208") : tr("SettingsScreen1209")}
          </button>
        </div>
      )}
      {view === "storage" && <MediaStorageCard uploadMiB={pack.policies.max_upload_mb} />}
      {tab === "audit" && view === "updates" && (
        <div className="card">
          <div className="setting-title">{tr("SettingsScreen1210")}</div>
          <p className="muted small">{tr("SettingsScreen1211")}</p>
          <button
            className="ghost"
            type="button"
            disabled={updateBusy}
            onClick={() => void checkNodeUpdate()}
          >
            {updateBusy ? tr("CallOverlay193") : tr("SettingsScreen1212")}
          </button>
          {nodeUpdate && (
            <div className="muted small" style={{ marginTop: 8 }}>
              {notice ? (
                <>
                  <strong>{tr("SettingsScreen1213")}{notice.version}</strong>
                  {notice.notes && <p>{notice.notes}</p>}
                  {sidecar ? (
                    <p>{tr("SettingsScreen1214")}</p>
                  ) : (
                    <button
                      className="ghost small-btn"
                      type="button"
                      onClick={async () => {
                        try {
                          await navigator.clipboard.writeText("sudo svyaz-update");
                          setCopied(true);
                        } catch {
                          setUpdateError(tr("SettingsScreen1215"));
                        }
                      }}
                    >
                      {copied ? tr("SettingsScreen1216") : tr("SettingsScreen1217")}
                    </button>
                  )}
                </>
              ) : (
                tr("SettingsScreen1218", { v0: nodeUpdate.current_version })
              )}
              {nodeUpdate.sha256 ? ` · sha256 ${nodeUpdate.sha256.slice(0, 12)}…` : ""}
              {nodeUpdate.release_url && (
                <button
                  className="ghost small-btn"
                  type="button"
                  onClick={() => void openExternal(nodeUpdate.release_url as string, setUpdateError)}
                >
                  {tr("SettingsScreen1219")}
                </button>
              )}
            </div>
          )}
          {updateError && <div className="login-error">{updateError}</div>}
        </div>
      )}
      {tab === "audit" && view === "journal" && (
        <div className="card">
          <button className="ghost" type="button" onClick={() => void readAudit()}>
            {tr("SettingsScreen1220")}
          </button>
          <div className="admin-journal">
            {entries.map((entry) => (
              <div className="muted small" key={entry.id}>
                {new Date(entry.created_at).toLocaleString()} · {entry.actor_user_id} · {entry.action} ·{" "}
                {entry.target}
              </div>
            ))}
            {more && (
              <button className="ghost" onClick={() => void readAudit(entries[entries.length - 1]?.id)}>
                {tr("SettingsScreen1221")}
              </button>
            )}
          </div>
        </div>
      )}
      {tab === "audit" && view === "feedback" && <AdminFeedback />}
    </section>
  );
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
      setError(tr("SettingsScreen1222"));
      return;
    }
    setFeedUrl(trimmed);
    setError(null);
    try {
      await invoke("set_setting", { key: "update_feed_url", value: trimmed });
      setNotice(tr("SettingsScreen1223"));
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
        const response = await fetch(PWA_RELEASE_API, {
          cache: "no-store",
          credentials: "omit",
          redirect: "error",
        });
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
        text = await fetchWebManifest(feedUrl);
      }
      const manifest = parseUpdateManifest(JSON.parse(text), { allowHttp: true });
      if (!manifest) throw new Error(tr("SettingsScreen1224"));
      const version = currentVersion || (await invoke<string>("app_version"));
      if (!currentVersion) setCurrentVersion(version);
      const target = platform === "android" ? "android" : "desktop";
      const info = resolveAppUpdate(manifest, version, target, platform || "windows");
      if (!info) throw new Error(tr("SettingsScreen1225"));
      setUpdate(info);
      setChecked(true);
    } catch (err) {
      setError(tr("SettingsScreen1226", { v0: errorMessage(err) }));
    } finally {
      setBusy(false);
    }
  }

  const canInstall = isTauri() && (platform === "windows" || platform === "linux");

  return (
    <div className="card" id="settings-updates">
      <div className="settings-brand">
        <BrandLogo size={42} />
        <div>
          <strong>{tr("SettingsScreen1227")} {currentVersion || "—"}</strong>
          <span className="muted small">{platform}</span>
        </div>
      </div>
      <label className="node-trust">
        <input type="checkbox" checked={autoCheck} onChange={(event) => void setAuto(event.target.checked)} />
        {tr("SettingsScreen1228")}
      </label>
      <label className="field compact">
        <span className="muted small">{tr("SettingsScreen1229")}</span>
        <input
          value={feedUrl}
          disabled={busy || installing}
          spellCheck={false}
          onChange={(event) => { setFeedUrl(event.target.value); setUpdate(null); }}
          onBlur={(event) => void saveFeed(event.target.value)}
        />
      </label>
      <div className="profile-actions">
        <button className="ghost" disabled={busy || installing || !platform} onClick={() => void check()}>
          {busy ? tr("PinLockOverlay909") : tr("SettingsScreen1230")}
        </button>
        <button className="ghost" type="button" disabled={busy || installing} onClick={() => void saveFeed(feedUrl)}>
          {tr("SettingsScreen1231")}
        </button>
      </div>
      {checked && update && !update.available && (
        <div className="muted small">{currentVersionMessage(update.current)}</div>
      )}
      {update?.available && canInstall && (
        <UpdatePanel release={desktopRelease(update, platform, feedUrl)} onBusy={setInstalling} />
      )}
      {update?.available && !canInstall && (
        <div className="update-panel">
          <div className="muted small">
            {tr("SettingsScreen1232")} {update.latest} {tr("SettingsScreen1233")} {update.current || "—"})
            {update.pubDate ? ` · ${new Date(update.pubDate).toLocaleDateString()}` : ""}
            {update.sha256 ? ` · sha256 ${update.sha256.slice(0, 12)}…` : ""}
          </div>
          {update.notes && <p className="muted small">{update.notes}</p>}
          <div className="profile-actions">
            <button
              className="ghost"
              type="button"
              onClick={() => void openExternal(update.releasePage, setError)}
            >
              {tr("SettingsScreen1219")}
            </button>
            {platform === "android" && (
              <button
                className="primary"
                type="button"
                onClick={() => void openExternal(update.url, setError)}
              >
                {tr("SettingsScreen1234")}
              </button>
            )}
          </div>
          {platform === "android" && (
            <p className="muted small">
              {tr("SettingsScreen1235")}
            </p>
          )}
        </div>
      )}
      {notice && <div className="muted small">{notice}</div>}
      {error && canInstall && (
        <button className="ghost" type="button" onClick={() => void openExternal(DEFAULT_RELEASES_PAGE, setError)}>
          {tr("SettingsScreen1236")}
        </button>
      )}
      {error && <div className="login-error">{error}</div>}
    </div>
  );
}

export default function SettingsScreen({
  showUpdates,
  backRef,
  stats,
  limits,
  me,
  node,
  onChangeNode,
  onSetup,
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
  showUpdates: boolean;
  backRef: React.MutableRefObject<(() => void) | null>;
  stats: StorageStats | null;
  limits: number[];
  me: UserDto | null;
  node: PinnedNode | null;
  onChangeNode: () => void;
  onSetup: (link: SetupLink) => void;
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
  onClearFiltered: (chatId: string | null, types: string[], includeProtected: boolean) => Promise<void>;
  onBack: () => void;
}) {
  const limit = stats?.limit_bytes ?? 1;
  const avatarInputRef = useRef<HTMLInputElement | null>(null);
  const bodyRef = useRef<HTMLDivElement | null>(null);
  const [displayNameDraft, setDisplayNameDraft] = useState(me?.display_name ?? "");
  const [bioDraft, setBioDraft] = useState(me?.bio ?? "");
  const [profileBusy, setProfileBusy] = useState(false);
  const [platform, setPlatform] = useState<string>("");
  const [closeToTray, setCloseToTray] = useState(true);
  const [coldTray, setColdTray] = useState(true);
  const [autostart, setAutostart] = useState(false);
  const [autostartBusy, setAutostartBusy] = useState(false);
  const [settingsError, setSettingsError] = useState<string | null>(null);
  const [testInfo, setTestInfo] = useState("");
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

  const [wide, setWide] = useState(() => matchMedia("(min-width: 900px)").matches);
  const [query, setQuery] = useState("");
  const [route, setRoute] = useState<Destination | null>(showUpdates ? { category: "about" } : null);
  const desktop = canRunLocalServer();
  const admin = Boolean(me?.is_server_admin);
  const scope = me && readerDesktop(isTauri(), platform) ? JSON.stringify([me.id, node?.url, node?.fingerprint]) : null;
  const [readerScope, setReaderScope] = useState<string | null>(null);
  useEffect(() => {
    let active = true;
    setReaderScope(null);
    if (scope) void invoke<boolean>("developer_feedback_access").then((allowed) => {
      if (active && allowed) setReaderScope(scope);
    }).catch(() => undefined);
    return () => { active = false; };
  }, [scope]);
  const reader = Boolean(scope && scope === readerScope);
  const results = settingsResults(query, desktop, admin, isWindowsDesktop(platform), isTauri(), platform === "android", reader);
  const allowed = route?.category !== "admin" || admin;
  const category = (allowed && route?.category) || (wide ? "profile" : null);
  const page = allowed ? route?.page : undefined;
  const detail = page && category !== "admin" ? parameters.find((item) => item.page === page) : null;
  const title = category ? categories[category][0] : tr("SettingsScreen1237");
  function navigate({ category, page, pane }: Destination) {
    setRoute({ category, page, pane });
    setQuery("");
  }
  function openPage(page: string) {
    if (category) navigate({ category, page });
  }
  function back() {
    if (detail && category) navigate({ category });
    else if (!wide && category) setRoute(null);
    else onBack();
  }
  useEffect(() => {
    backRef.current = back;
    return () => {
      backRef.current = null;
    };
  });
  useEffect(() => {
    if (showUpdates) navigate({ category: "about" });
  }, [showUpdates]);
  useEffect(() => {
    const media = matchMedia("(min-width: 900px)");
    const resize = () => setWide(media.matches);
    media.addEventListener("change", resize);
    return () => media.removeEventListener("change", resize);
  }, []);
  useEffect(() => {
    if (bodyRef.current) bodyRef.current.scrollTop = 0;
  }, [category, page, route?.pane]);

  useEffect(() => {
    void invoke<string>("current_platform")
      .then(setPlatform)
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
  }, []);

  useEffect(() => {
    if (platform !== "web") return;
    const refresh = () => {
      void invoke<WebPushState>("web_push_state")
        .then(setWebPush)
        .catch(() => undefined);
      void refreshWebPushDiag();
    };
    refresh();
    const stop = watchForeground(refresh);
    window.addEventListener("svyaz-node-push-changed", refresh);
    return () => {
      stop();
      window.removeEventListener("svyaz-node-push-changed", refresh);
    };
  }, [platform]);

  async function sendTestNotification() {
    setSettingsError(null);
    setTestInfo("");
    try {
      if ((await requestAccess("notifications")) !== "granted") {
        reportPermissionError("notifications", "denied");
        return;
      }
      if (platform === "web") {
        await invoke("web_push_resync");
        await invoke("web_push_test");
        await refreshWebPushDiag();
      } else {
        hintIncoming();
        await invoke("notify", { title: tr("App9"), body: tr("SettingsScreen1238") });
      }
      setTestInfo(tr("SettingsScreen1239"));
    } catch (error) {
      setSettingsError(errorMessage(error));
    }
  }

  async function refreshWebPushDiag() {
    setWebPushDiag(await invoke<NonNullable<typeof webPushDiag>>("web_push_diagnostics").catch(() => null));
  }

  async function toggleWebPush() {
    setWebPushBusy(true);
    setWebPushError(null);
    try {
      if (webPush?.status !== "subscribed") {
        const status = await requestAccess("notifications");
        if (status !== "granted") {
          reportPermissionError("notifications", "denied");
          return;
        }
      }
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
    setSettingsError(null);
    setAutostartBusy(true);
    try {
      // The command returns the state the registry actually holds, not the
      // requested one, so a failed delete can never leave the switch “on”.
      const effective = await invoke<boolean>("set_autostart_enabled", { enabled: next });
      setAutostart(effective);
    } catch (err) {
      setSettingsError(tr("SettingsScreen1240", { v0: errorMessage(err) }));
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
  const sliderPct = sliderMax > 0 ? ((sliderIndex - 0) / (sliderMax - 0)) * 100 : 0;

  return (
    <div className="settings">
      <header className="settings-head">
        {(!wide || detail) && (
          <button className="settings-back" onClick={back}>
            <Icon name="chevron-left" size={19} /> {tr("CreateServerWizard419")}
          </button>
        )}
        <h2 className="settings-title">{detail ? `${wide ? title + " › " : ""}${detail.title}` : title}</h2>
            <LanguageSelect />
        {wide && (
          <button className="icon settings-close" onClick={onBack} aria-label={tr("SettingsScreen1241")}>
            <Icon name="x" size={20} />
          </button>
        )}
      </header>
      <div className="settings-layout">
        {(wide || !category) && (
          <nav className="settings-nav" aria-label={tr("SettingsScreen1237")}>
            <label className="settings-search">
              <Icon name="search" size={17} />
              <input
                type="search"
                aria-label={tr("SettingsScreen1242")}
                placeholder={tr("SettingsScreen1242")}
                value={query}
                onChange={(event) => setQuery(event.target.value)}
                onKeyDown={(event) => {
                  if (event.key === "Enter" && results.length) navigate(results[0]);
                }}
              />
            </label>
            {results.map((item) => (
              <button
                key={`${item.category}:${item.title}`}
                className="settings-link"
                aria-current={
                  category === item.category && (!query || (item.page === page && item.pane === route?.pane))
                    ? "page"
                    : undefined
                }
                onClick={() => navigate(item)}
              >
                <Icon name={item.icon} size={18} />
                <span>{item.title}</span>
                {!wide && (
                  <>
                    <small>
                      {item.category === "appearance"
                        ? theme === "dark"
                          ? tr("SettingsScreen1243")
                          : tr("SettingsScreen1244")
                        : item.category === "storage" && stats
                          ? formatBytes(stats.total_bytes)
                          : item.category === "admin"
                            ? tr("GroupInfoModal533")
                            : ""}
                    </small>
                    <Icon name="chevron-right" size={16} />
                  </>
                )}
              </button>
            ))}
            {!results.length && (
              <p className="muted small" role="status">
                {tr("ChatView350")}
              </p>
            )}
          </nav>
        )}
        {category && (
          <div className="settings-body" ref={bodyRef}>
            <div className="settings-content" data-section={category}>
              {category === "profile" && (
                <>
                  <div className="card">
                    <div className="profile-line">
                      <Avatar
                        className="profile-avatar-large"
                        user={me}
                        avatarId={me?.avatar_id}
                        hash={me?.avatar_hash}
                        name={me ? profileName(me) : tr("SettingsScreen1245")}
                      />
                      <PerkBadge user={me} />
                      <div className="profile-actions">
                        <button className="ghost" onClick={() => avatarInputRef.current?.click()}>
                          {tr("SettingsScreen1246")}
                        </button>
                        {(me?.avatar_id || me?.avatar_hash) && (
                          <button className="ghost" onClick={onAvatarDelete}>
                            {tr("BridgeSettings167")}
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
                        <span className="muted small">{tr("SettingsScreen1247")}</span>
                        <input
                          value={displayNameDraft}
                          maxLength={64}
                          placeholder={tr("SettingsScreen1248")}
                          onChange={(event) => setDisplayNameDraft(event.target.value)}
                        />
                      </label>
                      <label>
                        <span className="muted small">{tr("SettingsScreen1249")}</span>
                        <textarea
                          value={bioDraft}
                          maxLength={300}
                          rows={3}
                          placeholder={tr("SettingsScreen1250")}
                          onChange={(event) => setBioDraft(event.target.value)}
                        />
                      </label>
                      <div className="profile-edit-actions">
                        <span className="muted small">{bioDraft.length}/300</span>
                        <button
                          type="submit"
                          className="primary"
                          disabled={
                            profileBusy ||
                            !displayNameDraft.trim() ||
                            (displayNameDraft.trim() === (me?.display_name ?? "") &&
                              bioDraft.trim() === (me?.bio ?? ""))
                          }
                        >
                          {tr("ChatInfoModal290")}
                        </button>
                      </div>
                    </form>
                  </div>
                  <button className="ghost danger-text settings-logout" onClick={() => void onLogout()}>
                    <Icon name="log-out" size={17} /> {tr("SettingsScreen1251")}
                  </button>
                </>
              )}
              {category === "privacy" && !page && (
                <>
                  <DirectoryPrivacyCard />
                  <div className="card">
                    <div className="settings-row">
                      <div>
                        <div className="setting-title">{tr("SettingsScreen1252")}</div>
                        <div className="muted small">
                          {tr("SettingsScreen1253")}
                        </div>
                      </div>
                      <button
                        type="button"
                        role="switch"
                        aria-checked={me?.read_receipts_enabled ?? true}
                        className={`switch ${(me?.read_receipts_enabled ?? true) ? "on" : ""}`}
                        onClick={() => onReadReceipts(!(me?.read_receipts_enabled ?? true))}
                      >
                        <span className="switch-knob" />
                      </button>
                    </div>
                  </div>
                  <SettingsLinks category={category} open={openPage} />
                </>
              )}
              {category === "security" && !page && (
                <>
                  <SettingsLinks category={category} open={openPage} />
                  <p className="muted small">
                    {tr("SettingsScreen1254")}
                  </p>
                </>
              )}
              {(page === "pin" || page === "blocked") && (
                <PinAndBlocked page={page} onBlockedChanged={onBlockedChanged} />
              )}
              {(page === "password" || page === "devices") && <PasswordAndDevices page={page} />}
              {(page === "totp" || page === "recovery" || page === "identity") && (
                <SecuritySettings onChangeNode={onChangeNode} page={page} />
              )}
              {category === "network" && !page && (
                <>
                  <TransportSettingsCard />
                  <SshDeploy onSetup={onSetup} />
                  <SettingsLinks category={category} open={openPage} />
                </>
              )}
              {page === "lan" && isTauri() && <HomeNodeSettings />}
              {page === "server" && (
                <div className="card node-settings-card">
                  <div className="node-card-head">
                    <div>
                      <div className="setting-title">{node?.nodeName || tr("LoginScreen748")}</div>
                      <div className="muted small">{node?.url || tr("SettingsScreen1255")}</div>
                    </div>
                    <span className={node?.registrationMode === "open" ? "node-badge open" : "node-badge"}>
                      {node?.registrationMode === "open"
                        ? tr("NodeConnectScreen832")
                        : node?.registrationMode === "closed"
                          ? tr("NodeConnectScreen833")
                          : tr("SettingsScreen1188")}
                    </span>
                  </div>
                  <div className="node-fingerprint-row">
                    <span className="muted small">{tr("NodeConnectScreen835")}</span>
                    <span className="node-fingerprint">{node?.fingerprint || "—"}</span>
                  </div>
                  <p className="muted small">
                    {tr("SettingsScreen1256")}
                  </p>
                  <div className="node-connect-actions">
                    <button type="button" className="ghost" onClick={onChangeNode}>
                      {tr("LoginScreen752")}
                    </button>
                  </div>
                  <NodePackSummary
                    base={node?.url}
                    branding={node?.branding}
                    policies={node?.policies}
                    legal={node?.legal}
                  />
                </div>
              )}
              {category === "appearance" && !page && (
                <>
                  <div className="card">
                    <div className="settings-row">
                      <div>
                        <div className="setting-title">{tr("SettingsScreen1257")}</div>
                      </div>
                      <div className="segmented" role="group" aria-label={tr("SettingsScreen1258")}>
                        <button
                          type="button"
                          className={theme === "dark" ? "active" : ""}
                          onClick={() => onTheme("dark")}
                        >
                          <Icon name="moon" size={14} /> {tr("SettingsScreen1243")}
                        </button>
                        <button
                          type="button"
                          className={theme === "light" ? "active" : ""}
                          onClick={() => onTheme("light")}
                        >
                          <Icon name="sun" size={14} /> {tr("SettingsScreen1244")}
                        </button>
                      </div>
                    </div>

                    <div className="settings-row">
                      <div>
                        <div className="setting-title">{tr("SettingsScreen1259")}</div>
                        <div className="muted small">{tr("SettingsScreen1260")}</div>
                      </div>
                      <button
                        type="button"
                        role="switch"
                        aria-checked={notifySound}
                        className={`switch ${notifySound ? "on" : ""}`}
                        onClick={() => {
                          if (!notifySound) hintIncoming();
                          onNotify(!notifySound);
                        }}
                      >
                        <span className="switch-knob" />
                      </button>
                    </div>

                    {platform === "android" && <UnifiedPushSettings />}

                    <div className="settings-row">
                      <div>
                        <div className="setting-title">{tr("SettingsScreen1261")}</div>
                        <div className="muted small">
                          {tr("SettingsScreen1262")}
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

                    {platform === "web" && (
                      <div className="settings-row">
                        <div>
                          <div className="setting-title">{tr("SettingsScreen1263")}</div>
                          <div className="muted small">
                            {webPush?.status === "subscribed"
                              ? tr("SettingsScreen1264")
                              : webPush?.iosNeedsInstall
                                ? tr("SettingsScreen1265")
                                : webPush?.status === "denied"
                                  ? tr("SettingsScreen1266")
                                  : webPush?.status === "unsupported"
                                    ? tr("SettingsScreen1267")
                                    : tr("SettingsScreen1268")}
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
                          {webPushBusy ? "…" : webPush?.status === "subscribed" ? tr("BridgeSettings152") : tr("SecuritySettings1031")}
                        </button>
                      </div>
                    )}

                    {webPushError && <div className="login-error">{webPushError}</div>}

                    {platform === "web" && webPushDiag && (
                      <div className="settings-row">
                        <div className="muted small">
                          {tr("SettingsScreen1269")}{" "}
                          {webPushDiag.permission === "granted"
                            ? tr("SettingsScreen1270")
                            : webPushDiag.permission === "denied"
                              ? tr("SettingsScreen1271")
                              : tr("SettingsScreen1272")}
                          {" · "}
                          {tr("SettingsScreen1273")} {webPushDiag.subscribed ? tr("SettingsScreen1274") : tr("SettingsScreen1275")}
                          {" · "}
                          {tr("SettingsScreen1276")}{" "}
                          {webPushDiag.serverEnabled === null
                            ? tr("SettingsScreen1277")
                            : webPushDiag.serverEnabled
                              ? tr("SettingsScreen1278")
                              : tr("SettingsScreen1279")}
                          {" · "}
                          {webPushDiag.standalone ? tr("SettingsScreen1280") : tr("SettingsScreen1281")}
                        </div>
                      </div>
                    )}

                    {(platform === "web" || platform === "android") && (
                      <div className="settings-row">
                        <div className="muted small">
                          {testInfo || tr("SettingsScreen1282")}
                        </div>
                        <button
                          type="button"
                          className="ghost small-btn"
                          onClick={() => void sendTestNotification()}
                        >
                          {tr("SettingsScreen1283")}
                        </button>
                      </div>
                    )}
                  </div>
                  {settingsError && <div className="login-error">{settingsError}</div>}
                  {isWindowsDesktop(platform) && <SettingsLinks category={category} open={openPage} />}
                </>
              )}
              {category === "appearance" && page === "unified-push" && platform === "android" && (
                <UnifiedPushSettings />
              )}
              {page === "window" && isWindowsDesktop(platform) && (
                <div className="card">
                  <div className="settings-row">
                    <div>
                      <div className="setting-title">{tr("SettingsScreen1284")}</div>
                      <div className="muted small">
                        {tr("SettingsScreen1285")}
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
                      <div className="setting-title">{tr("SettingsScreen1286")}</div>
                      <div className="muted small">
                        {tr("SettingsScreen1287")}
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
                      <div className="setting-title">{tr("SettingsScreen1288")}</div>
                      <div className="muted small">
                        {tr("SettingsScreen1289")}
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
                      <div className="setting-title">{tr("SettingsScreen1290")}</div>
                      <div className="muted small">{tr("SettingsScreen1291")}</div>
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
                  {settingsError && <div className="login-error">{settingsError}</div>}
                </div>
              )}
              {category === "storage" && (
                <StorageSettings
                  stats={stats}
                  onClearFiltered={onClearFiltered}
                  onClearAll={onClear}
                  cleanup={page === "cleanup"}
                  onCleanup={() => openPage("cleanup")}
                >
                  <div className="slider-head">
                    <span>{tr("SettingsScreen1292")}</span>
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
                    {tr("SettingsScreen1293")}
                  </p>
                </StorageSettings>
              )}
              {category === "calls" && (
                <>
                  <PermissionPanel />
                  <IncomingWarning />
                  <AudioSettingsCard />
                  <p className="muted small">{tr("SettingsScreen1294")}</p>
                </>
              )}
              {category === "home" && desktop && (
                <LocalServerPanel
                  isAdmin={admin}
                  internet={page === "internet"}
                  onInternet={() => openPage("internet")}
                  onMedia={() => navigate({ category: "admin", page: "media" })}
                />
              )}
              {category === "admin" && me?.is_server_admin && (
                <AdminNodePack
                  platform={platform}
                  role="admin"
                  meId={me.id}
                  tab={page || "branding"}
                  onTab={openPage}
                  pane={route?.pane}
                  onPane={(pane) => navigate({ category, page, pane })}
                />
              )}
              {category === "about" && !page && (
                <>
                  <UpdateSettings />
                  <SettingsLinks category={category} open={openPage} reader={reader} />
                  <BoostyPerksCard />
                </>
              )}
              {page === "perks" && me && <PerkSettings key={me.id} me={me} onUpdate={onPerkUpdate} />}
              {page === "feedback" && <FeedbackCard />}
              {page === "logs" && <DiagnosticsPanel />}
              {page === "developerInbox" && reader && <DeveloperInbox key={scope} />}
            </div>
          </div>
        )}
      </div>
    </div>
  );
}
