import { useCallback, useEffect, useState } from "react";
import { invoke } from "../bridge";
import QRCode from "qrcode";
import type {
  BackupCodesResponse,
  SecurityStatus,
  TotpEnableResponse,
  TotpSetupResponse,
} from "../types";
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
      setError(String(err));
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
      setError(String(err));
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
            Сервер снова будет хранить зашифрованную копию ключей, и восстановление
            после сброса пароля станет доступно на новом устройстве.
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

export default function SecuritySettings() {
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
      setError(String(err));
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
      setWizardError(String(err));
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
      <div className="card">
        <div className="setting-title">Двухфакторная защита</div>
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
      </div>

      <div className="card">
        <div className="setting-title">Восстановление доступа</div>
        <p className="muted small">
          {strict
            ? "Максимальная приватность: сервер не хранит копию ключей переписки. После сброса пароля историю откроет только личный ключ или устройство, где она уже есть."
            : "Обычный режим: сервер хранит зашифрованную копию ключей. После сброса пароля переписка восстановится даже на новом устройстве."}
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
      </div>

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
