import BrandLogo from "./BrandLogo";
import NodePackSummary from "./NodePackSummary";
import { LegalLinks } from "./LegalDocuments";
import type { Branding, LegalSummary, PublicPolicies } from "../pack";
import { useEffect, useRef, useState } from "react";
import { isTauri } from "../bridge";
import { openDownloadPage } from "../downloadLink";
import FeedbackModal from "./FeedbackModal";
import SnapshotImportOption from "./SnapshotImportOption";
import LocalServerQuickBar from "./LocalServerQuickBar";
import { EyeIcon, EyeOffIcon, LockIcon, UserIcon } from "./icons";

export type AuthMode = "login" | "register";

export type InviteCheckState = "idle" | "checking" | "valid" | "invalid";

export interface InviteCheck {
  state: InviteCheckState;
  message?: string | null;
}

/**
 * Seconds the server asked us to wait before the next attempt. The API answers
 * 429 with «Слишком много попыток. Повторите через 2 мин», so the UI can show a
 * live countdown and keep the button disabled until it expires.
 */
export function retryAfterSeconds(message: string | null): number | null {
  if (!message) return null;
  const match = /Повторите через (\d+)\s*(с|мин)/i.exec(message);
  if (!match) return null;
  const value = Number.parseInt(match[1], 10);
  if (!Number.isFinite(value) || value <= 0) return null;
  return match[2].toLowerCase() === "мин" ? value * 60 : value;
}

/** Local countdown driven by a 429 message; zero means “no cooldown”. */
export function useCooldown(message: string | null): number {
  const [left, setLeft] = useState(0);
  const target = useRef(0);
  useEffect(() => {
    const seconds = retryAfterSeconds(message);
    if (!seconds) {
      target.current = 0;
      setLeft(0);
      return;
    }
    target.current = Date.now() + seconds * 1000;
    setLeft(seconds);
    const timer = window.setInterval(() => {
      const remaining = Math.max(0, Math.ceil((target.current - Date.now()) / 1000));
      setLeft(remaining);
      if (remaining <= 0) window.clearInterval(timer);
    }, 500);
    return () => window.clearInterval(timer);
  }, [message]);
  return left;
}

export function waitLabel(seconds: number): string {
  if (seconds >= 60) {
    const minutes = Math.floor(seconds / 60);
    const rest = seconds % 60;
    return rest ? `${minutes} мин ${rest} с` : `${minutes} мин`;
  }
  return `${seconds} с`;
}

export default function LoginScreen({
  mode,
  loginName,
  password,
  confirmPassword,
  displayName,
  inviteCode,
  inviteRequired,
  inviteCheck,
  nodeName,
  nodeUrl,
  nodeId,
  nodeFingerprint,
  branding,
  policies,
  legal,
  legalAccepted = false,
  onLegalAccepted,
  registrationClosed = false,
  onChangeNode,
  onLocalServerChanged,
  busy,
  error,
  twoFactor,
  twoFactorCode,
  onMode,
  onLoginName,
  onPassword,
  onConfirmPassword,
  onDisplayName,
  onInviteCode,
  onSubmit,
  onTwoFactorCode,
  onTwoFactorSubmit,
  onTwoFactorCancel,
  onForgotPassword,
}: {
  mode: AuthMode;
  loginName: string;
  password: string;
  confirmPassword: string;
  displayName: string;
  inviteCode: string;
  inviteRequired: boolean;
  inviteCheck: InviteCheck;
  nodeName: string | null;
  nodeUrl?: string;
  nodeId?: string | null;
  nodeFingerprint: string | null;
  branding?: Branding;
  policies?: PublicPolicies;
  legal?: LegalSummary;
  legalAccepted?: boolean;
  onLegalAccepted?: (value: boolean) => void;
  registrationClosed?: boolean;
  onChangeNode: () => void;
  onLocalServerChanged?: () => Promise<void> | void;
  busy: boolean;
  error: string | null;
  twoFactor: boolean;
  twoFactorCode: string;
  onMode: (mode: AuthMode) => void;
  onLoginName: (value: string) => void;
  onPassword: (value: string) => void;
  onConfirmPassword: (value: string) => void;
  onDisplayName: (value: string) => void;
  onInviteCode: (value: string) => void;
  onSubmit: (event: React.FormEvent) => void;
  onTwoFactorCode: (value: string) => void;
  onTwoFactorSubmit: (event: React.FormEvent) => void;
  onTwoFactorCancel: () => void;
  onForgotPassword: () => void;
}) {
  const [showPassword, setShowPassword] = useState(false);
  const [feedbackOpen, setFeedbackOpen] = useState(false);
  const registering = mode === "register" && !registrationClosed;
  const cooldown = useCooldown(error);
  const codeRef = useRef<HTMLInputElement | null>(null);

  useEffect(() => {
    if (twoFactor) codeRef.current?.focus();
  }, [twoFactor]);

  if (twoFactor) {
    return (
      <div className="login">
        <div className="login-card">
          <div className="login-brand">
            <BrandLogo size={52} />
            <div>
              <h1>Двухфакторная защита</h1>
              <p className="muted">
                Введите шестизначный код из приложения-аутентификатора или один из
                резервных кодов.
              </p>
            </div>
          </div>

          <form onSubmit={onTwoFactorSubmit} className="login-form">
            <label className="field">
              <span className="muted small">Код подтверждения</span>
              <input
                ref={codeRef}
                value={twoFactorCode}
                onChange={(event) => onTwoFactorCode(event.target.value)}
                placeholder="123456 или XXXX-XXXX"
                inputMode="numeric"
                autoComplete="one-time-code"
                spellCheck={false}
                autoCapitalize="characters"
                autoCorrect="off"
              />
            </label>

            <button
              type="submit"
              className="primary login-submit"
              disabled={busy || cooldown > 0}
            >
              {busy ? "Проверяем…" : cooldown > 0 ? `Подождите ${waitLabel(cooldown)}` : "Войти"}
            </button>

            {error && <div className="login-error">{error}</div>}

            <button type="button" className="ghost" onClick={onTwoFactorCancel}>
              Назад
            </button>
          </form>
        </div>
      </div>
    );
  }

  return (
    <div className="login">
      <div className="login-card">
        <div className="login-brand">
          <BrandLogo size={52} />
          <div>
            <h1>{branding?.display_name || "Связь"}</h1>
            <p className="muted">{branding?.description || "Простой и безопасный мессенджер"}</p>
          </div>
        </div>
        <NodePackSummary base={nodeUrl} branding={branding} policies={policies} legal={legal} />

        <div className="login-node">
          <span className="muted small">Узел</span>
          <span className="login-node-name">{nodeName || "Узел Связь"}</span>
          {nodeFingerprint ? (
            <span className="node-fingerprint" title="Отпечаток ключа узла">
              {nodeFingerprint}
            </span>
          ) : (
            <span className="muted small" title="Ключ узла ещё не подтверждён">
              не подтверждён
            </span>
          )}
          <button
            type="button"
            className="login-node-change"
            onClick={onChangeNode}
          >
            {nodeFingerprint ? "Сменить узел" : "Подключить узел"}
          </button>
        </div>

        <LocalServerQuickBar
          pinnedUrl={nodeUrl}
          pinnedNodeId={nodeId}
          onServerChanged={onLocalServerChanged}
        />

        <div className="segmented auth-tabs" role="tablist" aria-label="Вход или регистрация">
          {!registrationClosed && <button
            type="button"
            role="tab"
            aria-selected={!registering}
            className={!registering ? "active" : ""}
            onClick={() => onMode("login")}
          >
            Вход
          </button>}
          <button
            type="button"
            role="tab"
            aria-selected={registering}
            className={registering ? "active" : ""}
            onClick={() => onMode("register")}
          >
            Регистрация
          </button>
        </div>

        <form onSubmit={onSubmit} className="login-form">
          <label className="field">
            <span className="muted small">Никнейм</span>
            <span className="input-icon-wrap">
              <UserIcon size={18} className="input-icon" />
              <input
                value={loginName}
                onChange={(event) => onLoginName(event.target.value)}
                placeholder={registering ? "например, alice_01" : "ваш никнейм"}
                spellCheck={false}
                autoCapitalize="none"
                autoCorrect="off"
                autoComplete="username"
              />
            </span>
          </label>

          <label className="field">
            <span className="muted small">Пароль</span>
            <div className="password-field input-icon-wrap">
              <LockIcon size={18} className="input-icon" />
              <input
                type={showPassword ? "text" : "password"}
                value={password}
                onChange={(event) => onPassword(event.target.value)}
                placeholder={registering ? "минимум 8 символов" : "••••••••"}
                autoComplete={registering ? "new-password" : "current-password"}
              />
              <button
                type="button"
                className="ghost password-toggle"
                aria-label={showPassword ? "Скрыть пароль" : "Показать пароль"}
                title={showPassword ? "Скрыть пароль" : "Показать пароль"}
                onClick={() => setShowPassword((value) => !value)}
              >
                {showPassword ? <EyeOffIcon size={18} /> : <EyeIcon size={18} />}
              </button>
            </div>
          </label>

          {registering && (
            <>
              <label className="field">
                <span className="muted small">Повторите пароль</span>
                <input
                  type={showPassword ? "text" : "password"}
                  value={confirmPassword}
                  onChange={(event) => onConfirmPassword(event.target.value)}
                  placeholder="ещё раз"
                  autoComplete="new-password"
                />
              </label>

              <label className="field">
                <span className="muted small">Отображаемое имя (необязательно)</span>
                <input
                  value={displayName}
                  onChange={(event) => onDisplayName(event.target.value)}
                  placeholder="как вас показывать в чатах"
                />
              </label>

              {inviteRequired && (
                <label className="field">
                  <span className="muted small">Пригласительная ссылка</span>
                  <input
                    value={inviteCode}
                    onChange={(event) => onInviteCode(event.target.value)}
                    placeholder="Вставьте ссылку или код"
                    spellCheck={false}
                    autoCapitalize="none"
                    autoCorrect="off"
                  />
                  <span
                    className={
                      inviteCheck.state === "valid"
                        ? "invite-hint valid"
                        : inviteCheck.state === "invalid"
                          ? "invite-hint invalid"
                          : "invite-hint muted small"
                    }
                  >
                    {inviteCheck.state === "checking"
                      ? "Проверяем ссылку…"
                      : inviteCheck.state === "valid"
                        ? "Приглашение действительно"
                        : inviteCheck.state === "invalid"
                          ? inviteCheck.message || "Ссылка недействительна"
                          : "Этот сервер принимает новых участников по приглашению."}
                  </span>
                </label>
              )}
            </>
          )}

          {registering && <SnapshotImportOption />}

          {registering && legal?.require_acceptance && legal.version > 0 && (
            <>
              <label className="legal-consent">
                <input
                  type="checkbox"
                  checked={legalAccepted}
                  onChange={(event) => onLegalAccepted?.(event.target.checked)}
                />
                <span>
                  Я принимаю условия использования и политику конфиденциальности этого узла
                  {` (редакция ${legal.version})`}.
                </span>
              </label>
              <LegalLinks base={nodeUrl} legal={legal} compact />
            </>
          )}

          <button
            type="submit"
            className="primary login-submit"
            disabled={busy || cooldown > 0 || (registering && Boolean(legal?.require_acceptance) && (legal?.version ?? 0) > 0 && !legalAccepted)}
          >
            {busy
              ? "Подключение…"
              : cooldown > 0
                ? `Подождите ${waitLabel(cooldown)}`
                : registering
                  ? "Создать аккаунт"
                  : "Войти"}
          </button>

          {error && <div className="login-error">{error}</div>}

          {!registering && (
            <button type="button" className="ghost login-help" onClick={onForgotPassword}>
              Забыли пароль?
            </button>
          )}
          <button type="button" className="login-feedback-link" onClick={() => setFeedbackOpen(true)}>
            Жалобы и предложения
          </button>
          <a
            className="login-feedback-link login-download-link"
            href="/download"
            target="_blank"
            rel="noopener"
            onClick={(event) => {
              // Native shells would resolve "/download" against their own origin.
              if (isTauri()) {
                event.preventDefault();
                void openDownloadPage();
              }
            }}
          >
            Скачать приложение
          </a>
        </form>
      </div>
      <FeedbackModal open={feedbackOpen} onClose={() => setFeedbackOpen(false)} />
    </div>
  );
}
