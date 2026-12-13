import type { CallDto } from "../types";
import Icon from "./Icon";

/** Full-screen invite shown only to participants the initiator ticked. */
export default function IncomingCallModal({
  call,
  meId,
  groupTitle,
  onAccept,
  onDecline,
}: {
  call: CallDto;
  meId: string;
  groupTitle: string | null;
  onAccept: () => void;
  onDecline: () => void;
}) {
  const initiator = call.participants.find((p) => p.user_id === call.initiator_id);
  const others = call.participants.filter(
    (p) => p.user_id !== meId && p.user_id !== call.initiator_id,
  );
  const kindLabel = call.kind === "video" ? "Видеозвонок" : "Аудиозвонок";

  return (
    <div className="modal-backdrop call-incoming-backdrop">
      <div className="modal call-incoming">
        <div className="call-incoming-avatar">
          {initiator ? initiator.username.slice(0, 1).toUpperCase() : "?"}
        </div>
        <div className="call-incoming-kind">{kindLabel}</div>
        <h2 className="call-incoming-name">{initiator?.username ?? "Звонок"}</h2>
        {groupTitle && <div className="muted small">Группа «{groupTitle}»</div>}
        {call.peer_node_name ? (
          <div
            className="muted small federation-mark"
            title="Узел собеседника в федерации"
          >
            Узел: {call.peer_node_name}
          </div>
        ) : null}
        {others.length > 0 && (
          <div className="muted small">
            Также приглашены: {others.map((p) => p.username).join(", ")}
          </div>
        )}
        <div className="call-incoming-actions">
          <button className="call-btn decline" onClick={onDecline} title="Отклонить">
            <Icon name="phone-off" size={22} />
            <span>Отклонить</span>
          </button>
          <button className="call-btn accept" onClick={onAccept} title="Ответить">
            <Icon name={call.kind === "video" ? "video-cam" : "phone"} size={22} />
            <span>Ответить</span>
          </button>
        </div>
        <div className="muted tiny call-incoming-secure">
          <Icon name="lock" size={12} /> Защищённый звонок
        </div>
      </div>
    </div>
  );
}
