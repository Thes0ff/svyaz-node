// First-admin wizard: the node has no administrator yet and the setup link
// carried a one-time token. The form reuses the ordinary account rules; the
// token itself is never shown, logged or stored.

import { useState } from "react";
import QRCode from "qrcode";
import { buildSetupLink, type SetupLink } from "../nodeSetup";
import BrandLogo from "./BrandLogo";
import SnapshotImportOption from "./SnapshotImportOption";

export interface SetupAdminValues {
  username: string;
  password: string;
  displayName: string;
}

export default function SetupWizard({
  setup,
  nodeName,
  nodeUrl,
  fingerprint,
  busy,
  error,
  onSubmit,
  onBack,
}: {
  setup: SetupLink;
  nodeName: string;
  nodeUrl: string;
  fingerprint: string;
  busy: boolean;
  error: string | null;
  onSubmit: (values: SetupAdminValues) => void;
  onBack: () => void;
}) {
  const [username, setUsername] = useState("");
  const [password, setPassword] = useState("");
  const [confirm, setConfirm] = useState("");
  const [displayName, setDisplayName] = useState("");
  const [localError, setLocalError] = useState<string | null>(null);
  const [qr, setQr] = useState("");

  function submit(event: React.FormEvent) {
    event.preventDefault();
    const name = username.trim();
    if (!name) {
      setLocalError("Введите никнейм администратора");
      return;
    }
    if (password.length < 8) {
      setLocalError("Пароль должен содержать минимум 8 символов");
      return;
    }
    if (password !== confirm) {
      setLocalError("Пароли не совпадают");
      return;
    }
    setLocalError(null);
    onSubmit({ username: name, password, displayName: displayName.trim() });
  }

  return (
    <div className="login">
      <div className="login-card">
        <div className="login-brand">
          <BrandLogo size={52} />
          <div>
            <h1>Первый администратор</h1>
            <p className="muted">
              Узел «{nodeName || "Связь"}» ещё не настроен. Создайте аккаунт
              администратора — он станет владельцем узла.
            </p>
          </div>
        </div>

        <div className="node-card node-card-compact">
          <div className="node-card-head">
            <div>
              <div className="node-card-name">{nodeName || "Узел Связь"}</div>
              <div className="muted small">{nodeUrl}</div>
            </div>
            <span className="node-badge">Настройка узла</span>
          </div>
          <div className="node-fingerprint-row">
            <span className="muted small">Отпечаток ключа</span>
            <span className="node-fingerprint">{fingerprint || "—"}</span>
          </div>
        </div>

        {setup.url.startsWith("https://") && <div>
          <button type="button" className="ghost small-btn" onClick={async () => {
            if (qr) return setQr("");
            try {
              setQr(await QRCode.toDataURL(buildSetupLink(setup), { width: 280, margin: 4 }));
            } catch { setLocalError("Не удалось сформировать QR-код."); }
          }}>{qr ? "Скрыть QR-код" : "Создать администратора на телефоне · показать QR"}</button>
          {qr && <><p className="small">Кто отсканирует код первым, сможет стать администратором. Не пересылайте его.</p>
            <img src={qr} alt="Одноразовый QR-код настройки" /></>}
        </div>}
        <form onSubmit={submit} className="login-form">
          <label className="field">
            <span className="muted small">Никнейм администратора</span>
            <input
              value={username}
              onChange={(event) => setUsername(event.target.value)}
              placeholder="например, owner"
              spellCheck={false}
              autoCapitalize="none"
              autoCorrect="off"
              autoComplete="username"
            />
          </label>

          <label className="field">
            <span className="muted small">Пароль</span>
            <input
              type="password"
              value={password}
              onChange={(event) => setPassword(event.target.value)}
              placeholder="минимум 8 символов"
              autoComplete="new-password"
            />
          </label>

          <label className="field">
            <span className="muted small">Повторите пароль</span>
            <input
              type="password"
              value={confirm}
              onChange={(event) => setConfirm(event.target.value)}
              placeholder="ещё раз"
              autoComplete="new-password"
            />
          </label>

          <label className="field">
            <span className="muted small">Отображаемое имя (необязательно)</span>
            <input
              value={displayName}
              onChange={(event) => setDisplayName(event.target.value)}
              placeholder="как вас показывать в чатах"
            />
          </label>

          <SnapshotImportOption />

          <button type="submit" className="primary login-submit" disabled={busy}>
            {busy ? "Создаём администратора…" : "Завершить настройку"}
          </button>

          {(localError || error) && (
            <div className="login-error">{localError || error}</div>
          )}

          <button type="button" className="ghost login-help" onClick={onBack} disabled={busy}>
            Назад к подключению
          </button>
        </form>
      </div>
    </div>
  );
}
