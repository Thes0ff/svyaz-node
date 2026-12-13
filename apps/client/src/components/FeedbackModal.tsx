import { useEffect, useState } from "react";
import { invoke } from "../bridge";
import { platformLabel } from "../diagnostics";
import { appVersion, exportDiagLog } from "../logExport";
import type { FeedbackKind, FeedbackRequest } from "../types";
import Icon from "./Icon";

const KINDS: { value: FeedbackKind; label: string }[] = [
  { value: "bug", label: "Ошибка / баг" },
  { value: "suggestion", label: "Предложение" },
  { value: "complaint", label: "Жалоба" },
];

const MAX_TEXT = 4000;

/** «Жалобы и предложения»: available in Settings and on the login screen. */
export default function FeedbackModal({ open, onClose }: { open: boolean; onClose: () => void }) {
  const [kind, setKind] = useState<FeedbackKind>("bug");
  const [text, setText] = useState("");
  const [contact, setContact] = useState("");
  const [attachLogs, setAttachLogs] = useState(true);
  const [logsTouched, setLogsTouched] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [sent, setSent] = useState(false);

  useEffect(() => {
    if (!open) return;
    setKind("bug");
    setText("");
    setContact("");
    setAttachLogs(true);
    setLogsTouched(false);
    setBusy(false);
    setError(null);
    setSent(false);
  }, [open]);

  useEffect(() => {
    if (!open) return;
    const onKey = (event: KeyboardEvent) => {
      if (event.key === "Escape" && !busy) onClose();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [open, onClose, busy]);

  if (!open) return null;

  function chooseKind(next: FeedbackKind) {
    setKind(next);
    // Logs are on by default for bugs; the user's explicit choice wins.
    if (!logsTouched) setAttachLogs(next === "bug");
  }

  async function submit(event: React.FormEvent) {
    event.preventDefault();
    const body = text.trim();
    if (!body) {
      setError("Опишите проблему или предложение");
      return;
    }
    setBusy(true);
    setError(null);
    try {
      const request: FeedbackRequest = {
        kind,
        text: body,
        contact: contact.trim() || null,
        logs: attachLogs ? await exportDiagLog() : null,
        platform: platformLabel(),
        app_version: await appVersion(),
      };
      await invoke("submit_feedback", { request });
      setSent(true);
    } catch (err) {
      setError(String(err));
    } finally {
      setBusy(false);
    }
  }

  return (
    <div
      className="modal-backdrop"
      role="dialog"
      aria-modal="true"
      aria-label="Жалобы и предложения"
      onClick={(event) => {
        if (event.target === event.currentTarget && !busy) onClose();
      }}
    >
      <div className="modal feedback-modal">
        <div className="modal-head">
          <h3>Жалобы и предложения</h3>
          <button type="button" className="icon" onClick={onClose} disabled={busy} aria-label="Закрыть">
            <Icon name="x" size={18} />
          </button>
        </div>

        {sent ? (
          <>
            <p>Спасибо! Обращение отправлено администратору.</p>
            <button type="button" className="primary" onClick={onClose}>
              Готово
            </button>
          </>
        ) : (
          <form onSubmit={submit} className="security-form">
            <div className="feedback-kinds" role="radiogroup" aria-label="Тип обращения">
              {KINDS.map((item) => (
                <button
                  key={item.value}
                  type="button"
                  role="radio"
                  aria-checked={kind === item.value}
                  className={kind === item.value ? "primary" : ""}
                  onClick={() => chooseKind(item.value)}
                >
                  {item.label}
                </button>
              ))}
            </div>
            <label className="field">
              <span className="muted small">Описание</span>
              <textarea
                className="feedback-text"
                value={text}
                maxLength={MAX_TEXT}
                rows={5}
                onChange={(event) => setText(event.target.value)}
                placeholder={
                  kind === "bug" ? "Что произошло и как это повторить?" : "Расскажите подробнее"
                }
                autoFocus
              />
            </label>
            <label className="field">
              <span className="muted small">Как с вами связаться (необязательно)</span>
              <input value={contact} maxLength={200} onChange={(event) => setContact(event.target.value)} />
            </label>
            <label className="check-row">
              <input
                type="checkbox"
                checked={attachLogs}
                onChange={(event) => {
                  setLogsTouched(true);
                  setAttachLogs(event.target.checked);
                }}
              />
              <span>Прикрепить технические логи (без переписок и паролей)</span>
            </label>
            {error && <p className="error small">{error}</p>}
            <button type="submit" className="primary" disabled={busy}>
              {busy ? "Отправка…" : "Отправить"}
            </button>
          </form>
        )}
      </div>
    </div>
  );
}
