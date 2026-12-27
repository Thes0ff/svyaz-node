import { t as tr } from "../i18n.ts";
import { useEffect, useState } from "react";
import { invoke } from "../bridge";
import type {
  ChatE2eInfo,
  ChatMemberRole,
  ChatView,
  GroupFederationStatus,
  GroupInviteInfo,
  UserSearchResult,
} from "../types";
import Avatar from "./Avatar";
import PerkBadge from "./PerkBadge";
import Icon from "./Icon";
import UserPicker from "./UserPicker";

export default function GroupInfoModal({
  open,
  chat,
  info,
  meId,
  inviteRevision,
  busy,
  onClose,
  onRename,
  onKick,
  onSetRole,
  onLeave,
  onUpdateChannelSettings,
}: {
  open: boolean;
  chat: ChatView | null;
  info: ChatE2eInfo | null;
  meId: string;
  inviteRevision: number;
  busy: boolean;
  onClose: () => void;
  onRename: (title: string) => Promise<void>;
  onKick: (userId: string) => Promise<void>;
  onSetRole: (userId: string, role: ChatMemberRole) => Promise<void>;
  onLeave: () => Promise<void>;
  onUpdateChannelSettings: (commentsEnabled: boolean) => Promise<void>;
}) {
  const [title, setTitle] = useState("");
  const [invites, setInvites] = useState<GroupInviteInfo[]>([]);
  const [inviteOpen, setInviteOpen] = useState(false);
  const [inviteSelected, setInviteSelected] = useState<UserSearchResult[]>([]);
  const [inviteBusy, setInviteBusy] = useState(false);
  const [inviteError, setInviteError] = useState<string | null>(null);
  const [channelBusy, setChannelBusy] = useState(false);
  const [channelError, setChannelError] = useState<string | null>(null);
  const [federation, setFederation] = useState<GroupFederationStatus | null>(null);

  // Passive owner-node status: a dark owner is a hint, never a blocking error.
  useEffect(() => {
    const id = chat?.id;
    if (!open || !id || !chat?.owner_node_id) {
      setFederation(null);
      return;
    }
    let cancelled = false;
    void invoke<GroupFederationStatus>("chat_federation_status", { chatId: id })
      .then((status) => {
        if (!cancelled) setFederation(status);
      })
      .catch(() => {
        if (!cancelled) setFederation(null);
      });
    return () => {
      cancelled = true;
    };
  }, [open, chat?.id, chat?.owner_node_id]);

  useEffect(() => {
    if (open) setTitle(chat?.title ?? "");
  }, [open, chat?.title]);

  const chatId = chat?.id;
  const isAdminChat = chat?.kind === "group" && chat.role === "admin";
  const isChannel = Boolean(chat?.is_channel);
  const canManageChannelSettings = Boolean(
    chat && isChannel && chat.role === "admin" && !chat.is_official,
  );

  // Pending invitations must stay fresh while the card is open.
  useEffect(() => {
    if (!open || !chatId || !isAdminChat) {
      setInvites([]);
      return;
    }
    let cancelled = false;
    void invoke<GroupInviteInfo[]>("group_chat_invites", { chatId })
      .then((rows) => {
        if (!cancelled) setInvites(rows);
      })
      .catch(() => {
        if (!cancelled) setInvites([]);
      });
    return () => {
      cancelled = true;
    };
  }, [open, chatId, isAdminChat, inviteRevision]);

  useEffect(() => {
    if (!open) {
      setInviteOpen(false);
      setInviteSelected([]);
      setInviteError(null);
    }
  }, [open]);

  useEffect(() => {
    if (!open) return;
    const onKey = (event: KeyboardEvent) => {
      if (event.key === "Escape") onClose();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [open, onClose]);

  if (!open || !chat) return null;
  const members = info?.members ?? [];
  const isAdmin = chat.role === "admin";
  const titleChanged = title.trim().length > 0 && title.trim() !== chat.title;

  async function submitRename(event: React.FormEvent) {
    event.preventDefault();
    if (!titleChanged) return;
    await onRename(title.trim());
  }

  async function sendInvites() {
    if (!chat || inviteSelected.length === 0) return;
    setInviteBusy(true);
    setInviteError(null);
    try {
      // Remote directory rows are added directly on the owner node; local
      // accounts keep the pending-invite flow.
      const remote = inviteSelected.filter((user) => Boolean(user.node_id));
      for (const user of remote) {
        await invoke("add_member", { chatId: chat.id, username: user.username });
      }
      const local = inviteSelected.filter((user) => !user.node_id);
      if (local.length > 0) {
        const rows = await invoke<GroupInviteInfo[]>("invite_to_group", {
          chatId: chat.id,
          userIds: local.map((user) => user.user_id),
        });
        setInvites(rows);
      }
      setInviteSelected([]);
      setInviteOpen(false);
    } catch (err) {
      setInviteError(String(err));
    } finally {
      setInviteBusy(false);
    }
  }

  async function cancelInvite(inviteId: string) {
    if (!chat) return;
    setInviteBusy(true);
    setInviteError(null);
    try {
      const rows = await invoke<GroupInviteInfo[]>("cancel_group_invite", {
        chatId: chat.id,
        inviteId,
      });
      setInvites(rows);
    } catch (err) {
      setInviteError(String(err));
    } finally {
      setInviteBusy(false);
    }
  }

  async function toggleComments(next: boolean) {
    if (!chat || channelBusy) return;
    setChannelBusy(true);
    setChannelError(null);
    try {
      await onUpdateChannelSettings(next);
    } catch (err) {
      setChannelError(String(err));
    } finally {
      setChannelBusy(false);
    }
  }

  return (
    <div
      className="modal-backdrop"
      role="dialog"
      aria-modal="true"
      aria-label={tr("ChatView339")}
      onClick={(event) => {
        if (event.target === event.currentTarget) onClose();
      }}
    >
      <div className="modal group-modal">
        <div className="modal-head">
          <h3>
            {isChannel ? tr("GroupInfoModal521") : tr("GroupInfoModal522")} · {members.length || "…"}
            {chat.is_official && (
              <span className="official-inline" title={tr("ChatView332")}>
                <Icon name="badge-check" size={14} />
              </span>
            )}
          </h3>
          <button className="icon" onClick={onClose} aria-label={tr("CallStartModal216")}>
            <Icon name="x" size={18} />
          </button>
        </div>

        {chat.owner_node_id && (
          <div className="group-federation">
            <span className="node-badge">
              <Icon name="globe" size={12} /> {tr("GroupInfoModal523")}
            </span>
            <div className="muted small">
              {tr("GroupInfoModal524")} {chat.owner_node_name || chat.owner_node_id}
            </div>
            {federation && !federation.reachable && (
              <div className="notice small">
                {tr("GroupInfoModal525")}
                {federation.pending_events > 0 && tr("GroupInfoModal526", { v0: federation.pending_events })}
              </div>
            )}
          </div>
        )}

        {isAdmin && !chat.is_official ? (
          <form className="group-rename" onSubmit={submitRename}>
            <input
              value={title}
              onChange={(event) => setTitle(event.target.value)}
              maxLength={80}
              placeholder={isChannel ? tr("CreateGroupModal395") : tr("CreateGroupModal396")}
            />
            <button type="submit" disabled={busy || !titleChanged}>
              {tr("GroupInfoModal527")}
            </button>
          </form>
        ) : (
          <div className="group-title-readonly">
            {chat.title}
            {chat.is_official && (
              <span className="muted small official-note">
                {tr("GroupInfoModal528")}
              </span>
            )}
          </div>
        )}

        {canManageChannelSettings && (
          <div className="channel-settings-block">
            <div className="settings-row">
              <div>
                <div className="setting-title">{tr("GroupInfoModal529")}</div>
                <div className="muted small">
                  {tr("GroupInfoModal530")}
                </div>
              </div>
              <button
                type="button"
                role="switch"
                aria-checked={chat.comments_enabled}
                aria-label={tr("GroupInfoModal529")}
                className={`switch ${chat.comments_enabled ? "on" : ""}`}
                disabled={channelBusy}
                onClick={() => void toggleComments(!chat.comments_enabled)}
              >
                <span className="switch-knob" />
              </button>
            </div>
            {channelError && <div className="error small">{channelError}</div>}
          </div>
        )}

        {isAdmin && (
          <div className="chat-info-invites">
            <div className="settings-row">
              <div>
                <div className="setting-title">{tr("ChatInfoModal292")}</div>
                <div className="muted small">
                  {tr("ChatInfoModal293")}
                </div>
              </div>
              <button
                type="button"
                className="small-btn"
                onClick={() => setInviteOpen((value) => !value)}
              >
                {inviteOpen ? tr("CallOverlay180") : tr("ChatInfoModal294")}
              </button>
            </div>
            {inviteOpen && (
              <div className="chat-info-invite-picker">
                <UserPicker
                  selected={inviteSelected}
                  onChange={setInviteSelected}
                  existingMemberIds={members.map((member) => member.user_id)}
                  pendingInviteUserIds={invites.map((invite) => invite.invitee_id)}
                />
                <div className="modal-actions">
                  <button
                    type="button"
                    onClick={() => {
                      setInviteOpen(false);
                      setInviteSelected([]);
                    }}
                    disabled={inviteBusy}
                  >
                    {tr("ChatInfoModal289")}
                  </button>
                  <button
                    type="button"
                    className="primary"
                    disabled={inviteBusy || inviteSelected.length === 0}
                    onClick={() => void sendInvites()}
                  >
                    {inviteBusy ? tr("ChatInfoModal295") : tr("ChatInfoModal296", { v0: inviteSelected.length })}
                  </button>
                </div>
              </div>
            )}
            {inviteError && <div className="error small">{inviteError}</div>}
            {invites.length > 0 && (
              <div className="pending-invites">
                <div className="setting-title">{tr("ChatInfoModal297")}{invites.length})</div>
                {invites.map((invite) => (
                  <div className="pending-invite-row" key={invite.id}>
                    <Avatar
                      className="user-picker-avatar"
                      avatarId={invite.avatar_id}
                      hash={invite.avatar_hash}
                      name={invite.invitee_username}
                    />
                    <span className="user-picker-main">
                      <span className="user-picker-name">
                        {invite.invitee_display_name || invite.invitee_username}
                      </span>
                      <span className="muted small">@{invite.invitee_username}</span>
                    </span>
                    <button
                      type="button"
                      className="ghost small-btn"
                      disabled={inviteBusy}
                      onClick={() => void cancelInvite(invite.id)}
                    >
                      {tr("ChatInfoModal298")}
                    </button>
                  </div>
                ))}
              </div>
            )}
          </div>
        )}

        <div className="e2e-list">
          {members.length === 0 && (
            <div className="muted small">{tr("GroupInfoModal531")}</div>
          )}
          {members.map((member) => {
            const self = member.user_id === meId || member.is_me;
            return (
              <div className="e2e-row group-row" key={member.user_id}>
                <Avatar
                  className="e2e-avatar"
                  user={member}
                  avatarId={member.avatar_id}
                  hash={member.avatar_hash}
                  name={member.username}
                />
                <span className="e2e-name">
                  {member.username}<PerkBadge user={member} />
                  {member.is_me ? tr("ChatInfoModal272") : ""}
                  {member.role === "admin" && (
                    <span className="e2e-role" title={tr("GroupInfoModal532")}>
                      {tr("GroupInfoModal533")}
                    </span>
                  )}
                </span>
                {isAdmin && !self && (
                  <span className="group-row-actions">
                    <button
                      type="button"
                      className="mini-btn"
                      disabled={busy}
                      title={member.role === "admin" ? tr("GroupInfoModal534") : tr("GroupInfoModal535")}
                      onClick={() =>
                        void onSetRole(
                          member.user_id,
                          member.role === "admin" ? "member" : "admin",
                        )
                      }
                    >
                      {member.role === "admin" ? tr("GroupInfoModal536") : tr("GroupInfoModal537")}
                    </button>
                    <button
                      type="button"
                      className="mini-btn danger"
                      disabled={busy}
                      title={tr("GroupInfoModal538")}
                      onClick={() => {
                        if (window.confirm(tr("GroupInfoModal539", { v0: member.username }))) {
                          void onKick(member.user_id);
                        }
                      }}
                    >
                      <Icon name="x" size={13} />
                    </button>
                  </span>
                )}
              </div>
            );
          })}
        </div>

        <p className="muted small e2e-note">
          {tr("GroupInfoModal540")}
        </p>

        <div className="group-leave-row">
          <button
            type="button"
            className="danger"
            disabled={busy}
            onClick={() => {
              if (
                window.confirm(
                  tr("GroupInfoModal541"),
                )
              ) {
                void onLeave();
              }
            }}
          >
            {tr("GroupInfoModal542")}
          </button>
        </div>
      </div>
    </div>
  );
}
