import { t as tr } from "../i18n.ts";
import { useMemo, useState } from "react";
import type { ChatView, MessageView } from "../types";
import Avatar from "./Avatar";
import { matchesChatName } from "../chatSort";
import Icon from "./Icon";

export default function ForwardModal({
  message,
  chats,
  onClose,
  onPick,
}: {
  message: MessageView | null;
  chats: ChatView[];
  onClose: () => void;
  onPick: (chatId: string) => void;
}) {
  const [query, setQuery] = useState("");
  const filtered = useMemo(() => {
    const needle = query.trim().toLowerCase();
    if (!needle) return chats;
    return chats.filter((chat) => matchesChatName(chat, needle));
  }, [chats, query]);

  if (!message) return null;

  return (
    <div className="modal-backdrop" onClick={onClose}>
      <div className="modal forward-modal" onClick={(event) => event.stopPropagation()}>
        <header className="modal-head">
          <h3>{tr("ForwardModal510")}</h3>
          <button type="button" className="icon" onClick={onClose} aria-label={tr("CallStartModal216")}>
            <Icon name="x" size={18} />
          </button>
        </header>
        <input
          autoFocus
          value={query}
          onChange={(event) => setQuery(event.target.value)}
          placeholder={tr("ForwardModal511")}
        />
        <div className="forward-list">
          {filtered.length === 0 && <div className="muted small">{tr("ForwardModal512")}</div>}
          {filtered.map((chat) => (
            <button
              key={chat.id}
              type="button"
              className="forward-item"
              onClick={() => onPick(chat.id)}
            >
              <Avatar avatarId={chat.avatar_id} hash={chat.avatar_hash} name={chat.title} />
              <span className="forward-title">{chat.title}</span>
              {chat.kind === "group" && <span className="muted small">{tr("App49")}</span>}
            </button>
          ))}
        </div>
      </div>
    </div>
  );
}
