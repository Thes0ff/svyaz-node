import { useEffect, useRef, useState } from "react";
import { invoke } from "../bridge";
import { nextStatus, type InboxStatus } from "../developerInbox";
import { t as tr } from "../i18n.ts";

type Report = {
  id: string;
  key_id: string;
  created_at: number;
  resolved_at: number | null;
  status: InboxStatus;
} & ({ decrypt_error: true } | {
  decrypt_error: false;
  kind: "bug" | "suggestion";
  text: string;
  contact: string | null;
  logs: string | null;
  platform: string;
  app_version: string;
});

const PAGE = 20;

function message(code: unknown) {
  switch (code) {
    case "invalid_key": return tr("inboxInvalid");
    case "locked": return tr("inboxLocked");
    case "401": return tr("inboxUnauthorized");
    case "403": return tr("inboxForbidden");
    case "404": return tr("inboxMissing");
    default: return tr("inboxFailed");
  }
}

export default function DeveloperInbox() {
  const [loaded, setLoaded] = useState(false);
  const [reports, setReports] = useState<Report[]>([]);
  const [more, setMore] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [confirm, setConfirm] = useState<string | null>(null);
  const [expanded, setExpanded] = useState<string | null>(null);
  const generation = useRef(0);

  useEffect(() => () => {
    generation.current++;
    void invoke("developer_feedback_clear_key").catch(() => undefined);
  }, []);

  function lock() {
    const token = ++generation.current;
    setLoaded(false);
    setReports([]);
    setExpanded(null);
    setConfirm(null);
    setMore(false);
    setError("");
    setBusy(true);
    void invoke("developer_feedback_clear_key").catch(() => {
      if (token === generation.current) setError(tr("inboxFailed"));
    }).finally(() => {
      if (token === generation.current) setBusy(false);
    });
  }

  // Mutations change server ordering. Reload from the start after each edit.
  async function load(action: "pick" | "refresh" | "more" | "status" | "delete", report?: Report) {
    const token = ++generation.current;
    setBusy(true);
    setError("");
    setConfirm(null);
    try {
      if (action === "pick") {
        const picked = await invoke<boolean>("developer_feedback_load_key_file");
        if (!picked || token !== generation.current) return;
        setLoaded(true);
      } else if (action === "delete" && report) {
        await invoke("developer_feedback_delete", { id: report.id });
      } else if (action === "status" && report) {
        await invoke("developer_feedback_set_status", { id: report.id, status: nextStatus(report.status) });
      }
      if (token !== generation.current) return;
      const append = action === "more";
      if (!append) {
        setExpanded(null);
        setReports([]);
        setMore(false);
      }
      const page = await invoke<Report[]>("developer_feedback_list", {
        limit: PAGE + 1, offset: append ? reports.length : 0,
      });
      if (token !== generation.current) return;
      const rows = page.slice(0, PAGE);
      setReports(append ? [...reports, ...rows.filter(r => !reports.some(old => old.id === r.id))] : rows);
      setMore(page.length > PAGE);
    } catch (code) {
      if (token !== generation.current) return;
      if (code === "locked" || code === "401" || code === "403") lock();
      setError(message(code));
    } finally {
      if (token === generation.current) setBusy(false);
    }
  }

  return (
    <div className="card">
      <strong className="setting-title">{tr(loaded ? "inboxLoaded" : "inboxLocked")}</strong>
      <p className="muted small">{tr("inboxHint")}</p>
      <div className="row-actions">
        <button disabled={busy} onClick={() => void load("pick")}>{tr("inboxPick")}</button>
        {loaded && <button onClick={lock}>{tr("inboxLock")}</button>}
        {loaded && <button disabled={busy} onClick={() => void load("refresh")}>{tr("inboxRefresh")}</button>}
      </div>
      {error && <p className="error small" role="alert">{error}</p>}
      {loaded && !busy && !error && !reports.length && <p className="muted small">{tr("SupportSettings1445")}</p>}
      <div className="feedback-list">
        {reports.map(r => (
          <div key={r.id} className={`feedback-item${r.status === "resolved" ? " resolved" : ""}`}>
            <div className="feedback-item-head">
              <strong>{r.decrypt_error ? tr("inboxDecrypt") : tr(r.kind === "bug" ? "BridgeSettings144" : "FeedbackModal468")}</strong>
              <span className="muted small">
                {new Date(r.created_at).toLocaleString()} · {tr(r.status === "new" ? "inboxNew" : "SupportSettings1450")} · {" "}
                {r.decrypt_error ? r.key_id : `${r.platform} ${r.app_version}`}
              </span>
            </div>
            {!r.decrypt_error && <>
              <div className="feedback-item-text">{r.text}</div>
              {r.contact && <div className="muted small">{tr("SupportSettings1447")} {r.contact}</div>}
              {r.logs && <button onClick={() => setExpanded(expanded === r.id ? null : r.id)}>
                {tr(expanded === r.id ? "SupportSettings1448" : "SupportSettings1449")}
              </button>}
              {expanded === r.id && r.logs && <pre className="diag-view">{r.logs}</pre>}
            </>}
            <div className="row-actions">
              {confirm === r.id ? <>
                <span>{tr("inboxConfirm")}</span>
                <button onClick={() => setConfirm(null)}>{tr("ChatInfoModal289")}</button>
                <button disabled={busy} className="danger" onClick={() => void load("delete", r)}>{tr("BridgeSettings167")}</button>
              </> : <>
                <button disabled={busy} onClick={() => void load("status", r)}>
                  {tr(r.status === "new" ? "SupportSettings1450" : "inboxReopen")}
                </button>
                <button disabled={busy} onClick={() => setConfirm(r.id)}>{tr("BridgeSettings167")}</button>
              </>}
            </div>
          </div>
        ))}
      </div>
      {more && <button disabled={busy} onClick={() => void load("more")}>{tr("inboxMore")}</button>}
    </div>
  );
}
