import { useEffect, useState, useSyncExternalStore } from "react";
import { invoke } from "../bridge";
import { diag } from "../diagnostics";
import { errorMessage } from "../errorText";
import { copyToClipboard, downloadText, exportDiagLog } from "../logExport";
import type { FeedbackKind, FeedbackReportDto } from "../types";
import FeedbackModal from "./FeedbackModal";

const KIND_LABEL: Record<FeedbackKind, string> = {
  bug: "Ошибка",
  suggestion: "Предложение",
  complaint: "Жалоба",
};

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
    setNotice(ok ? "Логи скопированы" : "Не удалось скопировать");
  }

  async function download() {
    const stamp = new Date().toISOString().slice(0, 19).replace(/[:T]/g, "-");
    downloadText(`svyaz-node-log-${stamp}.txt`, await exportDiagLog());
  }

  return (
    <div className="card">
      <div className="setting-title">Диагностика и логи</div>
      <p className="muted small">
        Технический журнал последних {entries.length} событий: сеть, подключение, ошибки. Переписки,
        пароли и ключи в него не попадают.
      </p>
      <div className="row-actions">
        <button type="button" onClick={() => setOpen((v) => !v)}>
          {open ? "Скрыть" : "Показать"}
        </button>
        <button type="button" onClick={() => void copy()}>
          Скопировать логи
        </button>
        <button type="button" onClick={() => void download()}>
          Скачать лог
        </button>
        <button
          type="button"
          className="danger"
          onClick={() => {
            diag.clear();
            setNotice("Журнал очищен");
          }}
        >
          Очистить
        </button>
      </div>
      {notice && <p className="muted small">{notice}</p>}
      {open && (
        <pre className="diag-view">
          {entries.length === 0
            ? "Журнал пуст"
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
      <div className="setting-title">Жалобы и предложения</div>
      <p className="muted small">Сообщите об ошибке или предложите улучшение — обращение получит администратор.</p>
      <button type="button" onClick={() => setOpen(true)}>
        Написать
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
        <span className="setting-title">Обращения пользователей</span>
        <strong>{fresh} новых</strong>
      </div>
      {error && <p className="error small">{error}</p>}
      {reports.length === 0 && !error && <p className="muted small">Обращений пока нет.</p>}
      <div className="feedback-list">
        {reports.map((r) => (
          <div key={r.id} className={`feedback-item${r.status === "resolved" ? " resolved" : ""}`}>
            <div className="feedback-item-head">
              <strong>{KIND_LABEL[r.kind] ?? r.kind}</strong>
              <span className="muted small">
                {new Date(r.created_at).toLocaleString()} · {r.username ?? "без входа"}
                {r.platform ? ` · ${r.platform}` : ""}
                {r.app_version ? ` · ${r.app_version}` : ""}
              </span>
            </div>
            <div className="feedback-item-text">{r.text}</div>
            {r.contact && <div className="muted small">Контакт: {r.contact}</div>}
            <div className="row-actions">
              {r.logs && (
                <button type="button" onClick={() => setExpanded(expanded === r.id ? null : r.id)}>
                  {expanded === r.id ? "Скрыть логи" : "Логи"}
                </button>
              )}
              {r.status === "new" ? (
                <button type="button" onClick={() => void setStatus(r.id, "resolved")}>
                  Решено
                </button>
              ) : (
                <button type="button" onClick={() => void setStatus(r.id, "new")}>
                  Открыть снова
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
