import { t as tr, subscribeLanguage } from "../i18n.ts";
import { useEffect, useState } from "react";
import { invoke } from "../bridge";
import { platformLabel } from "../diagnostics";
import { appVersion, exportDiagLogBounded } from "../logExport";
import { feedbackRoute, type FeedbackStatus } from "../developerFeedbackConfig";
import type { FeedbackKind, FeedbackRequest } from "../types";
import Icon from "./Icon";

function makeKINDS(): { value: FeedbackKind; label: string }[] { return [
  { value: "bug", label: tr("FeedbackModal467") },
  { value: "suggestion", label: tr("FeedbackModal468") },
  { value: "complaint", label: tr("FeedbackModal469") },
]; }
let KINDS: { value: FeedbackKind; label: string }[] = makeKINDS();
subscribeLanguage(() => { KINDS = makeKINDS(); });

const MAX_TEXT = 4000;

function developerError(err: unknown) {
  switch (err instanceof Error ? err.message : String(err)) {
    case "feedback_rate_limited": return tr("feedback.rate");
    case "feedback_too_large": return tr("feedback.size");
    case "feedback_unavailable": return tr("feedback.unavailable");
    case "feedback_disabled": return tr("feedback.disabled");
    default: return tr("feedback.network");
  }
}

/** «Жалобы и предложения»: available in Settings and on the login screen. */
export default function FeedbackModal({ open, onClose }: { open: boolean; onClose: () => void }) {
  const [kind, setKind] = useState<FeedbackKind>("bug");
  const [text, setText] = useState("");
  const [contact, setContact] = useState("");
  const [attachLogs, setAttachLogs] = useState(false);
  const [logs, setLogs] = useState<string | null>(null);
  const [status, setStatus] = useState<FeedbackStatus | null>(null);
  const [failed, setFailed] = useState(false);
  const [retry, setRetry] = useState(0);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [sent, setSent] = useState(false);

  useEffect(() => {
    if (!open) return;
    setKind("bug");
    setText("");
    setContact("");
    setAttachLogs(false);
    setLogs(null);
    setBusy(false);
    setError(null);
    setSent(false);
  }, [open]);

  useEffect(() => {
    if (!open) return;
    let active = true;
    setStatus(null);
    setFailed(false);
    invoke<FeedbackStatus>("developer_feedback_config_status").then(
      value => { if (active) setStatus(value); },
      () => { if (active) setFailed(true); },
    );
    return () => { active = false; };
  }, [open, retry]);

  useEffect(() => {
    if (!open || !attachLogs) return;
    let active = true;
    exportDiagLogBounded().then(
      snapshot => { if (active) setLogs(snapshot); },
      () => { if (active) setError(tr("feedback.logsError")); },
    );
    return () => { active = false; };
  }, [open, attachLogs]);

  useEffect(() => {
    if (!open) return;
    const onKey = (event: KeyboardEvent) => {
      if (event.key === "Escape" && !busy) onClose();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [open, onClose, busy]);

  if (!open) return null;
  const route = feedbackRoute(kind, status);
  const blocked = route !== "node" && route !== "developer";
  const disabled = busy || blocked || (attachLogs && logs === null);

  function chooseKind(next: FeedbackKind) {
    setKind(next);
    setError(null);
    setAttachLogs(false);
    setLogs(null);
  }

  async function submit(event: React.FormEvent) {
    event.preventDefault();
    if (disabled) return;
    const body = text.trim();
    if (!body) {
      setError(tr("FeedbackModal470"));
      return;
    }
    setBusy(true);
    setError(null);
    try {
      const request: FeedbackRequest = {
        kind,
        text: body,
        contact: contact.trim() || null,
        logs: attachLogs ? logs : null,
        platform: platformLabel(),
        app_version: await appVersion(),
      };
      if (route === "node") await invoke("submit_feedback", { request });
      else await invoke("submit_developer_feedback", { payload: request });
      setSent(true);
    } catch (err) {
      setError(route === "node" ? String(err) : developerError(err));
      if (route === "developer") setRetry(n => n + 1);
    } finally {
      setBusy(false);
    }
  }

  return (
    <div
      className="modal-backdrop"
      role="dialog"
      aria-modal="true"
      aria-label={tr("FeedbackModal471")}
      onClick={(event) => {
        if (event.target === event.currentTarget && !busy) onClose();
      }}
    >
      <div className="modal feedback-modal">
        <div className="modal-head">
          <h3>{tr("FeedbackModal471")}</h3>
          <button type="button" className="icon" onClick={onClose} disabled={busy} aria-label={tr("CallStartModal216")}>
            <Icon name="x" size={18} />
          </button>
        </div>

        {sent ? (
          <>
            <p>{kind === "complaint" ? tr("FeedbackModal472") : tr("feedback.sent")}</p>
            <button type="button" className="primary" onClick={onClose}>
              {tr("FeedbackModal473")}
            </button>
          </>
        ) : (
          <form onSubmit={submit} className="security-form">
            <div className="feedback-kinds" role="radiogroup" aria-label={tr("FeedbackModal474")}>
              {KINDS.map((item) => (
                <button
                  key={item.value}
                  type="button"
                  role="radio"
                  disabled={busy}
                  aria-checked={kind === item.value}
                  className={kind === item.value ? "primary" : ""}
                  onClick={() => chooseKind(item.value)}
                >
                  {item.label}
                </button>
              ))}
            </div>
            <p className="small" role="status">
              {route === "node" && tr("feedback.node")}
              {route === "developer" && tr("feedback.developer")}
              {route === "disabled" && tr("feedback.disabled")}
              {route === "unconfigured" && tr("feedback.unconfigured")}
              {route === "pending" && (failed ? tr("feedback.policyError") : tr("PinLockOverlay909"))}
            </p>
            {route === "pending" && failed && (
              <button type="button" onClick={() => setRetry(n => n + 1)}>{tr("MessageBubble796")}</button>
            )}
            <label className="field">
              <span className="muted small">{tr("ChatInfoModal285")}</span>
              <textarea
                className="feedback-text"
                disabled={busy}
                value={text}
                maxLength={MAX_TEXT}
                rows={5}
                onChange={(event) => setText(event.target.value)}
                placeholder={
                  kind === "bug" ? tr("FeedbackModal475") : tr("FeedbackModal476")
                }
                autoFocus
              />
            </label>
            <label className="field">
              <span className="muted small">{tr("FeedbackModal477")}</span>
              <input disabled={busy} value={contact} maxLength={200} onChange={(event) => setContact(event.target.value)} />
            </label>
            <label className="check-row">
              <input
                type="checkbox"
                disabled={busy || blocked}
                checked={attachLogs}
                onChange={(event) => {
                  setLogs(null);
                  setAttachLogs(event.target.checked);
                }}
              />
              <span>{tr("FeedbackModal478")}</span>
            </label>
            {attachLogs && logs && (
              <details>
                <summary>{tr("feedback.preview")}</summary>
                <pre style={{ maxHeight: "25vh", overflow: "auto", whiteSpace: "pre-wrap", overflowWrap: "anywhere" }}>{logs}</pre>
              </details>
            )}
            {error && <p className="error small">{error}</p>}
            <button type="submit" className="primary" disabled={disabled}>
              {busy ? tr("FeedbackModal479") : tr("ChannelComments242")}
            </button>
          </form>
        )}
      </div>
    </div>
  );
}
