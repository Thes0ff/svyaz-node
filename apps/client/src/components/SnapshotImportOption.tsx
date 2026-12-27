import { t as tr } from "../i18n.ts";
import { useState } from "react";
import { invoke } from "../bridge";
import { errorMessage } from "../errorText";
import type { AccountSnapshotData } from "../types";

/**
 * Compact pre-auth snapshot import for registration and the first-admin wizard.
 * Applying the snapshot installs the portable root key, device identity and
 * migration peer hints before `register` / `setup_claim` signs the bind proof.
 */
export default function SnapshotImportOption({
  onImported,
}: {
  onImported?: (snapshot: AccountSnapshotData) => void;
}) {
  const [open, setOpen] = useState(false);
  const [mode, setMode] = useState<"password" | "recovery">("password");
  const [fileName, setFileName] = useState("");
  const [fileText, setFileText] = useState("");
  const [secret, setSecret] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [snapshot, setSnapshot] = useState<AccountSnapshotData | null>(null);

  async function pickFile(file?: File) {
    if (!file) return;
    setError(null);
    try {
      setFileName(file.name);
      setFileText(await file.text());
    } catch (err) {
      setError(errorMessage(err));
    }
  }

  async function submit() {
    setError(null);
    if (!fileText.trim()) {
      setError(tr("SecuritySettings949"));
      return;
    }
    if (!secret.trim()) {
      setError(mode === "password" ? tr("App28") : tr("SecuritySettings939"));
      return;
    }
    setBusy(true);
    try {
      const imported =
        mode === "password"
          ? await invoke<AccountSnapshotData>("import_account_snapshot", {
              file: fileText,
              password: secret,
            })
          : await invoke<AccountSnapshotData>("import_account_snapshot_with_recovery_key", {
              file: fileText,
              recoveryKey: secret.trim(),
            });
      setSnapshot(imported);
      setSecret("");
      onImported?.(imported);
    } catch (err) {
      setError(errorMessage(err));
    } finally {
      setBusy(false);
    }
  }

  return (
    <div className={`snapshot-import${open ? " open" : ""}`}>
      <button
        type="button"
        className="ghost small-btn snapshot-import-toggle"
        aria-expanded={open}
        onClick={() => setOpen((value) => !value)}
      >
        {tr("SnapshotImportOption1347")}
      </button>
      {open && (
        <div className="snapshot-import-body">
          <p className="muted small">
            {tr("SnapshotImportOption1348")}
          </p>
          <label className="field compact">
            <span className="muted small">{tr("SecuritySettings953")}</span>
            <input
              type="file"
              accept=".json,.svyazsnapshot,application/json"
              onChange={(event) => void pickFile(event.target.files?.[0])}
            />
            {fileName && <span className="muted small">{fileName}</span>}
          </label>
          <div className="segmented" role="group" aria-label={tr("SnapshotImportOption1349")}>
            <button
              type="button"
              className={mode === "password" ? "active" : ""}
              onClick={() => setMode("password")}
            >
              {tr("LoginScreen759")}
            </button>
            <button
              type="button"
              className={mode === "recovery" ? "active" : ""}
              onClick={() => setMode("recovery")}
            >
              {tr("SecuritySettings945")}
            </button>
          </div>
          <label className="field compact">
            <span className="muted small">
              {mode === "password" ? tr("SecuritySettings955") : tr("ForgotPasswordModal492")}
            </span>
            <input
              type={mode === "password" ? "password" : "text"}
              value={secret}
              onChange={(event) => setSecret(event.target.value)}
              onKeyDown={(event) => {
                if (event.key === "Enter") event.preventDefault();
              }}
              autoComplete="off"
              spellCheck={false}
            />
          </label>
          {error && <div className="login-error">{error}</div>}
          {snapshot && (
            <div className="snapshot-import-status muted small" role="status">
              {tr("SnapshotImportOption1350")} {snapshot.old_username || tr("SnapshotImportOption1351")} ·{" "}
              {snapshot.old_node_id || tr("SnapshotImportOption1352")}
            </div>
          )}
          <div className="modal-actions">
            <button type="button" className="ghost small-btn" disabled={busy} onClick={() => setOpen(false)}>
              {tr("CallOverlay199")}
            </button>
            <button type="button" className="primary small-btn" disabled={busy} onClick={() => void submit()}>
              {busy ? tr("SecuritySettings956") : tr("SecuritySettings951")}
            </button>
          </div>
        </div>
      )}
    </div>
  );
}
