import { useCallback, useEffect, useState } from "react";
import { invoke } from "../bridge";
import QRCode from "qrcode";
import { recoveryWarning } from "../ratchet";
import type {
  AccountSnapshotData,
  BackupCodesResponse,
  IdentityStatus,
  MigrateInResponse,
  MigrateOutResponse,
  MigrationCert,
  MigrationNodeStatus,
  MigrationPeerHint,
  PortableIdentityRoot,
  ProfileInfo,
  SecurityStatus,
  TotpEnableResponse,
  TotpSetupResponse,
} from "../types";
import { parseNodeAddress, verifyNodeInfoPayload } from "../nodeSetup";
import { errorMessage } from "../errorText";
import Icon from "./Icon";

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

async function copyText(value: string): Promise<boolean> {
  try {
    await navigator.clipboard.writeText(value);
    return true;
  } catch {
    return false;
  }
}

/** Small reusable modal that asks for the current password. */
function PasswordPrompt({
  title,
  description,
  submitLabel,
  danger,
  onClose,
  onConfirm,
}: {
  title: string;
  description: string;
  submitLabel: string;
  danger?: boolean;
  onClose: () => void;
  onConfirm: (password: string) => Promise<void>;
}) {
  const [password, setPassword] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  async function submit(event: React.FormEvent) {
    event.preventDefault();
    if (!password) {
      setError("Введите текущий пароль");
      return;
    }
    setBusy(true);
    setError(null);
    try {
      await onConfirm(password);
    } catch (err) {
      setError(errorMessage(err));
    } finally {
      setBusy(false);
    }
  }

  return (
    <div
      className="modal-backdrop"
      role="dialog"
      aria-modal="true"
      aria-label={title}
      onClick={(event) => {
        if (event.target === event.currentTarget && !busy) onClose();
      }}
    >
      <form className="modal" onSubmit={submit}>
        <div className="modal-head">
          <h3>{title}</h3>
          <button type="button" className="icon" onClick={onClose} disabled={busy}>
            <Icon name="x" size={18} />
          </button>
        </div>
        <p className="muted small">{description}</p>
        <label className="field">
          <span className="muted small">Текущий пароль</span>
          <input
            autoFocus
            type="password"
            value={password}
            onChange={(event) => setPassword(event.target.value)}
            autoComplete="current-password"
          />
        </label>
        {error && <div className="login-error">{error}</div>}
        <div className="modal-actions">
          <button type="button" onClick={onClose} disabled={busy}>
            Отмена
          </button>
          <button
            type="submit"
            className={danger ? "danger" : "primary"}
            disabled={busy}
          >
            {busy ? "Проверяем…" : submitLabel}
          </button>
        </div>
      </form>
    </div>
  );
}

/** One-time list of backup codes with an explicit “I saved them” gate. */
function BackupCodesModal({
  codes,
  title,
  onClose,
}: {
  codes: string[];
  title: string;
  onClose: () => void;
}) {
  const [saved, setSaved] = useState(false);
  const [copied, setCopied] = useState(false);
  return (
    <div className="modal-backdrop" role="dialog" aria-modal="true" aria-label={title}>
      <div className="modal">
        <div className="modal-head">
          <h3>{title}</h3>
        </div>
        <p className="muted small">
          Каждый код одноразовый. Сохраните их в надёжном месте — больше мы их не покажем.
          Подойдёт и один код из списка, если телефон с аутентификатором недоступен.
        </p>
        <div className="backup-codes mono">
          {codes.map((code) => (
            <span key={code}>{code}</span>
          ))}
        </div>
        <div className="modal-actions">
          <button
            type="button"
            className="ghost"
            onClick={async () => setCopied(await copyText(codes.join("\n")))}
          >
            {copied ? "Скопировано" : "Скопировать"}
          </button>
        </div>
        <label className="checkbox-row">
          <input
            type="checkbox"
            checked={saved}
            onChange={(event) => setSaved(event.target.checked)}
          />
          <span>Я сохранил резервные коды</span>
        </label>
        <div className="modal-actions">
          <button type="button" className="primary" disabled={!saved} onClick={onClose}>
            Готово
          </button>
        </div>
      </div>
    </div>
  );
}

/** Confirmation for switching the recovery mode (needs the current password). */
function ModeChangeModal({
  toStrict,
  onClose,
  onDone,
}: {
  toStrict: boolean;
  onClose: () => void;
  onDone: (status: SecurityStatus) => void;
}) {
  const [ack, setAck] = useState(false);
  const [password, setPassword] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  async function submit(event: React.FormEvent) {
    event.preventDefault();
    if (!password) {
      setError("Введите текущий пароль");
      return;
    }
    setBusy(true);
    setError(null);
    try {
      const status = await invoke<SecurityStatus>("set_recovery_mode", {
        strict: toStrict,
        currentPassword: password,
      });
      onDone(status);
    } catch (err) {
      setError(errorMessage(err));
    } finally {
      setBusy(false);
    }
  }

  return (
    <div
      className="modal-backdrop"
      role="dialog"
      aria-modal="true"
      aria-label="Режим восстановления"
      onClick={(event) => {
        if (event.target === event.currentTarget && !busy) onClose();
      }}
    >
      <form className="modal" onSubmit={submit}>
        <div className="modal-head">
          <h3>
            {toStrict
              ? "Максимальная приватность переписок"
              : "Вернуть обычный режим"}
          </h3>
          <button type="button" className="icon" onClick={onClose} disabled={busy}>
            <Icon name="x" size={18} />
          </button>
        </div>
        {toStrict ? (
          <div className="notice warning">
            <strong>Сервер удалит копию ключей переписки.</strong>
            <span>
              После сброса пароля история откроется только на устройстве, где она уже
              есть, или после ввода личного ключа восстановления. Администратор сервера
              помочь не сможет.
            </span>
            <span>Новые сообщения продолжат работать как обычно.</span>
          </div>
        ) : (
          <p className="muted small">
            В обычном режиме (server) устройство снова сможет загрузить резервную копию секрета.
            Узел может её расшифровать. На новом устройстве восстановление истории зависит от
            наличия подходящей копии и сохранённых сообщений.
          </p>
        )}
        {toStrict && (
          <label className="checkbox-row">
            <input
              type="checkbox"
              checked={ack}
              onChange={(event) => setAck(event.target.checked)}
            />
            <span>Я понимаю и принимаю риск</span>
          </label>
        )}
        <label className="field">
          <span className="muted small">Текущий пароль</span>
          <input
            type="password"
            value={password}
            onChange={(event) => setPassword(event.target.value)}
            autoComplete="current-password"
          />
        </label>
        {error && <div className="login-error">{error}</div>}
        <div className="modal-actions">
          <button type="button" onClick={onClose} disabled={busy}>
            Отмена
          </button>
          <button type="submit" className="primary" disabled={busy || (toStrict && !ack)}>
            {busy
              ? "Сохраняем…"
              : toStrict
                ? "Включить максимальную приватность"
                : "Вернуть обычный режим"}
          </button>
        </div>
      </form>
    </div>
  );
}

function downloadTextFile(filename: string, content: string): void {
  const url = URL.createObjectURL(new Blob([content], { type: "application/json" }));
  const anchor = document.createElement("a");
  anchor.href = url;
  anchor.download = filename;
  document.body.appendChild(anchor);
  anchor.click();
  anchor.remove();
  window.setTimeout(() => URL.revokeObjectURL(url), 1000);
}

function migrationStatusLabel(status: string): string {
  if (status === "confirmed") return "подтверждено";
  if (status === "queued") return "в очереди на доставку";
  if (status === "rejected") return "отклонено узлом";
  if (status === "failed") return "ошибка доставки";
  return status;
}

function MigrationNodeList({ nodes }: { nodes: MigrationNodeStatus[] }) {
  if (nodes.length === 0) return null;
  return (
    <ul className="migration-node-list">
      {nodes.map((node) => (
        <li key={node.node_id}>
          <span>{node.node_name || node.node_id}</span>
          <span
            className={`security-badge ${node.status === "confirmed" ? "on" : "off"}`}
            title={node.message ?? undefined}
          >
            {migrationStatusLabel(node.status)}
            {node.message ? `: ${node.message}` : ""}
          </span>
        </li>
      ))}
    </ul>
  );
}

/** Encrypted portable account snapshot: password or recovery key. */
function SnapshotExportModal({
  onClose,
  onDone,
}: {
  onClose: () => void;
  onDone: () => void;
}) {
  const [mode, setMode] = useState<"password" | "recovery">("password");
  const [secret, setSecret] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  async function submit(event: React.FormEvent) {
    event.preventDefault();
    setError(null);
    if (!secret.trim()) {
      setError(mode === "password" ? "Введите пароль" : "Введите ключ восстановления");
      return;
    }
    if (mode === "password" && secret.length < 8) {
      setError("Пароль должен быть не короче 8 символов");
      return;
    }
    setBusy(true);
    try {
      const content =
        mode === "password"
          ? await invoke<string>("export_account_snapshot", { password: secret })
          : await invoke<string>("export_account_snapshot_with_recovery_key", {
              recoveryKey: secret.trim(),
            });
      downloadTextFile("svyaz-account-snapshot.json", content);
      onDone();
    } catch (err) {
      setError(errorMessage(err));
    } finally {
      setBusy(false);
    }
  }

  return (
    <div
      className="modal-backdrop"
      role="dialog"
      aria-modal="true"
      aria-label="Экспорт снимка аккаунта"
      onClick={(event) => {
        if (event.target === event.currentTarget && !busy) onClose();
      }}
    >
      <form className="modal" onSubmit={submit}>
        <div className="modal-head">
          <h3>Сохранить зашифрованный снимок</h3>
          <button type="button" className="icon" onClick={onClose} disabled={busy}>
            <Icon name="x" size={18} />
          </button>
        </div>
        <p className="muted small">
          Снимок содержит корневой ключ личности, устройство, принятые контакты с
          закреплёнными ключами и федеративные группы. Файл зашифрован Argon2id + AEAD
          и без пароля бесполезен.
        </p>
        <div className="segmented" role="group" aria-label="Способ шифрования">
          <button
            type="button"
            className={mode === "password" ? "active" : ""}
            onClick={() => setMode("password")}
          >
            Пароль
          </button>
          <button
            type="button"
            className={mode === "recovery" ? "active" : ""}
            onClick={() => setMode("recovery")}
          >
            Ключ восстановления
          </button>
        </div>
        <label className="field">
          <span className="muted small">
            {mode === "password" ? "Пароль шифрования (минимум 8 символов)" : "Личный ключ восстановления"}
          </span>
          <input
            autoFocus
            type={mode === "password" ? "password" : "text"}
            value={secret}
            onChange={(event) => setSecret(event.target.value)}
            autoComplete="new-password"
            spellCheck={false}
          />
        </label>
        {error && <div className="login-error">{error}</div>}
        <div className="modal-actions">
          <button type="button" onClick={onClose} disabled={busy}>
            Отмена
          </button>
          <button type="submit" className="primary" disabled={busy}>
            {busy ? "Шифруем…" : "Скачать снимок"}
          </button>
        </div>
      </form>
    </div>
  );
}

/** Import an encrypted snapshot into the current profile. */
function SnapshotImportModal({
  onClose,
  onDone,
}: {
  onClose: () => void;
  onDone: (snapshot: AccountSnapshotData) => void;
}) {
  const [mode, setMode] = useState<"password" | "recovery">("password");
  const [secret, setSecret] = useState("");
  const [fileText, setFileText] = useState("");
  const [fileName, setFileName] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  async function pickFile(event: React.ChangeEvent<HTMLInputElement>) {
    const file = event.target.files?.[0];
    if (!file) return;
    try {
      setFileName(file.name);
      setFileText(await file.text());
      setError(null);
    } catch (err) {
      setError(errorMessage(err));
    }
  }

  async function submit(event: React.FormEvent) {
    event.preventDefault();
    setError(null);
    if (!fileText.trim()) {
      setError("Выберите файл снимка");
      return;
    }
    if (!secret.trim()) {
      setError(mode === "password" ? "Введите пароль" : "Введите ключ восстановления");
      return;
    }
    setBusy(true);
    try {
      const snapshot =
        mode === "password"
          ? await invoke<AccountSnapshotData>("import_account_snapshot", {
              file: fileText,
              password: secret,
            })
          : await invoke<AccountSnapshotData>("import_account_snapshot_with_recovery_key", {
              file: fileText,
              recoveryKey: secret.trim(),
            });
      onDone(snapshot);
    } catch (err) {
      setError(errorMessage(err));
    } finally {
      setBusy(false);
    }
  }

  return (
    <div
      className="modal-backdrop"
      role="dialog"
      aria-modal="true"
      aria-label="Импорт снимка аккаунта"
      onClick={(event) => {
        if (event.target === event.currentTarget && !busy) onClose();
      }}
    >
      <form className="modal" onSubmit={submit}>
        <div className="modal-head">
          <h3>Импортировать снимок</h3>
          <button type="button" className="icon" onClick={onClose} disabled={busy}>
            <Icon name="x" size={18} />
          </button>
        </div>
        <p className="muted small">
          Корневой ключ личности, устройство, контакты и подсказки узлов из снимка
          восстановятся на этом устройстве.
        </p>
        <label className="field">
          <span className="muted small">Файл снимка</span>
          <input
            type="file"
            accept=".json,.svyazsnapshot,application/json"
            onChange={(event) => void pickFile(event)}
          />
          {fileName && <span className="muted small">{fileName}</span>}
        </label>
        <div className="segmented" role="group" aria-label="Способ расшифровки">
          <button
            type="button"
            className={mode === "password" ? "active" : ""}
            onClick={() => setMode("password")}
          >
            Пароль
          </button>
          <button
            type="button"
            className={mode === "recovery" ? "active" : ""}
            onClick={() => setMode("recovery")}
          >
            Ключ восстановления
          </button>
        </div>
        <label className="field">
          <span className="muted small">
            {mode === "password" ? "Пароль шифрования" : "Личный ключ восстановления"}
          </span>
          <input
            type={mode === "password" ? "password" : "text"}
            value={secret}
            onChange={(event) => setSecret(event.target.value)}
            spellCheck={false}
          />
        </label>
        {error && <div className="login-error">{error}</div>}
        <div className="modal-actions">
          <button type="button" onClick={onClose} disabled={busy}>
            Отмена
          </button>
          <button type="submit" className="primary" disabled={busy}>
            {busy ? "Расшифровываем…" : "Импортировать"}
          </button>
        </div>
      </form>
    </div>
  );
}

type MigrationStep = "export" | "old_notify" | "switch" | "import" | "new_notify";

const MIGRATION_STEPS: { id: MigrationStep; title: string }[] = [
  { id: "export", title: "Снимок" },
  { id: "old_notify", title: "Старый узел" },
  { id: "switch", title: "Новый узел" },
  { id: "import", title: "Импорт" },
  { id: "new_notify", title: "Подтверждение" },
];

function MigrationWizardModal({
  onChangeNode,
  onClose,
  onNotice,
}: {
  onChangeNode: () => void;
  onClose: () => void;
  onNotice: (message: string) => void;
}) {
  const [step, setStep] = useState<MigrationStep>("export");
  const [snapshotSaved, setSnapshotSaved] = useState(false);
  const [snapshotImported, setSnapshotImported] = useState(false);
  const [showExport, setShowExport] = useState(false);
  const [showImport, setShowImport] = useState(false);

  const [oldUsername, setOldUsername] = useState("");
  const [oldAddress, setOldAddress] = useState("");
  const [oldNodeId, setOldNodeId] = useState("");
  const [oldNodeUrl, setOldNodeUrl] = useState("");
  const [oldFingerprint, setOldFingerprint] = useState("");
  const [oldChecking, setOldChecking] = useState(false);
  const [oldBusy, setOldBusy] = useState(false);
  const [oldError, setOldError] = useState<string | null>(null);
  const [oldStatuses, setOldStatuses] = useState<MigrationNodeStatus[]>([]);
  const [oldDone, setOldDone] = useState(false);

  const [newUsername, setNewUsername] = useState("");
  const [newAddress, setNewAddress] = useState("");
  const [newNodeId, setNewNodeId] = useState("");
  const [newNodeUrl, setNewNodeUrl] = useState("");
  const [newFingerprint, setNewFingerprint] = useState("");
  const [newBusy, setNewBusy] = useState(false);
  const [newError, setNewError] = useState<string | null>(null);
  const [newStatuses, setNewStatuses] = useState<MigrationNodeStatus[]>([]);
  const [newDone, setNewDone] = useState(false);

  async function resolveNode(address: string) {
    const url = parseNodeAddress(address.trim());
    if (!url) throw new Error("Не удалось разобрать адрес узла (нужен https://…)");
    // The PWA CSP only allows same-origin fetches, so the node info is fetched
    // through our authenticated server proxy and verified locally here.
    const raw = await invoke<unknown>("probe_migration_node", { url });
    const info = await verifyNodeInfoPayload(url, raw);
    return { url, info };
  }

  async function checkOldNode() {
    setOldChecking(true);
    setOldError(null);
    setOldDone(false);
    try {
      const { url, info } = await resolveNode(oldAddress);
      setOldNodeId(info.node_id);
      setOldNodeUrl(url);
      setOldFingerprint(info.fingerprint);
    } catch (err) {
      setOldNodeId("");
      setOldFingerprint("");
      setOldError(errorMessage(err));
    } finally {
      setOldChecking(false);
    }
  }

  async function notifyOldNode() {
    setOldBusy(true);
    setOldError(null);
    try {
      let nodeId = oldNodeId;
      let nodeUrl = oldNodeUrl;
      if (!nodeId) {
        const resolved = await resolveNode(oldAddress);
        nodeId = resolved.info.node_id;
        nodeUrl = resolved.url;
        setOldNodeId(nodeId);
        setOldNodeUrl(nodeUrl);
        setOldFingerprint(resolved.info.fingerprint);
      }
      const username = oldUsername.trim();
      if (!username) throw new Error("Укажите никнейм на новом узле");
      const cert = await invoke<MigrationCert>("issue_migration_cert", {
        newUsername: username,
        newNodeId: nodeId,
        newNodeUrl: nodeUrl,
      });
      const result = await invoke<MigrateOutResponse>("account_migrate_out", { cert });
      setOldStatuses(result.notified_nodes);
      setOldDone(true);
      onNotice("Старый узел подписал и разослал сертификат переезда");
    } catch (err) {
      setOldError(errorMessage(err));
    } finally {
      setOldBusy(false);
    }
  }

  async function loadCurrentNode() {
    setNewError(null);
    try {
      const profile = await invoke<ProfileInfo>("engine_info");
      setNewUsername(profile.username ?? "");
      setNewAddress(profile.server_url);
      const { url, info } = await resolveNode(profile.server_url);
      setNewNodeId(info.node_id);
      setNewNodeUrl(url);
      setNewFingerprint(info.fingerprint);
    } catch (err) {
      setNewError(errorMessage(err));
    }
  }

  async function notifyNewNode() {
    setNewBusy(true);
    setNewError(null);
    try {
      let nodeId = newNodeId;
      let nodeUrl = newNodeUrl;
      if (!nodeId) {
        const { url, info } = await resolveNode(newAddress);
        nodeId = info.node_id;
        nodeUrl = url;
        setNewNodeId(nodeId);
        setNewNodeUrl(nodeUrl);
        setNewFingerprint(info.fingerprint);
      }
      const username = newUsername.trim();
      if (!username) throw new Error("Укажите никнейм на новом узле");
      const cert = await invoke<MigrationCert>("issue_migration_cert", {
        newUsername: username,
        newNodeId: nodeId,
        newNodeUrl: nodeUrl,
      });
      const peers = await invoke<MigrationPeerHint[]>("migration_peer_hints");
      const result = await invoke<MigrateInResponse>("account_migrate_in", {
        cert,
        peers,
      });
      setNewStatuses(result.notified_nodes);
      setNewDone(true);
      onNotice("Новый узел подтвердил переезд и уведомил пиров");
    } catch (err) {
      setNewError(errorMessage(err));
    } finally {
      setNewBusy(false);
    }
  }

  const stepIndex = MIGRATION_STEPS.findIndex((item) => item.id === step);

  return (
    <>
      <div
        className="modal-backdrop"
        role="dialog"
        aria-modal="true"
        aria-label="Переезд на другой узел"
        onClick={(event) => {
          if (event.target === event.currentTarget) onClose();
        }}
      >
        <div className="modal migration-wizard">
          <div className="modal-head">
            <h3>Переезд на другой узел</h3>
            <button type="button" className="icon" onClick={onClose}>
              <Icon name="x" size={18} />
            </button>
          </div>
          <div className="migration-steps" role="tablist" aria-label="Шаги переезда">
            {MIGRATION_STEPS.map((item, index) => (
              <button
                key={item.id}
                type="button"
                role="tab"
                aria-selected={item.id === step}
                className={`migration-step${item.id === step ? " active" : ""}${index < stepIndex ? " done" : ""}`}
                onClick={() => {
                  setStep(item.id);
                  if (item.id === "new_notify") void loadCurrentNode();
                }}
              >
                <span>{index + 1}</span>
                {item.title}
              </button>
            ))}
          </div>

          {step === "export" && (
            <div className="migration-pane">
              <p className="muted small">
                Сначала сохраните зашифрованный снимок аккаунта. Он перенесёт корневой
                ключ личности, устройство, контакты и группы на новый узел.
              </p>
              <div className="modal-actions">
                <button
                  type="button"
                  className="primary"
                  onClick={() => setShowExport(true)}
                >
                  {snapshotSaved ? "Сохранить ещё раз" : "Сохранить паролем или ключом"}
                </button>
              </div>
              {snapshotSaved && (
                <div className="security-status-row">
                  <span className="security-badge on">Снимок сохранён</span>
                </div>
              )}
              <div className="modal-actions">
                <button
                  type="button"
                  className="primary"
                  disabled={!snapshotSaved}
                  onClick={() => setStep("old_notify")}
                >
                  Далее
                </button>
              </div>
            </div>
          )}

          {step === "old_notify" && (
            <div className="migration-pane">
              <p className="muted small">
                Пока старый узел доступен, подпишите сертификат переезда и отправьте его
                старому узлу — он уведомит пиров. Если старый узел уже недоступен
                (аварийное восстановление), этот шаг можно пропустить.
              </p>
              <label className="field">
                <span className="muted small">Никнейм на новом узле</span>
                <input
                  value={oldUsername}
                  onChange={(event) => setOldUsername(event.target.value)}
                  placeholder="alice"
                  spellCheck={false}
                />
              </label>
              <label className="field">
                <span className="muted small">Адрес нового узла</span>
                <input
                  value={oldAddress}
                  onChange={(event) => {
                    setOldAddress(event.target.value);
                    setOldNodeId("");
                    setOldFingerprint("");
                    setOldDone(false);
                  }}
                  placeholder="https://new-node.example"
                  spellCheck={false}
                />
              </label>
              <div className="modal-actions">
                <button
                  type="button"
                  className="ghost small-btn"
                  disabled={oldChecking || oldBusy}
                  onClick={() => void checkOldNode()}
                >
                  {oldChecking ? "Проверяем…" : "Проверить подпись узла"}
                </button>
              </div>
              {oldNodeId && (
                <div className="node-fingerprint-row">
                  <span className="muted small">Узел проверен</span>
                  <span className="node-fingerprint">{oldFingerprint}</span>
                </div>
              )}
              {oldError && <div className="login-error">{oldError}</div>}
              {oldDone && <MigrationNodeList nodes={oldStatuses} />}
              <div className="modal-actions">
                <button
                  type="button"
                  disabled={oldBusy}
                  onClick={() => setStep("switch")}
                >
                  Пропустить
                </button>
                <button
                  type="button"
                  className="primary"
                  disabled={oldBusy}
                  onClick={() => void notifyOldNode()}
                >
                  {oldBusy ? "Подписываем…" : "Подписать и уведомить"}
                </button>
              </div>
              <div className="modal-actions">
                <button type="button" className="primary" onClick={() => setStep("switch")}>
                  Далее
                </button>
              </div>
            </div>
          )}

          {step === "switch" && (
            <div className="migration-pane">
              <p className="muted small">
                Подключитесь к новому узлу и при создании аккаунта откройте
                «Переезжаю с другого узла — импортировать снимок» (или импортируйте
                снимок до входа). После входа снова откройте этот раздел и перейдите
                к шагу «Импорт».
              </p>
              <div className="notice warning">
                <span>
                  Смена узла завершит текущую сессию. Снимок и корневой ключ остаются на
                  этом устройстве.
                </span>
              </div>
              <div className="modal-actions">
                <button type="button" onClick={() => setStep("import")}>
                  Далее
                </button>
                <button type="button" className="primary" onClick={onChangeNode}>
                  Сменить узел
                </button>
              </div>
            </div>
          )}

          {step === "import" && (
            <div className="migration-pane">
              <p className="muted small">
                Импортируйте сохранённый снимок на новом узле. Это восстановит сведения о
                прежнем аккаунте и подсказки узлов для уведомления пиров.
              </p>
              <div className="modal-actions">
                <button
                  type="button"
                  className="primary"
                  onClick={() => setShowImport(true)}
                >
                  {snapshotImported ? "Импортировать другой снимок" : "Импортировать снимок"}
                </button>
              </div>
              {snapshotImported && (
                <div className="security-status-row">
                  <span className="security-badge on">Снимок применён</span>
                </div>
              )}
              <div className="modal-actions">
                <button
                  type="button"
                  className="primary"
                  disabled={!snapshotImported}
                  onClick={() => {
                    setStep("new_notify");
                    void loadCurrentNode();
                  }}
                >
                  Далее
                </button>
              </div>
            </div>
          )}

          {step === "new_notify" && (
            <div className="migration-pane">
              <p className="muted small">
                Подпишите сертификат переезда корневым ключом личности и подтвердите его на
                новом узле. Новый узел разошлёт его известным пирам.
              </p>
              <label className="field">
                <span className="muted small">Никнейм на новом узле</span>
                <input
                  value={newUsername}
                  onChange={(event) => setNewUsername(event.target.value)}
                  spellCheck={false}
                />
              </label>
              <label className="field">
                <span className="muted small">Адрес нового узла</span>
                <input
                  value={newAddress}
                  readOnly
                  spellCheck={false}
                />
              </label>
              {newNodeId && (
                <div className="node-fingerprint-row">
                  <span className="muted small">Новый узел</span>
                  <span className="node-fingerprint">{newFingerprint || newNodeId}</span>
                </div>
              )}
              {newError && <div className="login-error">{newError}</div>}
              {newDone && <MigrationNodeList nodes={newStatuses} />}
              <div className="modal-actions">
                <button
                  type="button"
                  disabled={newBusy}
                  onClick={onClose}
                >
                  Закрыть
                </button>
                <button
                  type="button"
                  className="primary"
                  disabled={newBusy}
                  onClick={() => void notifyNewNode()}
                >
                  {newBusy ? "Подтверждаем…" : "Подписать и подтвердить"}
                </button>
              </div>
            </div>
          )}
        </div>
      </div>
      {showExport && (
        <SnapshotExportModal
          onClose={() => setShowExport(false)}
          onDone={() => {
            setShowExport(false);
            setSnapshotSaved(true);
          }}
        />
      )}
      {showImport && (
        <SnapshotImportModal
          onClose={() => setShowImport(false)}
          onDone={() => {
            setShowImport(false);
            setSnapshotImported(true);
          }}
        />
      )}
    </>
  );
}

function PortableIdentityCard({ onChangeNode }: { onChangeNode: () => void }) {
  const [root, setRoot] = useState<PortableIdentityRoot | null>(null);
  const [status, setStatus] = useState<IdentityStatus | null>(null);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const [copied, setCopied] = useState(false);
  const [bindBusy, setBindBusy] = useState(false);
  const [exportOpen, setExportOpen] = useState(false);
  const [importOpen, setImportOpen] = useState(false);
  const [wizardOpen, setWizardOpen] = useState(false);

  const load = useCallback(async () => {
    try {
      const nextRoot = await invoke<PortableIdentityRoot>("portable_identity_root");
      setRoot(nextRoot);
      try {
        setStatus(await invoke<IdentityStatus>("identity_status"));
      } catch {
        setStatus(null);
      }
      setLoadError(null);
    } catch (err) {
      setLoadError(errorMessage(err));
    }
  }, []);

  useEffect(() => {
    void load();
  }, [load]);

  async function bind() {
    setBindBusy(true);
    setLoadError(null);
    try {
      const next = await invoke<IdentityStatus>("bind_identity");
      setStatus(next);
      setNotice("Переносимая личность привязана к аккаунту");
    } catch (err) {
      setLoadError(errorMessage(err));
    } finally {
      setBindBusy(false);
    }
  }

  const boundKey = status?.identity_pubkey ?? "";
  const boundOther = Boolean(boundKey && root && boundKey !== root.public_key);

  return (
    <>
      <div className="card">
        <div className="setting-title">Переносимая личность и переезд</div>
        <p className="muted small">
          Постоянный корневой ключ личности остаётся с вами при смене узла. Подписанный
          им сертификат доказывает собеседникам, что переезд совершили именно вы.
        </p>
        <div className="node-fingerprint-row">
          <span className="muted small">Отпечаток личности</span>
          <span className="node-fingerprint">
            {root ? `${root.fingerprint} · ${root.identity_id}` : "—"}
          </span>
          {root && (
            <button
              type="button"
              className="ghost small-btn"
              onClick={async () => setCopied(await copyText(root.fingerprint))}
            >
              {copied ? "Скопировано" : "Скопировать"}
            </button>
          )}
        </div>
        <div className="security-status-row">
          <span className="muted small">Привязка к аккаунту</span>
          {boundOther ? (
            <span className="security-badge off">Другой корневой ключ</span>
          ) : boundKey ? (
            <span className="security-badge on">Привязана</span>
          ) : status ? (
            <span className="security-badge off">Не привязана</span>
          ) : (
            <span className="security-badge off">Нет связи с узлом</span>
          )}
        </div>
        {status && status.migration_seq > 0 && (
          <p className="muted small">
            Переездов подтверждено: {status.migration_seq}
            {status.migrated_to ? ` · новый адрес: ${status.migrated_to}` : ""}
          </p>
        )}
        {boundOther && (
          <p className="muted small">
            Аккаунт уже привязан к другому корневому ключу. Импортируйте снимок прежнего
            аккаунта или войдите под правильным аккаунтом.
          </p>
        )}
        {loadError && <div className="login-error">{loadError}</div>}
        {notice && (
          <div className="settings-notice" role="status" onClick={() => setNotice(null)}>
            {notice}
          </div>
        )}
        <div className="modal-actions">
          {status && !boundKey && (
            <button
              type="button"
              className="primary"
              disabled={bindBusy}
              onClick={() => void bind()}
            >
              {bindBusy ? "Привязываем…" : "Привязать личность"}
            </button>
          )}
          <button type="button" className="ghost" disabled={boundOther} onClick={() => setExportOpen(true)}>
            Экспорт снимка
          </button>
          <button type="button" className="ghost" onClick={() => setImportOpen(true)}>
            Импорт снимка
          </button>
          <button
            type="button"
            className="primary"
            onClick={() => setWizardOpen(true)}
          >
            Переезд на другой узел
          </button>
        </div>
      </div>
      {exportOpen && (
        <SnapshotExportModal
          onClose={() => setExportOpen(false)}
          onDone={() => {
            setExportOpen(false);
            setNotice("Зашифрованный снимок сохранён");
          }}
        />
      )}
      {importOpen && (
        <SnapshotImportModal
          onClose={() => setImportOpen(false)}
          onDone={(snapshot) => {
            setImportOpen(false);
            setNotice(
              `Снимок импортирован: ${snapshot.old_username || "аккаунт"} · ${snapshot.old_node_id || "узел"}`,
            );
            void load();
          }}
        />
      )}
      {wizardOpen && (
        <MigrationWizardModal
          onChangeNode={() => {
            setWizardOpen(false);
            onChangeNode();
          }}
          onClose={() => {
            setWizardOpen(false);
            void load();
          }}
          onNotice={setNotice}
        />
      )}
    </>
  );
}

type Wizard =
  | { step: "password" }
  | {
      step: "scan";
      secret: string;
      otpauth: string;
      qr: string;
      code: string;
    }
  | { step: "codes"; codes: string[] };

export default function SecuritySettings({ onChangeNode, page }: { onChangeNode: () => void; page: string }) {
  const [status, setStatus] = useState<SecurityStatus | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);

  const [wizard, setWizard] = useState<Wizard | null>(null);
  const [wizardBusy, setWizardBusy] = useState(false);
  const [wizardError, setWizardError] = useState<string | null>(null);

  const [disablePrompt, setDisablePrompt] = useState(false);
  const [regenPrompt, setRegenPrompt] = useState(false);
  const [regenCodes, setRegenCodes] = useState<string[] | null>(null);

  const [keyPrompt, setKeyPrompt] = useState(false);
  const [newKey, setNewKey] = useState<string | null>(null);
  const [keySaved, setKeySaved] = useState(false);
  const [keyCopied, setKeyCopied] = useState(false);

  const [strictPrompt, setStrictPrompt] = useState<boolean | null>(null);
  const [deleteKeyPrompt, setDeleteKeyPrompt] = useState(false);

  const load = useCallback(async () => {
    try {
      setStatus(await invoke<SecurityStatus>("security_status"));
      setError(null);
    } catch (err) {
      setError(errorMessage(err));
    }
  }, []);

  useEffect(() => {
    void load();
  }, [load]);

  const totpEnabled = status?.totp_enabled ?? false;
  const strict = status?.backup_mode === "strict";
  const hasKey = status?.has_recovery_key ?? false;

  async function startTwoFactor(password: string) {
    const setup = await invoke<TotpSetupResponse>("totp_setup", {
      currentPassword: password,
    });
    const qr = await QRCode.toDataURL(setup.otpauth_url, {
      margin: 1,
      width: 240,
      errorCorrectionLevel: "M",
    });
    setWizard({ step: "scan", secret: setup.secret_base32, otpauth: setup.otpauth_url, qr, code: "" });
  }

  async function confirmTwoFactor(event: React.FormEvent) {
    event.preventDefault();
    if (wizard?.step !== "scan") return;
    setWizardBusy(true);
    setWizardError(null);
    try {
      const result = await invoke<TotpEnableResponse>("totp_enable", {
        code: wizard.code.trim(),
      });
      setWizard({ step: "codes", codes: result.backup_codes });
      await load();
    } catch (err) {
      setWizardError(errorMessage(err));
    } finally {
      setWizardBusy(false);
    }
  }

  async function disableTwoFactor(password: string) {
    await invoke("totp_disable", { currentPassword: password });
    setDisablePrompt(false);
    setNotice("Двухфакторная защита отключена");
    await load();
  }

  async function regenerateCodes(password: string) {
    const result = await invoke<BackupCodesResponse>("regenerate_backup_codes", {
      currentPassword: password,
    });
    setRegenPrompt(false);
    setRegenCodes(result.backup_codes);
    await load();
  }

  async function createRecoveryKey(password: string) {
    const key = await invoke<string>("create_recovery_key", {
      currentPassword: password,
    });
    setKeyPrompt(false);
    setNewKey(key);
    setKeySaved(false);
    setKeyCopied(false);
    await load();
  }

  async function deleteRecoveryKey(password: string) {
    await invoke("delete_recovery_key", { currentPassword: password });
    setDeleteKeyPrompt(false);
    setNotice("Ключ восстановления удалён");
    await load();
  }

  return (
    <>
      {page === "totp" && <div className="card">
        <p className="muted small">
          Дополнительный код из приложения-аутентификатора при входе. Даже если пароль
          узнают, без кода войти не получится.
        </p>
        <div className="security-status-row">
          <span className={`security-badge ${totpEnabled ? "on" : "off"}`}>
            {totpEnabled ? "Включена" : "Выключена"}
          </span>
          {totpEnabled && (
            <span className="muted small">
              Резервных кодов осталось: {status?.backup_codes_left ?? 0}
            </span>
          )}
        </div>
        {error && <div className="login-error">{error}</div>}
        {totpEnabled ? (
          <div className="modal-actions">
            <button type="button" className="ghost" onClick={() => setRegenPrompt(true)}>
              Новые резервные коды
            </button>
            <button type="button" className="ghost" onClick={() => setDisablePrompt(true)}>
              Отключить
            </button>
          </div>
        ) : (
          <button type="button" className="primary" onClick={() => setWizard({ step: "password" })}>
            Включить двухфакторную защиту
          </button>
        )}
      </div>}

      {page === "recovery" && <div className="card">
        <p className="muted small">{recoveryWarning}</p>
        {error && <div className="login-error">{error}</div>}
        <p className="muted small">
          {strict
            ? "Строгий режим (strict): загрузка копии секрета устройства отключена. Для доступа к истории после сброса пароля сохраните личный ключ или устройство с перепиской."
            : "Обычный режим (server): узел может расшифровать сохранённую копию секрета устройства. После сброса пароля на новом устройстве можно восстановить сообщения, если они сохранились и для них есть подходящие ключи."}
        </p>

        <div className="security-status-row">
          <span className="muted small">Личный ключ восстановления</span>
          <span className={`security-badge ${hasKey ? "on" : "off"}`}>
            {hasKey ? "Создан" : "Не создан"}
          </span>
        </div>
        {hasKey && (
          <p className="muted small">Создан: {formatDate(status?.recovery_key_created_at)}</p>
        )}
        <div className="modal-actions">
          <button type="button" className="ghost" onClick={() => setKeyPrompt(true)}>
            {hasKey ? "Пересоздать ключ" : "Создать ключ восстановления"}
          </button>
          {hasKey && (
            <button type="button" className="ghost" onClick={() => setDeleteKeyPrompt(true)}>
              Удалить ключ
            </button>
          )}
        </div>

        <div className="security-toggle-row">
          <div>
            <div>Максимальная приватность переписок</div>
            <p className="muted small">
              Сервер удалит копию ключей. Восстановление — только личным ключом или с
              доверенного устройства.
            </p>
          </div>
          <button
            type="button"
            role="switch"
            aria-checked={strict}
            className={`switch ${strict ? "on" : ""}`}
            disabled={!strict && !hasKey}
            onClick={() => {
              if (!strict && !hasKey) return;
              setStrictPrompt(!strict);
            }}
          >
            <span className="switch-knob" />
          </button>
        </div>
        {!strict && !hasKey && (
          <p className="muted small">
            Чтобы включить максимальную приватность, сначала создайте ключ восстановления.
          </p>
        )}
      </div>}

      {page === "identity" && <PortableIdentityCard onChangeNode={onChangeNode} />}

      {notice && (
        <div className="settings-notice" onClick={() => setNotice(null)} role="status">
          {notice}
        </div>
      )}

      {wizard?.step === "password" && (
        <PasswordPrompt
          title="Включение двухфакторной защиты"
          description="Подтвердите пароль, чтобы начать настройку. Затем отсканируйте QR-код приложением-аутентификатором."
          submitLabel="Продолжить"
          onClose={() => setWizard(null)}
          onConfirm={startTwoFactor}
        />
      )}

      {wizard?.step === "scan" && (
        <div className="modal-backdrop" role="dialog" aria-modal="true" aria-label="Настройка 2FA">
          <form className="modal" onSubmit={confirmTwoFactor}>
            <div className="modal-head">
              <h3>Подключите аутентификатор</h3>
              <button type="button" className="icon" onClick={() => setWizard(null)}>
                <Icon name="x" size={18} />
              </button>
            </div>
            <p className="muted small">
              Отсканируйте QR-код в Google Authenticator, Aegis, Microsoft Authenticator или
              другом приложении. Если камера недоступна, введите ключ вручную.
            </p>
            <div className="totp-qr">
              <img src={wizard.qr} alt="QR-код для аутентификатора" />
            </div>
            <div className="totp-secret">
              <code className="mono">{wizard.secret}</code>
              <button
                type="button"
                className="ghost small-btn"
                onClick={() => void copyText(wizard.secret)}
              >
                Скопировать
              </button>
            </div>
            <label className="field">
              <span className="muted small">Код из приложения</span>
              <input
                autoFocus
                value={wizard.code}
                onChange={(event) =>
                  setWizard({ ...wizard, code: event.target.value })
                }
                placeholder="123456"
                inputMode="numeric"
                autoComplete="one-time-code"
                spellCheck={false}
              />
            </label>
            {wizardError && <div className="login-error">{wizardError}</div>}
            <div className="modal-actions">
              <button type="button" onClick={() => setWizard(null)} disabled={wizardBusy}>
                Отмена
              </button>
              <button type="submit" className="primary" disabled={wizardBusy}>
                {wizardBusy ? "Проверяем…" : "Включить"}
              </button>
            </div>
          </form>
        </div>
      )}

      {wizard?.step === "codes" && (
        <BackupCodesModal
          title="Резервные коды"
          codes={wizard.codes}
          onClose={() => {
            setWizard(null);
            setNotice("Двухфакторная защита включена");
          }}
        />
      )}

      {disablePrompt && (
        <PasswordPrompt
          title="Отключение двухфакторной защиты"
          description="Без второго фактора вход будет защищён только паролем."
          submitLabel="Отключить"
          danger
          onClose={() => setDisablePrompt(false)}
          onConfirm={disableTwoFactor}
        />
      )}

      {regenPrompt && (
        <PasswordPrompt
          title="Новые резервные коды"
          description="Старые резервные коды перестанут работать."
          submitLabel="Создать коды"
          onClose={() => setRegenPrompt(false)}
          onConfirm={regenerateCodes}
        />
      )}

      {regenCodes && (
        <BackupCodesModal
          title="Новые резервные коды"
          codes={regenCodes}
          onClose={() => setRegenCodes(null)}
        />
      )}

      {keyPrompt && (
        <PasswordPrompt
          title="Ключ восстановления"
          description="Ключ создаётся на этом устройстве и показывается один раз. Он позволит вернуть доступ к переписке, даже если пароль будет сброшен."
          submitLabel="Создать ключ"
          onClose={() => setKeyPrompt(false)}
          onConfirm={createRecoveryKey}
        />
      )}

      {newKey && (
        <div className="modal-backdrop" role="dialog" aria-modal="true" aria-label="Ключ восстановления">
          <div className="modal">
            <div className="modal-head">
              <h3>Сохраните ключ восстановления</h3>
            </div>
            <p className="muted small">
              Запишите ключ на бумаге или в менеджере паролей. Мы не сможем показать его
              снова, а без него доступ к истории после сброса пароля не вернуть.
            </p>
            <div className="totp-secret">
              <code className="mono">{newKey}</code>
              <button
                type="button"
                className="ghost small-btn"
                onClick={async () => setKeyCopied(await copyText(newKey))}
              >
                {keyCopied ? "Скопировано" : "Скопировать"}
              </button>
            </div>
            <label className="checkbox-row">
              <input
                type="checkbox"
                checked={keySaved}
                onChange={(event) => setKeySaved(event.target.checked)}
              />
              <span>Я сохранил ключ в надёжном месте</span>
            </label>
            <div className="modal-actions">
              <button
                type="button"
                className="primary"
                disabled={!keySaved}
                onClick={() => {
                  setNewKey(null);
                  setNotice("Ключ восстановления создан");
                }}
              >
                Готово
              </button>
            </div>
          </div>
        </div>
      )}

      {strictPrompt !== null && (
        <ModeChangeModal
          toStrict={strictPrompt}
          onClose={() => setStrictPrompt(null)}
          onDone={(next) => {
            setStatus(next);
            setStrictPrompt(null);
            setNotice(
              next.backup_mode === "strict"
                ? "Включена максимальная приватность переписок"
                : "Снова включён обычный режим восстановления",
            );
            void load();
          }}
        />
      )}

      {deleteKeyPrompt && (
        <PasswordPrompt
          title="Удаление ключа восстановления"
          description="Без ключа восстановление после сброса пароля будет невозможно."
          submitLabel="Удалить ключ"
          danger
          onClose={() => setDeleteKeyPrompt(false)}
          onConfirm={deleteRecoveryKey}
        />
      )}
    </>
  );
}
