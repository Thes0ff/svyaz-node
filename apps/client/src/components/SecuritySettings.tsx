import { locale } from "../i18n.ts";
import { t as tr, subscribeLanguage } from "../i18n.ts";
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
  return new Date(ms).toLocaleString(locale(), {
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
      setError(tr("SecuritySettings922"));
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
          <span className="muted small">{tr("SecuritySettings923")}</span>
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
            {tr("ChatInfoModal289")}
          </button>
          <button
            type="submit"
            className={danger ? "danger" : "primary"}
            disabled={busy}
          >
            {busy ? tr("CallOverlay193") : submitLabel}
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
          {tr("SecuritySettings924")}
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
            {copied ? tr("CreateServerWizard443") : tr("BridgeSettings149")}
          </button>
        </div>
        <label className="checkbox-row">
          <input
            type="checkbox"
            checked={saved}
            onChange={(event) => setSaved(event.target.checked)}
          />
          <span>{tr("SecuritySettings925")}</span>
        </label>
        <div className="modal-actions">
          <button type="button" className="primary" disabled={!saved} onClick={onClose}>
            {tr("FeedbackModal473")}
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
      setError(tr("SecuritySettings922"));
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
      aria-label={tr("SecuritySettings926")}
      onClick={(event) => {
        if (event.target === event.currentTarget && !busy) onClose();
      }}
    >
      <form className="modal" onSubmit={submit}>
        <div className="modal-head">
          <h3>
            {toStrict
              ? tr("SecuritySettings927")
              : tr("SecuritySettings928")}
          </h3>
          <button type="button" className="icon" onClick={onClose} disabled={busy}>
            <Icon name="x" size={18} />
          </button>
        </div>
        {toStrict ? (
          <div className="notice warning">
            <strong>{tr("SecuritySettings929")}</strong>
            <span>
              {tr("SecuritySettings930")}
            </span>
            <span>{tr("SecuritySettings931")}</span>
          </div>
        ) : (
          <p className="muted small">
            {tr("SecuritySettings932")}
          </p>
        )}
        {toStrict && (
          <label className="checkbox-row">
            <input
              type="checkbox"
              checked={ack}
              onChange={(event) => setAck(event.target.checked)}
            />
            <span>{tr("SecuritySettings933")}</span>
          </label>
        )}
        <label className="field">
          <span className="muted small">{tr("SecuritySettings923")}</span>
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
            {tr("ChatInfoModal289")}
          </button>
          <button type="submit" className="primary" disabled={busy || (toStrict && !ack)}>
            {busy
              ? tr("ChatInfoModal270")
              : toStrict
                ? tr("SecuritySettings934")
                : tr("SecuritySettings928")}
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
  if (status === "confirmed") return tr("SecuritySettings935");
  if (status === "queued") return tr("SecuritySettings936");
  if (status === "rejected") return tr("SecuritySettings937");
  if (status === "failed") return tr("SecuritySettings938");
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
      setError(mode === "password" ? tr("App28") : tr("SecuritySettings939"));
      return;
    }
    if (mode === "password" && secret.length < 8) {
      setError(tr("SecuritySettings940"));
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
      aria-label={tr("SecuritySettings941")}
      onClick={(event) => {
        if (event.target === event.currentTarget && !busy) onClose();
      }}
    >
      <form className="modal" onSubmit={submit}>
        <div className="modal-head">
          <h3>{tr("SecuritySettings942")}</h3>
          <button type="button" className="icon" onClick={onClose} disabled={busy}>
            <Icon name="x" size={18} />
          </button>
        </div>
        <p className="muted small">
          {tr("SecuritySettings943")}
        </p>
        <div className="segmented" role="group" aria-label={tr("SecuritySettings944")}>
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
        <label className="field">
          <span className="muted small">
            {mode === "password" ? tr("SecuritySettings946") : tr("ForgotPasswordModal492")}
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
            {tr("ChatInfoModal289")}
          </button>
          <button type="submit" className="primary" disabled={busy}>
            {busy ? tr("SecuritySettings947") : tr("SecuritySettings948")}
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
      setError(tr("SecuritySettings949"));
      return;
    }
    if (!secret.trim()) {
      setError(mode === "password" ? tr("App28") : tr("SecuritySettings939"));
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
      aria-label={tr("SecuritySettings950")}
      onClick={(event) => {
        if (event.target === event.currentTarget && !busy) onClose();
      }}
    >
      <form className="modal" onSubmit={submit}>
        <div className="modal-head">
          <h3>{tr("SecuritySettings951")}</h3>
          <button type="button" className="icon" onClick={onClose} disabled={busy}>
            <Icon name="x" size={18} />
          </button>
        </div>
        <p className="muted small">
          {tr("SecuritySettings952")}
        </p>
        <label className="field">
          <span className="muted small">{tr("SecuritySettings953")}</span>
          <input
            type="file"
            accept=".json,.svyazsnapshot,application/json"
            onChange={(event) => void pickFile(event)}
          />
          {fileName && <span className="muted small">{fileName}</span>}
        </label>
        <div className="segmented" role="group" aria-label={tr("SecuritySettings954")}>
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
        <label className="field">
          <span className="muted small">
            {mode === "password" ? tr("SecuritySettings955") : tr("ForgotPasswordModal492")}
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
            {tr("ChatInfoModal289")}
          </button>
          <button type="submit" className="primary" disabled={busy}>
            {busy ? tr("SecuritySettings956") : tr("SecuritySettings957")}
          </button>
        </div>
      </form>
    </div>
  );
}

type MigrationStep = "export" | "old_notify" | "switch" | "import" | "new_notify";

function makeMIGRATION_STEPS(): { id: MigrationStep; title: string }[] { return [
  { id: "export", title: tr("PhotoCameraModal897") },
  { id: "old_notify", title: tr("SecuritySettings958") },
  { id: "switch", title: tr("SecuritySettings959") },
  { id: "import", title: tr("SecuritySettings960") },
  { id: "new_notify", title: tr("SecuritySettings961") },
]; }
let MIGRATION_STEPS: { id: MigrationStep; title: string }[] = makeMIGRATION_STEPS();
subscribeLanguage(() => { MIGRATION_STEPS = makeMIGRATION_STEPS(); });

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
    if (!url) throw new Error(tr("SecuritySettings962"));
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
      if (!username) throw new Error(tr("SecuritySettings963"));
      const cert = await invoke<MigrationCert>("issue_migration_cert", {
        newUsername: username,
        newNodeId: nodeId,
        newNodeUrl: nodeUrl,
      });
      const result = await invoke<MigrateOutResponse>("account_migrate_out", { cert });
      setOldStatuses(result.notified_nodes);
      setOldDone(true);
      onNotice(tr("SecuritySettings964"));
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
      if (!username) throw new Error(tr("SecuritySettings963"));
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
      onNotice(tr("SecuritySettings965"));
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
        aria-label={tr("SecuritySettings966")}
        onClick={(event) => {
          if (event.target === event.currentTarget) onClose();
        }}
      >
        <div className="modal migration-wizard">
          <div className="modal-head">
            <h3>{tr("SecuritySettings966")}</h3>
            <button type="button" className="icon" onClick={onClose}>
              <Icon name="x" size={18} />
            </button>
          </div>
          <div className="migration-steps" role="tablist" aria-label={tr("SecuritySettings967")}>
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
                {tr("SecuritySettings968")}
              </p>
              <div className="modal-actions">
                <button
                  type="button"
                  className="primary"
                  onClick={() => setShowExport(true)}
                >
                  {snapshotSaved ? tr("SecuritySettings969") : tr("SecuritySettings970")}
                </button>
              </div>
              {snapshotSaved && (
                <div className="security-status-row">
                  <span className="security-badge on">{tr("SecuritySettings971")}</span>
                </div>
              )}
              <div className="modal-actions">
                <button
                  type="button"
                  className="primary"
                  disabled={!snapshotSaved}
                  onClick={() => setStep("old_notify")}
                >
                  {tr("PermissionPanel885")}
                </button>
              </div>
            </div>
          )}

          {step === "old_notify" && (
            <div className="migration-pane">
              <p className="muted small">
                {tr("SecuritySettings972")}
              </p>
              <label className="field">
                <span className="muted small">{tr("SecuritySettings973")}</span>
                <input
                  value={oldUsername}
                  onChange={(event) => setOldUsername(event.target.value)}
                  placeholder="alice"
                  spellCheck={false}
                />
              </label>
              <label className="field">
                <span className="muted small">{tr("SecuritySettings974")}</span>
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
                  {oldChecking ? tr("CallOverlay193") : tr("SecuritySettings975")}
                </button>
              </div>
              {oldNodeId && (
                <div className="node-fingerprint-row">
                  <span className="muted small">{tr("SecuritySettings976")}</span>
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
                  {tr("SecuritySettings977")}
                </button>
                <button
                  type="button"
                  className="primary"
                  disabled={oldBusy}
                  onClick={() => void notifyOldNode()}
                >
                  {oldBusy ? tr("SecuritySettings978") : tr("SecuritySettings979")}
                </button>
              </div>
              <div className="modal-actions">
                <button type="button" className="primary" onClick={() => setStep("switch")}>
                  {tr("PermissionPanel885")}
                </button>
              </div>
            </div>
          )}

          {step === "switch" && (
            <div className="migration-pane">
              <p className="muted small">
                {tr("SecuritySettings980")}
              </p>
              <div className="notice warning">
                <span>
                  {tr("SecuritySettings981")}
                </span>
              </div>
              <div className="modal-actions">
                <button type="button" onClick={() => setStep("import")}>
                  {tr("PermissionPanel885")}
                </button>
                <button type="button" className="primary" onClick={onChangeNode}>
                  {tr("LoginScreen752")}
                </button>
              </div>
            </div>
          )}

          {step === "import" && (
            <div className="migration-pane">
              <p className="muted small">
                {tr("SecuritySettings982")}
              </p>
              <div className="modal-actions">
                <button
                  type="button"
                  className="primary"
                  onClick={() => setShowImport(true)}
                >
                  {snapshotImported ? tr("SecuritySettings983") : tr("SecuritySettings951")}
                </button>
              </div>
              {snapshotImported && (
                <div className="security-status-row">
                  <span className="security-badge on">{tr("SecuritySettings984")}</span>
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
                  {tr("PermissionPanel885")}
                </button>
              </div>
            </div>
          )}

          {step === "new_notify" && (
            <div className="migration-pane">
              <p className="muted small">
                {tr("SecuritySettings985")}
              </p>
              <label className="field">
                <span className="muted small">{tr("SecuritySettings973")}</span>
                <input
                  value={newUsername}
                  onChange={(event) => setNewUsername(event.target.value)}
                  spellCheck={false}
                />
              </label>
              <label className="field">
                <span className="muted small">{tr("SecuritySettings974")}</span>
                <input
                  value={newAddress}
                  readOnly
                  spellCheck={false}
                />
              </label>
              {newNodeId && (
                <div className="node-fingerprint-row">
                  <span className="muted small">{tr("SecuritySettings959")}</span>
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
                  {tr("CallStartModal216")}
                </button>
                <button
                  type="button"
                  className="primary"
                  disabled={newBusy}
                  onClick={() => void notifyNewNode()}
                >
                  {newBusy ? tr("SecuritySettings986") : tr("SecuritySettings987")}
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
      setNotice(tr("SecuritySettings988"));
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
        <div className="setting-title">{tr("SecuritySettings989")}</div>
        <p className="muted small">
          {tr("SecuritySettings990")}
        </p>
        <div className="node-fingerprint-row">
          <span className="muted small">{tr("SecuritySettings991")}</span>
          <span className="node-fingerprint">
            {root ? `${root.fingerprint} · ${root.identity_id}` : "—"}
          </span>
          {root && (
            <button
              type="button"
              className="ghost small-btn"
              onClick={async () => setCopied(await copyText(root.fingerprint))}
            >
              {copied ? tr("CreateServerWizard443") : tr("BridgeSettings149")}
            </button>
          )}
        </div>
        <div className="security-status-row">
          <span className="muted small">{tr("SecuritySettings992")}</span>
          {boundOther ? (
            <span className="security-badge off">{tr("SecuritySettings993")}</span>
          ) : boundKey ? (
            <span className="security-badge on">{tr("SecuritySettings994")}</span>
          ) : status ? (
            <span className="security-badge off">{tr("SecuritySettings995")}</span>
          ) : (
            <span className="security-badge off">{tr("SecuritySettings996")}</span>
          )}
        </div>
        {status && status.migration_seq > 0 && (
          <p className="muted small">
            {tr("SecuritySettings997")} {status.migration_seq}
            {status.migrated_to ? tr("SecuritySettings998", { v0: status.migrated_to }) : ""}
          </p>
        )}
        {boundOther && (
          <p className="muted small">
            {tr("SecuritySettings999")}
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
              {bindBusy ? tr("SecuritySettings1000") : tr("SecuritySettings1001")}
            </button>
          )}
          <button type="button" className="ghost" disabled={boundOther} onClick={() => setExportOpen(true)}>
            {tr("SecuritySettings1002")}
          </button>
          <button type="button" className="ghost" onClick={() => setImportOpen(true)}>
            {tr("SecuritySettings1003")}
          </button>
          <button
            type="button"
            className="primary"
            onClick={() => setWizardOpen(true)}
          >
            {tr("SecuritySettings966")}
          </button>
        </div>
      </div>
      {exportOpen && (
        <SnapshotExportModal
          onClose={() => setExportOpen(false)}
          onDone={() => {
            setExportOpen(false);
            setNotice(tr("SecuritySettings1004"));
          }}
        />
      )}
      {importOpen && (
        <SnapshotImportModal
          onClose={() => setImportOpen(false)}
          onDone={(snapshot) => {
            setImportOpen(false);
            setNotice(
              tr("SecuritySettings1005", { v0: snapshot.old_username || tr("SnapshotImportOption1351"), v1: snapshot.old_node_id || tr("UserPicker1489") }),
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
    setNotice(tr("SecuritySettings1006"));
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
    setNotice(tr("SecuritySettings1007"));
    await load();
  }

  return (
    <>
      {page === "totp" && <div className="card">
        <p className="muted small">
          {tr("SecuritySettings1008")}
        </p>
        <div className="security-status-row">
          <span className={`security-badge ${totpEnabled ? "on" : "off"}`}>
            {totpEnabled ? tr("SecuritySettings1009") : tr("SecuritySettings1010")}
          </span>
          {totpEnabled && (
            <span className="muted small">
              {tr("SecuritySettings1011")} {status?.backup_codes_left ?? 0}
            </span>
          )}
        </div>
        {error && <div className="login-error">{error}</div>}
        {totpEnabled ? (
          <div className="modal-actions">
            <button type="button" className="ghost" onClick={() => setRegenPrompt(true)}>
              {tr("SecuritySettings1012")}
            </button>
            <button type="button" className="ghost" onClick={() => setDisablePrompt(true)}>
              {tr("BridgeSettings152")}
            </button>
          </div>
        ) : (
          <button type="button" className="primary" onClick={() => setWizard({ step: "password" })}>
            {tr("SecuritySettings1013")}
          </button>
        )}
      </div>}

      {page === "recovery" && <div className="card">
        <p className="muted small">{recoveryWarning}</p>
        {error && <div className="login-error">{error}</div>}
        <p className="muted small">
          {strict
            ? tr("SecuritySettings1014")
            : tr("SecuritySettings1015")}
        </p>

        <div className="security-status-row">
          <span className="muted small">{tr("ForgotPasswordModal492")}</span>
          <span className={`security-badge ${hasKey ? "on" : "off"}`}>
            {hasKey ? tr("SecuritySettings1016") : tr("SecuritySettings1017")}
          </span>
        </div>
        {hasKey && (
          <p className="muted small">{tr("SecuritySettings1018")} {formatDate(status?.recovery_key_created_at)}</p>
        )}
        <div className="modal-actions">
          <button type="button" className="ghost" onClick={() => setKeyPrompt(true)}>
            {hasKey ? tr("SecuritySettings1019") : tr("SecuritySettings1020")}
          </button>
          {hasKey && (
            <button type="button" className="ghost" onClick={() => setDeleteKeyPrompt(true)}>
              {tr("SecuritySettings1021")}
            </button>
          )}
        </div>

        <div className="security-toggle-row">
          <div>
            <div>{tr("SecuritySettings927")}</div>
            <p className="muted small">
              {tr("SecuritySettings1022")}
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
            {tr("SecuritySettings1023")}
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
          title={tr("SecuritySettings1024")}
          description={tr("SecuritySettings1025")}
          submitLabel={tr("ForgotPasswordModal508")}
          onClose={() => setWizard(null)}
          onConfirm={startTwoFactor}
        />
      )}

      {wizard?.step === "scan" && (
        <div className="modal-backdrop" role="dialog" aria-modal="true" aria-label={tr("SecuritySettings1026")}>
          <form className="modal" onSubmit={confirmTwoFactor}>
            <div className="modal-head">
              <h3>{tr("SecuritySettings1027")}</h3>
              <button type="button" className="icon" onClick={() => setWizard(null)}>
                <Icon name="x" size={18} />
              </button>
            </div>
            <p className="muted small">
              {tr("SecuritySettings1028")}
            </p>
            <div className="totp-qr">
              <img src={wizard.qr} alt={tr("SecuritySettings1029")} />
            </div>
            <div className="totp-secret">
              <code className="mono">{wizard.secret}</code>
              <button
                type="button"
                className="ghost small-btn"
                onClick={() => void copyText(wizard.secret)}
              >
                {tr("BridgeSettings149")}
              </button>
            </div>
            <label className="field">
              <span className="muted small">{tr("SecuritySettings1030")}</span>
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
                {tr("ChatInfoModal289")}
              </button>
              <button type="submit" className="primary" disabled={wizardBusy}>
                {wizardBusy ? tr("CallOverlay193") : tr("SecuritySettings1031")}
              </button>
            </div>
          </form>
        </div>
      )}

      {wizard?.step === "codes" && (
        <BackupCodesModal
          title={tr("SecuritySettings1032")}
          codes={wizard.codes}
          onClose={() => {
            setWizard(null);
            setNotice(tr("SecuritySettings1033"));
          }}
        />
      )}

      {disablePrompt && (
        <PasswordPrompt
          title={tr("SecuritySettings1034")}
          description={tr("SecuritySettings1035")}
          submitLabel={tr("BridgeSettings152")}
          danger
          onClose={() => setDisablePrompt(false)}
          onConfirm={disableTwoFactor}
        />
      )}

      {regenPrompt && (
        <PasswordPrompt
          title={tr("SecuritySettings1012")}
          description={tr("SecuritySettings1036")}
          submitLabel={tr("SecuritySettings1037")}
          onClose={() => setRegenPrompt(false)}
          onConfirm={regenerateCodes}
        />
      )}

      {regenCodes && (
        <BackupCodesModal
          title={tr("SecuritySettings1012")}
          codes={regenCodes}
          onClose={() => setRegenCodes(null)}
        />
      )}

      {keyPrompt && (
        <PasswordPrompt
          title={tr("SecuritySettings945")}
          description={tr("SecuritySettings1038")}
          submitLabel={tr("SecuritySettings1039")}
          onClose={() => setKeyPrompt(false)}
          onConfirm={createRecoveryKey}
        />
      )}

      {newKey && (
        <div className="modal-backdrop" role="dialog" aria-modal="true" aria-label={tr("SecuritySettings945")}>
          <div className="modal">
            <div className="modal-head">
              <h3>{tr("SecuritySettings1040")}</h3>
            </div>
            <p className="muted small">
              {tr("SecuritySettings1041")}
            </p>
            <div className="totp-secret">
              <code className="mono">{newKey}</code>
              <button
                type="button"
                className="ghost small-btn"
                onClick={async () => setKeyCopied(await copyText(newKey))}
              >
                {keyCopied ? tr("CreateServerWizard443") : tr("BridgeSettings149")}
              </button>
            </div>
            <label className="checkbox-row">
              <input
                type="checkbox"
                checked={keySaved}
                onChange={(event) => setKeySaved(event.target.checked)}
              />
              <span>{tr("SecuritySettings1042")}</span>
            </label>
            <div className="modal-actions">
              <button
                type="button"
                className="primary"
                disabled={!keySaved}
                onClick={() => {
                  setNewKey(null);
                  setNotice(tr("SecuritySettings1043"));
                }}
              >
                {tr("FeedbackModal473")}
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
                ? tr("SecuritySettings1044")
                : tr("SecuritySettings1045"),
            );
            void load();
          }}
        />
      )}

      {deleteKeyPrompt && (
        <PasswordPrompt
          title={tr("SecuritySettings1046")}
          description={tr("SecuritySettings1047")}
          submitLabel={tr("SecuritySettings1021")}
          danger
          onClose={() => setDeleteKeyPrompt(false)}
          onConfirm={deleteRecoveryKey}
        />
      )}
    </>
  );
}
