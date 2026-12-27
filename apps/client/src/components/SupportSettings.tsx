import { t as tr, subscribeLanguage } from "../i18n.ts";
import { useEffect, useState, useSyncExternalStore } from "react";
import { invoke } from "../bridge";
import { diag } from "../diagnostics";
import { errorMessage } from "../errorText";
import { copyToClipboard, downloadText, exportDiagLog } from "../logExport";
import type { FeedbackKind, FeedbackReportDto } from "../types";
import FeedbackModal from "./FeedbackModal";

function makeKIND_LABEL(): Record<FeedbackKind, string> { return {
  bug: tr("BridgeSettings144"),
  suggestion: tr("FeedbackModal468"),
  complaint: tr("FeedbackModal469"),
}; }
let KIND_LABEL: Record<FeedbackKind, string> = makeKIND_LABEL();
subscribeLanguage(() => { KIND_LABEL = makeKIND_LABEL(); });

function subscribeDiag(listener: () => void): () => void {
  return diag.subscribe(listener);
}

let snapshotCache: { count: number; last: number; list: ReturnType<typeof diag.list> } = {
  count: -1,
  last: -1,
  list: [],
};

function diagSnapshot() {
  const list = diag.list();
  const last = list.length ? list[list.length - 1].t : 0;
  if (snapshotCache.count !== list.length || snapshotCache.last !== last) {
    snapshotCache = { count: list.length, last, list };
  }
  return snapshotCache.list;
}

/** «Диагностика и логи»: view, copy, download, clear. */
export function DiagnosticsPanel() {
  const entries = useSyncExternalStore(subscribeDiag, diagSnapshot, diagSnapshot);
  const [open, setOpen] = useState(false);
  const [notice, setNotice] = useState<string | null>(null);

  async function copy() {
    const ok = await copyToClipboard(await exportDiagLog());
    setNotice(ok ? tr("SupportSettings1433") : tr("SupportSettings1434"));
  }

  async function download() {
    const stamp = new Date().toISOString().slice(0, 19).replace(/[:T]/g, "-");
    downloadText(`svyaz-node-log-${stamp}.txt`, await exportDiagLog());
  }

  return (
    <div className="card">
      <div className="setting-title">{tr("SupportSettings1435")}</div>
      <p className="muted small">
        {tr("SupportSettings1436")} {entries.length} {tr("SupportSettings1437")}
      </p>
      <div className="row-actions">
        <button type="button" onClick={() => setOpen((v) => !v)}>
          {open ? tr("CallOverlay199") : tr("Sidebar1330")}
        </button>
        <button type="button" onClick={() => void copy()}>
          {tr("SupportSettings1438")}
        </button>
        <button type="button" onClick={() => void download()}>
          {tr("SupportSettings1439")}
        </button>
        <button
          type="button"
          className="danger"
          onClick={() => {
            diag.clear();
            setNotice(tr("SupportSettings1440"));
          }}
        >
          {tr("Composer377")}
        </button>
      </div>
      {notice && <p className="muted small">{notice}</p>}
      {open && (
        <pre className="diag-view">
          {entries.length === 0
            ? tr("SupportSettings1441")
            : entries
                .slice(-200)
                .map(
                  (e) =>
                    `${new Date(e.t).toLocaleTimeString()} ${e.level.toUpperCase()} [${e.cat}] ${e.msg}`,
                )
                .join("\n")}
        </pre>
      )}
    </div>
  );
}

/** Button card that opens the «Жалобы и предложения» form. */
export function FeedbackCard() {
  const [open, setOpen] = useState(false);
  return (
    <div className="card">
      <div className="setting-title">{tr("FeedbackModal471")}</div>
      <p className="muted small">{tr("SupportSettings1442")}</p>
      <button type="button" onClick={() => setOpen(true)}>
        {tr("Sidebar1322")}
      </button>
      <FeedbackModal open={open} onClose={() => setOpen(false)} />
    </div>
  );
}

/** Admin inbox of feedback reports. */
export function AdminFeedback() {
  const [reports, setReports] = useState<FeedbackReportDto[]>([]);
  const [error, setError] = useState<string | null>(null);
  const [expanded, setExpanded] = useState<string | null>(null);

  const load = async () => {
    try {
      setReports(await invoke<FeedbackReportDto[]>("admin_feedback"));
      setError(null);
    } catch (err) {
      setError(errorMessage(err));
    }
  };

  useEffect(() => {
    void load();
  }, []);

  async function setStatus(id: string, status: "new" | "resolved") {
    try {
      await invoke("admin_set_feedback_status", { id, status });
      await load();
    } catch (err) {
      setError(errorMessage(err));
    }
  }

  const fresh = reports.filter((r) => r.status === "new").length;
  return (
    <div className="card">
      <div className="slider-head">
        <span className="setting-title">{tr("SupportSettings1443")}</span>
        <strong>{fresh} {tr("SupportSettings1444")}</strong>
      </div>
      {error && <p className="error small">{error}</p>}
      {reports.length === 0 && !error && <p className="muted small">{tr("SupportSettings1445")}</p>}
      <div className="feedback-list">
        {reports.map((r) => (
          <div key={r.id} className={`feedback-item${r.status === "resolved" ? " resolved" : ""}`}>
            <div className="feedback-item-head">
              <strong>{KIND_LABEL[r.kind] ?? r.kind}</strong>
              <span className="muted small">
                {new Date(r.created_at).toLocaleString()} · {r.username ?? tr("SupportSettings1446")}
                {r.platform ? ` · ${r.platform}` : ""}
                {r.app_version ? ` · ${r.app_version}` : ""}
              </span>
            </div>
            <div className="feedback-item-text">{r.text}</div>
            {r.contact && <div className="muted small">{tr("SupportSettings1447")} {r.contact}</div>}
            <div className="row-actions">
              {r.logs && (
                <button type="button" onClick={() => setExpanded(expanded === r.id ? null : r.id)}>
                  {expanded === r.id ? tr("SupportSettings1448") : tr("SupportSettings1449")}
                </button>
              )}
              {r.status === "new" ? (
                <button type="button" onClick={() => void setStatus(r.id, "resolved")}>
                  {tr("SupportSettings1450")}
                </button>
              ) : (
                <button type="button" onClick={() => void setStatus(r.id, "new")}>
                  {tr("SupportSettings1451")}
                </button>
              )}
            </div>
            {expanded === r.id && r.logs && <pre className="diag-view">{r.logs}</pre>}
          </div>
        ))}
      </div>
    </div>
  );
}
