import { useEffect, useState } from "react";
import { invoke } from "../bridge";
import { recoveryWarning } from "../ratchet";
import type { RecoveryResultUi } from "../types";
import { useCooldown, waitLabel } from "./LoginScreen";
import Icon from "./Icon";

type Step = "choose" | "admin" | "key" | "result";

async function copyText(value: string): Promise<boolean> {
  try {
    await navigator.clipboard.writeText(value);
    return true;
  } catch {
    return false;
  }
}

/**
 * Password recovery.
 *
 * Two independent ways back into an account:
 *  • a one-time code issued by the server administrator, and
 *  • the personal recovery key the user saved when enabling “maximum privacy”.
 *
 * In the default privacy mode the administrator code also restores the chat
 * keys, so history opens even on a clean installation. In “maximum privacy”
 * mode the server has no key copy and the client warns about it explicitly.
 */
export default function ForgotPasswordModal({
  open,
  onClose,
  onRecovered,
  initialUsername,
}: {
  open: boolean;
  onClose: () => void;
  onRecovered: (result: RecoveryResultUi) => Promise<void> | void;
  initialUsername?: string;
}) {
  const [step, setStep] = useState<Step>("choose");
  const [username, setUsername] = useState("");
  const [code, setCode] = useState("");
  const [recoveryKey, setRecoveryKey] = useState("");
  const [newPassword, setNewPassword] = useState("");
  const [confirm, setConfirm] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [result, setResult] = useState<RecoveryResultUi | null>(null);
  const [keySaved, setKeySaved] = useState(false);
  const cooldown = useCooldown(error);

  useEffect(() => {
    if (!open) return;
    setStep("choose");
    setUsername(initialUsername ?? "");
    setCode("");
    setRecoveryKey("");
    setNewPassword("");
    setConfirm("");
    setBusy(false);
    setError(null);
    setResult(null);
    setKeySaved(false);
  }, [open, initialUsername]);

  useEffect(() => {
    if (!open) return;
    const onKey = (event: KeyboardEvent) => {
      if (event.key === "Escape" && !busy) onClose();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [open, onClose, busy]);

  if (!open) return null;

  async function submit(event: React.FormEvent) {
    event.preventDefault();
    const name = username.trim();
    if (!name) {
      setError("Введите никнейм");
      return;
    }
    if (newPassword.length < 8) {
      setError("Новый пароль должен содержать минимум 8 символов");
      return;
    }
    if (newPassword !== confirm) {
      setError("Пароли не совпадают");
      return;
    }
    if (step === "admin" && !code.trim()) {
      setError("Введите код от администратора");
      return;
    }
    if (step === "key" && !recoveryKey.trim()) {
      setError("Введите личный ключ восстановления");
      return;
    }
    setBusy(true);
    setError(null);
    try {
      const outcome =
        step === "admin"
          ? await invoke<RecoveryResultUi>("recover_with_admin_code", {
              username: name,
              code: code.trim(),
              newPassword,
            })
          : await invoke<RecoveryResultUi>("recover_with_key", {
              username: name,
              recoveryKey: recoveryKey.trim(),
              newPassword,
            });
      setResult(outcome);
      setStep("result");
      setKeySaved(false);
      setNewPassword("");
      setConfirm("");
    } catch (err) {
      setError(String(err));
    } finally {
      setBusy(false);
    }
  }

  async function finish() {
    if (result) await onRecovered(result);
    onClose();
  }

  return (
    <div
      className="modal-backdrop"
      role="dialog"
      aria-modal="true"
      aria-label="Восстановление доступа"
      onClick={(event) => {
        if (event.target === event.currentTarget && !busy && step !== "result") onClose();
      }}
    >
      <div className="modal recovery-modal">
        <div className="modal-head">
          <h3>Восстановление доступа</h3>
          {step !== "result" && (
            <button type="button" className="icon" onClick={onClose} disabled={busy}>
              <Icon name="x" size={18} />
            </button>
          )}
        </div>

        <p className="muted small">{recoveryWarning}</p>
        {step === "choose" && (
          <>
            <p className="muted small">
              Пароль восстановить нельзя, но доступ к аккаунту можно вернуть одним из двух
              способов. Администратор сервера выдаёт одноразовый код, а личный ключ
              восстановления вы сохраняете сами.
            </p>
            <button type="button" className="primary" onClick={() => setStep("admin")}>
              У меня есть код от администратора
            </button>
            <button type="button" onClick={() => setStep("key")}>
              У меня есть личный ключ восстановления
            </button>
            <p className="muted small">
              Переписка защищена шифрованием. В режиме максимальной приватности история
              открывается только с личным ключом или на доверенном устройстве.
            </p>
          </>
        )}

        {(step === "admin" || step === "key") && (
          <form onSubmit={submit} className="security-form">
            <p className="muted small">
              {step === "admin"
                ? "Введите одноразовый код, который выдал администратор сервера. Он действует 15 минут."
                : "Введите ключ восстановления из 8 групп вида XXXX-XXXX-… и задайте новый пароль."}
            </p>
            <label className="field">
              <span className="muted small">Никнейм</span>
              <input
                value={username}
                onChange={(event) => setUsername(event.target.value)}
                autoComplete="username"
                autoFocus={!username}
                spellCheck={false}
                autoCapitalize="none"
              />
            </label>
            {step === "admin" ? (
              <label className="field">
                <span className="muted small">Код восстановления</span>
                <input
                  value={code}
                  onChange={(event) => setCode(event.target.value)}
                  placeholder="XXXX-XXXX"
                  autoFocus
                  spellCheck={false}
                  autoCapitalize="characters"
                  autoComplete="one-time-code"
                />
              </label>
            ) : (
              <label className="field">
                <span className="muted small">Личный ключ восстановления</span>
                <input
                  value={recoveryKey}
                  onChange={(event) => setRecoveryKey(event.target.value)}
                  placeholder="XXXX-XXXX-XXXX-XXXX-…"
                  autoFocus
                  className="mono"
                  spellCheck={false}
                  autoCapitalize="characters"
                />
              </label>
            )}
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
                value={confirm}
                onChange={(event) => setConfirm(event.target.value)}
                autoComplete="new-password"
              />
            </label>
            {error && <div className="login-error">{error}</div>}
            <div className="modal-actions">
              <button type="button" onClick={() => setStep("choose")} disabled={busy}>
                Назад
              </button>
              <button type="submit" className="primary" disabled={busy || cooldown > 0}>
                {busy
                  ? "Восстанавливаем…"
                  : cooldown > 0
                    ? `Подождите ${waitLabel(cooldown)}`
                    : "Восстановить доступ"}
              </button>
            </div>
          </form>
        )}

        {step === "result" && result && (
          <>
            {result.restored_identity ? (
              <p className="muted small">
                Доступ восстановлен, ключи переписки на месте — история чатов откроется
                сразу.
              </p>
            ) : result.strict ? (
              <div className="notice warning">
                <strong>Максимальная приватность переписок включена.</strong>
                <span>
                  Сервер не хранит копию ключей, поэтому прошлая история откроется только на
                  устройстве, где она уже есть, или после ввода личного ключа восстановления.
                </span>
                <span>Новые сообщения будут защищены новым ключом устройства.</span>
              </div>
            ) : (
              <div className="notice warning">
                <strong>История недоступна.</strong>
                <span>
                  Серверная копия ключей не найдена. Аккаунт восстановлен, но старые
                  сообщения останутся закрытыми.
                </span>
              </div>
            )}
            {result.new_recovery_key && (
              <>
                <div className="notice warning">
                  <strong>Новый ключ восстановления</strong>
                  <span>
                    Старый ключ использован и больше не действует. Сохраните новый — без
                    него повторное восстановление будет невозможно.
                  </span>
                </div>
                <div className="totp-secret">
                  <code className="mono">{result.new_recovery_key}</code>
                  <button
                    type="button"
                    className="ghost small-btn"
                    onClick={() => void copyText(result.new_recovery_key ?? "")}
                  >
                    Скопировать
                  </button>
                </div>
                <label className="checkbox-row">
                  <input
                    type="checkbox"
                    checked={keySaved}
                    onChange={(event) => setKeySaved(event.target.checked)}
                  />
                  <span>Я сохранил новый ключ</span>
                </label>
              </>
            )}
            <div className="modal-actions">
              <button
                type="button"
                className="primary"
                disabled={!!result.new_recovery_key && !keySaved}
                onClick={() => void finish()}
              >
                {result.restored_identity ? "Продолжить" : "Начать с чистой историей"}
              </button>
            </div>
          </>
        )}
      </div>
    </div>
  );
}
