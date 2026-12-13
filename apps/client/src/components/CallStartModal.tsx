import { useEffect, useState } from "react";
import type { CallKind, E2eMemberInfo } from "../types";
import Icon from "./Icon";

/**
 * Group-call participant picker. Only the people ticked here are invited —
 * everyone else in the group never receives `CallIncoming`.
 */
export default function CallStartModal({
  open,
  busy,
  chatTitle,
  members,
  initialKind,
  onClose,
  onStart,
}: {
  open: boolean;
  busy: boolean;
  chatTitle: string;
  members: E2eMemberInfo[];
  initialKind: CallKind;
  onClose: () => void;
  onStart: (kind: CallKind, inviteeIds: string[]) => Promise<void>;
}) {
  const [kind, setKind] = useState<CallKind>(initialKind);
  const [selected, setSelected] = useState<Set<string>>(new Set());

  useEffect(() => {
    if (open) {
      setKind(initialKind);
      setSelected(new Set());
    }
  }, [open, initialKind]);

  if (!open) return null;

  const allSelected = members.length > 0 && selected.size === members.length;

  function toggle(id: string) {
    setSelected((current) => {
      const next = new Set(current);
      if (next.has(id)) next.delete(id);
      else next.add(id);
      return next;
    });
  }

  function selectAll() {
    setSelected(new Set(members.map((m) => m.user_id)));
  }

  function selectNone() {
    setSelected(new Set());
  }

  const count = selected.size;
  const label =
    kind === "video"
      ? `Начать видеозвонок (${count})`
      : `Начать аудиозвонок (${count})`;

  return (
    <div className="modal-backdrop" onClick={onClose}>
      <div className="modal call-start" onClick={(event) => event.stopPropagation()}>
        <div className="modal-head">
          <h3>Позвонить в «{chatTitle}»</h3>
          <button className="icon" onClick={onClose} title="Закрыть">
            <Icon name="x" size={18} />
          </button>
        </div>

        <div className="call-kind-toggle">
          <button
            className={`seg ${kind === "audio" ? "on" : ""}`}
            onClick={() => setKind("audio")}
            type="button"
          >
            <Icon name="phone" size={15} /> Аудио
          </button>
          <button
            className={`seg ${kind === "video" ? "on" : ""}`}
            onClick={() => setKind("video")}
            type="button"
          >
            <Icon name="video-cam" size={15} /> Видео
          </button>
        </div>

        <div className="call-pick-head">
          <span className="muted small">Кого пригласить в звонок</span>
          <div className="call-pick-actions">
            <button className="link" type="button" onClick={selectAll}>
              {allSelected ? "Все выбраны" : "Выбрать всех"}
            </button>
            <button className="link" type="button" onClick={selectNone} disabled={count === 0}>
              Снять всех
            </button>
          </div>
        </div>

        <div className="call-members">
          {members.length === 0 && (
            <div className="muted small">В группе пока нет других участников.</div>
          )}
          {members.map((member) => (
            <label key={member.user_id} className="call-member">
              <input
                type="checkbox"
                checked={selected.has(member.user_id)}
                onChange={() => toggle(member.user_id)}
              />
              <span className="avatar small-avatar">
                {member.username.slice(0, 1).toUpperCase()}
              </span>
              <span className="call-member-name">{member.username}</span>
            </label>
          ))}
        </div>

        <div className="call-pick-foot">
          <span className="muted small">Выбрано: {count}</span>
          <button
            className="primary"
            type="button"
            disabled={busy || count === 0}
            onClick={() => void onStart(kind, [...selected])}
          >
            {label}
          </button>
        </div>
      </div>
    </div>
  );
}
