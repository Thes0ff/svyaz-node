import { t as tr } from "../i18n.ts";
import { useEffect, useState } from "react";
import { invoke } from "../bridge";
import { saveRecoveryKey } from './SaveRecoveryKey';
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
  const [secondFactor, setSecondFactor] = useState("");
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
    setSecondFactor("");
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
      if (event.key === "Escape" && !busy && step !== "result") onClose();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [open, onClose, busy, step]);

  if (!open) return null;

  async function submit(event: React.FormEvent) {
    event.preventDefault();
    const name = username.trim();
    if (!name) {
      setError(tr("App27"));
      return;
    }
    if (newPassword.length < 8) {
      setError(tr("ForgotPasswordModal480"));
      return;
    }
    if (newPassword !== confirm) {
      setError(tr("App30"));
      return;
    }
    if (step === "admin" && !code.trim()) {
      setError(tr("ForgotPasswordModal481"));
      return;
    }
    if (step === "key" && !recoveryKey.trim()) {
      setError(tr("ForgotPasswordModal482"));
      return;
    }
    setBusy(true);
    setError(null);
    try {
      const savedKey = step === 'admin' ? null : await saveRecoveryKey('exchange');
      if (step !== 'admin' && !savedKey) return;
      const outcome =
        step === "admin"
          ? await invoke<RecoveryResultUi>("recover_with_admin_code", {
              username: name,
              code: code.trim(),
              newPassword,
            })
          : await invoke<RecoveryResultUi>("recover_with_key", {
              savedKey,
              username: name,
              recoveryKey: recoveryKey.trim(),
              secondFactor: secondFactor.trim(),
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
      aria-label={tr("ForgotPasswordModal483")}
      onClick={(event) => {
        if (event.target === event.currentTarget && !busy && step !== "result") onClose();
      }}
    >
      <div className="modal recovery-modal">
        <div className="modal-head">
          <h3>{tr("ForgotPasswordModal483")}</h3>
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
              {tr("ForgotPasswordModal484")}
            </p>
            <button type="button" className="primary" onClick={() => setStep("admin")}>
              {tr("ForgotPasswordModal485")}
            </button>
            <button type="button" onClick={() => setStep("key")}>
              {tr("ForgotPasswordModal486")}
            </button>
            <p className="muted small">
              {tr("ForgotPasswordModal487")}
            </p>
          </>
        )}

        {(step === "admin" || step === "key") && (
          <form onSubmit={submit} className="security-form">
            <p className="muted small">
              {step === "admin"
                ? tr("ForgotPasswordModal488")
                : tr("ForgotPasswordModal489")}
            </p>
            <label className="field">
              <span className="muted small">{tr("ForgotPasswordModal490")}</span>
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
                <span className="muted small">{tr("ForgotPasswordModal491")}</span>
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
                <span className="muted small">{tr("ForgotPasswordModal492")}</span>
                <input
                  type="password"
                  autoComplete="off"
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
                value={confirm}
                onChange={(event) => setConfirm(event.target.value)}
                autoComplete="new-password"
              />
            </label>
            {step !== 'admin' && <label className="field">
              <span className="muted small">{tr('recoveryFactor')}</span>
              <input autoComplete="one-time-code" value={secondFactor} onChange={event => setSecondFactor(event.target.value)} />
            </label>}
            {error && <div className="login-error">{error}</div>}
            <div className="modal-actions">
              <button type="button" onClick={() => setStep("choose")} disabled={busy}>
                {tr("CreateServerWizard419")}
              </button>
              <button type="submit" className="primary" disabled={busy || cooldown > 0}>
                {busy
                  ? tr("ForgotPasswordModal496")
                  : cooldown > 0
                    ? tr("ForgotPasswordModal497", { v0: waitLabel(cooldown) })
                    : tr("ForgotPasswordModal498")}
              </button>
            </div>
          </form>
        )}

        {step === "result" && result && (
          <>
            {result.restored_identity ? (
              <p className="muted small">
                {tr("ForgotPasswordModal499")}
              </p>
            ) : result.strict ? (
              <div className="notice warning">
                <strong>{tr("ForgotPasswordModal500")}</strong>
                <span>
                  {tr("ForgotPasswordModal501")}
                </span>
                <span>{tr("ForgotPasswordModal502")}</span>
              </div>
            ) : (
              <div className="notice warning">
                <strong>{tr("ForgotPasswordModal503")}</strong>
                <span>
                  {tr("ForgotPasswordModal504")}
                </span>
              </div>
            )}
            {result.new_recovery_key && (
              <>
                <div className="notice warning">
                  <strong>{tr("ForgotPasswordModal505")}</strong>
                  <span>
                    {tr("ForgotPasswordModal506")}
                  </span>
                </div>
                <div className="totp-secret">
                  <code className="mono">{result.new_recovery_key}</code>
                  <button
                    type="button"
                    className="ghost small-btn"
                    onClick={() => void copyText(result.new_recovery_key ?? "")}
                  >
                    {tr("BridgeSettings149")}
                  </button>
                </div>
                <label className="checkbox-row">
                  <input
                    type="checkbox"
                    checked={keySaved}
                    onChange={(event) => setKeySaved(event.target.checked)}
                  />
                  <span>{tr("ForgotPasswordModal507")}</span>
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
                {result.restored_identity ? tr("ForgotPasswordModal508") : tr("ForgotPasswordModal509")}
              </button>
            </div>
          </>
        )}
      </div>
    </div>
  );
}
