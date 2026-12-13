import { useEffect, useState } from "react";
import type { MessageView } from "../types";
import Icon from "./Icon";

export default function EditMessageModal({
  target,
  busy,
  onClose,
  onSave,
}: {
  target: MessageView | null;
  busy: boolean;
  onClose: () => void;
  onSave: (body: string) => Promise<void>;
}) {
  const [body, setBody] = useState("");

  useEffect(() => {
    if (target) setBody(target.body ?? "");
  }, [target]);

  useEffect(() => {
    if (!target) return;
    const onKey = (event: KeyboardEvent) => {
      if (event.key === "Escape") onClose();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [target, onClose]);

  if (!target) return null;

  const trimmed = body.trim();
  const canSave = trimmed.length > 0 && trimmed !== (target.body ?? "") && !busy;

  async function submit(event: React.FormEvent) {
    event.preventDefault();
    if (!canSave) return;
    await onSave(trimmed);
  }

  return (
    <div
      className="modal-backdrop"
      role="dialog"
      aria-modal="true"
      aria-label="Редактировать сообщение"
      onClick={(event) => {
        if (event.target === event.currentTarget) onClose();
      }}
    >
      <form className="modal edit-modal" onSubmit={submit}>
        <div className="modal-head">
          <h3>Редактировать сообщение</h3>
          <button type="button" className="icon" onClick={onClose} aria-label="Закрыть">
            <Icon name="x" size={18} />
          </button>
        </div>
        <textarea
          autoFocus
          value={body}
          onChange={(event) => setBody(event.target.value)}
          rows={4}
          maxLength={4000}
        />
        <div className="edit-modal-actions">
          <span className="muted small">
            После сохранения текст перешифруется для всех участников.
          </span>
          <button type="submit" className="send" disabled={!canSave}>
            Сохранить
          </button>
        </div>
      </form>
    </div>
  );
}
