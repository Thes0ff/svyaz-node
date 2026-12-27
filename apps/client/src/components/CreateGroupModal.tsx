import { t as tr } from "../i18n.ts";
import { useEffect, useState } from "react";
import type { UserSearchResult } from "../types";
import Icon from "./Icon";
import UserPicker from "./UserPicker";

export type CreateChatKind = "group" | "channel";

export default function CreateGroupModal({
  open,
  busy,
  onClose,
  onCreate,
}: {
  open: boolean;
  busy: boolean;
  onClose: () => void;
  onCreate: (
    title: string,
    description: string | null,
    inviteeIds: string[],
    isChannel: boolean,
    commentsEnabled: boolean,
    memberHandles: string[],
  ) => Promise<void>;
}) {
  const [kind, setKind] = useState<CreateChatKind>("group");
  const [commentsEnabled, setCommentsEnabled] = useState(true);
  const [title, setTitle] = useState("");
  const [description, setDescription] = useState("");
  const [selected, setSelected] = useState<UserSearchResult[]>([]);
  const [error, setError] = useState<string | null>(null);
  const [submitting, setSubmitting] = useState(false);

  const isChannel = kind === "channel";

  useEffect(() => {
    if (open) {
      setKind("group");
      setCommentsEnabled(true);
      setTitle("");
      setDescription("");
      setSelected([]);
      setError(null);
      setSubmitting(false);
    }
  }, [open]);

  useEffect(() => {
    if (!open) return;
    const onKey = (event: KeyboardEvent) => {
      if (event.key === "Escape" && !submitting) onClose();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [open, onClose, submitting]);

  if (!open) return null;

  async function submit(event: React.FormEvent) {
    event.preventDefault();
    const cleanTitle = title.trim();
    if (!cleanTitle) {
      setError(isChannel ? tr("CreateGroupModal385") : tr("CreateGroupModal386"));
      return;
    }
    setSubmitting(true);
    setError(null);
    try {
      const cleanDescription = description.trim();
      // Local accounts go through the pending-invite flow; `name@node` rows
      // become federated members of the group owned by this node.
      const inviteeIds = selected
        .filter((user) => !user.node_id)
        .map((user) => user.user_id);
      const memberHandles = selected
        .filter((user) => Boolean(user.node_id))
        .map((user) => user.username);
      await onCreate(
        cleanTitle,
        cleanDescription || null,
        inviteeIds,
        isChannel,
        isChannel ? commentsEnabled : false,
        memberHandles,
      );
      onClose();
    } catch (err) {
      setError(String(err));
    } finally {
      setSubmitting(false);
    }
  }

  return (
    <div
      className="modal-backdrop"
      role="dialog"
      aria-modal="true"
      aria-label={isChannel ? tr("CreateGroupModal387") : tr("CreateGroupModal388")}
      onClick={(event) => {
        if (event.target === event.currentTarget && !submitting) onClose();
      }}
    >
      <form className="modal create-group-modal" onSubmit={submit}>
        <div className="modal-head">
          <div className="modal-head-title">
            <span className="icon-badge kind-photo">
              <Icon name={isChannel ? "megaphone" : "users"} size={16} />
            </span>
            <h3>{isChannel ? tr("CreateGroupModal389") : tr("CreateGroupModal390")}</h3>
          </div>
          <button
            type="button"
            className="icon"
            onClick={onClose}
            disabled={submitting}
            aria-label={tr("CallStartModal216")}
          >
            <Icon name="x" size={18} />
          </button>
        </div>

        <div className="segmented create-kind-toggle" role="tablist" aria-label={tr("CreateGroupModal391")}>
          <button
            type="button"
            role="tab"
            aria-selected={!isChannel}
            className={!isChannel ? "segmented-item active" : "segmented-item"}
            onClick={() => setKind("group")}
            disabled={submitting}
          >
            <Icon name="users" size={16} />
            <span>{tr("CreateGroupModal392")}</span>
          </button>
          <button
            type="button"
            role="tab"
            aria-selected={isChannel}
            className={isChannel ? "segmented-item active" : "segmented-item"}
            onClick={() => setKind("channel")}
            disabled={submitting}
          >
            <Icon name="megaphone" size={16} />
            <span>{tr("ChatView327")}</span>
          </button>
        </div>

        <p className="muted small">
          {isChannel
            ? tr("CreateGroupModal393")
            : tr("CreateGroupModal394")}
        </p>

        <label className="field">
          <span className="field-label">{isChannel ? tr("CreateGroupModal395") : tr("CreateGroupModal396")}</span>
          <input
            autoFocus
            value={title}
            maxLength={64}
            placeholder={isChannel ? tr("CreateGroupModal397") : tr("CreateGroupModal398")}
            onChange={(event) => setTitle(event.target.value)}
          />
        </label>
        <label className="field">
          <span className="field-label">{tr("CreateGroupModal399")}</span>
          <textarea
            value={description}
            maxLength={500}
            rows={2}
            placeholder={isChannel ? tr("CreateGroupModal400") : tr("CreateGroupModal401")}
            onChange={(event) => setDescription(event.target.value)}
          />
        </label>

        {isChannel && (
          <div className="settings-row channel-comments-toggle">
            <div>
              <div className="setting-title">{tr("CreateGroupModal402")}</div>
              <div className="muted small">
                {tr("CreateGroupModal403")}
              </div>
            </div>
            <button
              type="button"
              role="switch"
              aria-checked={commentsEnabled}
              aria-label={tr("CreateGroupModal402")}
              className={`switch ${commentsEnabled ? "on" : ""}`}
              onClick={() => setCommentsEnabled((value) => !value)}
              disabled={submitting}
            >
              <span className="switch-knob" />
            </button>
          </div>
        )}

        <div className="field">
          <span className="field-label">{tr("CreateGroupModal404")}</span>
          <UserPicker selected={selected} onChange={setSelected} />
        </div>
        {error && <div className="error">{error}</div>}
        <div className="modal-actions">
          <button type="button" onClick={onClose} disabled={submitting}>
            {tr("ChatInfoModal289")}
          </button>
          <button type="submit" className="primary" disabled={submitting || busy}>
            {submitting
              ? tr("CreateGroupModal405")
              : isChannel
                ? tr("CreateGroupModal406")
                : tr("CreateGroupModal407")}
          </button>
        </div>
      </form>
    </div>
  );
}
