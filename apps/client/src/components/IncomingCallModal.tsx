import { t as tr } from "../i18n.ts";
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
  const kindLabel = call.kind === "video" ? tr("ChatView337") : tr("ChatView336");

  return (
    <div className="modal-backdrop call-incoming-backdrop">
      <div className="modal call-incoming">
        <div className="call-incoming-avatar">
          {initiator ? initiator.username.slice(0, 1).toUpperCase() : "?"}
        </div>
        <div className="call-incoming-kind">{kindLabel}</div>
        <h2 className="call-incoming-name">{initiator?.username ?? tr("App1")}</h2>
        {groupTitle && <div className="muted small">{tr("IncomingCallModal584")}{groupTitle}»</div>}
        {call.peer_node_name ? (
          <div
            className="muted small federation-mark"
            title={tr("CallOverlay187")}
          >
            {tr("IncomingCallModal585")} {call.peer_node_name}
          </div>
        ) : null}
        {others.length > 0 && (
          <div className="muted small">
            {tr("IncomingCallModal586")} {others.map((p) => p.username).join(", ")}
          </div>
        )}
        <div className="call-incoming-actions">
          <button className="call-btn decline" onClick={onDecline} title={tr("ToastApp51")}>
            <Icon name="phone-off" size={22} />
            <span>{tr("ToastApp51")}</span>
          </button>
          <button className="call-btn accept" onClick={onAccept} title={tr("IncomingCallModal587")}>
            <Icon name={call.kind === "video" ? "video-cam" : "phone"} size={22} />
            <span>{tr("IncomingCallModal587")}</span>
          </button>
        </div>
        <div className="muted tiny call-incoming-secure">
          <Icon name="lock" size={12} /> {tr("CallOverlay182")}
        </div>
      </div>
    </div>
  );
}
