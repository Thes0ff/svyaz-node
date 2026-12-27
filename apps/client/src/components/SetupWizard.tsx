import LanguageSelect from "./LanguageSelect";
import { t as tr } from "../i18n.ts";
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
      setLocalError(tr("SetupWizard1295"));
      return;
    }
    if (password.length < 8) {
      setLocalError(tr("App29"));
      return;
    }
    if (password !== confirm) {
      setLocalError(tr("App30"));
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
            <h1>{tr("SetupWizard1296")}</h1>
            <LanguageSelect />
            <p className="muted">
              {tr("SetupWizard1297")}{nodeName || tr("App9")}{tr("SetupWizard1298")}
            </p>
          </div>
        </div>

        <div className="node-card node-card-compact">
          <div className="node-card-head">
            <div>
              <div className="node-card-name">{nodeName || tr("LoginScreen748")}</div>
              <div className="muted small">{nodeUrl}</div>
            </div>
            <span className="node-badge">{tr("SetupWizard1299")}</span>
          </div>
          <div className="node-fingerprint-row">
            <span className="muted small">{tr("NodeConnectScreen835")}</span>
            <span className="node-fingerprint">{fingerprint || "—"}</span>
          </div>
        </div>

        {setup.url.startsWith("https://") && <div>
          <button type="button" className="ghost small-btn" onClick={async () => {
            if (qr) return setQr("");
            try {
              setQr(await QRCode.toDataURL(buildSetupLink(setup), { width: 280, margin: 4 }));
            } catch { setLocalError(tr("SetupWizard1300")); }
          }}>{qr ? tr("SetupWizard1301") : tr("SetupWizard1302")}</button>
          {qr && <><p className="small">{tr("SetupWizard1303")}</p>
            <img src={qr} alt={tr("SetupWizard1304")} /></>}
        </div>}
        <form onSubmit={submit} className="login-form">
          <label className="field">
            <span className="muted small">{tr("SetupWizard1305")}</span>
            <input
              value={username}
              onChange={(event) => setUsername(event.target.value)}
              placeholder={tr("SetupWizard1306")}
              spellCheck={false}
              autoCapitalize="none"
              autoCorrect="off"
              autoComplete="username"
            />
          </label>

          <label className="field">
            <span className="muted small">{tr("LoginScreen759")}</span>
            <input
              type="password"
              value={password}
              onChange={(event) => setPassword(event.target.value)}
              placeholder={tr("ForgotPasswordModal494")}
              autoComplete="new-password"
            />
          </label>

          <label className="field">
            <span className="muted small">{tr("LoginScreen762")}</span>
            <input
              type="password"
              value={confirm}
              onChange={(event) => setConfirm(event.target.value)}
              placeholder={tr("LoginScreen763")}
              autoComplete="new-password"
            />
          </label>

          <label className="field">
            <span className="muted small">{tr("LoginScreen764")}</span>
            <input
              value={displayName}
              onChange={(event) => setDisplayName(event.target.value)}
              placeholder={tr("LoginScreen765")}
            />
          </label>

          <SnapshotImportOption />

          <button type="submit" className="primary login-submit" disabled={busy}>
            {busy ? tr("SetupWizard1307") : tr("SetupWizard1308")}
          </button>

          {(localError || error) && (
            <div className="login-error">{localError || error}</div>
          )}

          <button type="button" className="ghost login-help" onClick={onBack} disabled={busy}>
            {tr("SetupWizard1309")}
          </button>
        </form>
      </div>
    </div>
  );
}
