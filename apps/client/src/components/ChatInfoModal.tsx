import { useEffect, useMemo, useRef, useState } from "react";
import { createPortal } from "react-dom";
import { invoke } from "../bridge";
import { avatarFileProblem, canEditChatAvatar, hasChatAvatar } from "../chatAvatar";
import { formatBytes, formatTime } from "../format";
import { bytesBlobPart } from "../media";
import { fetchMediaBytes } from "../mediaIpc";
import type {
  ChatE2eInfo,
  ChatView,
  GroupInviteInfo,
  MediaCategoryCount,
  MessageView,
  UserSearchResult,
} from "../types";
import Avatar, { useAvatarUrl } from "./Avatar";
import PerkBadge from "./PerkBadge";
import Icon, { type IconName } from "./Icon";
import UserPicker from "./UserPicker";

const TABS: { id: string; label: string; icon: IconName }[] = [
  { id: "photo", label: "Фото", icon: "image" },
  { id: "video", label: "Видео", icon: "video" },
  { id: "file", label: "Файлы", icon: "file" },
  { id: "audio", label: "Аудио", icon: "music" },
  { id: "voice", label: "Голосовые", icon: "mic" },
];

function stateLabel(state: string): string | null {
  switch (state) {
    case "evicted":
      return "удалено из кэша";
    case "deferred":
      return "не загружено";
    case "expired":
      return "срок истёк";
    case "missing":
      return "недоступно";
    default:
      return null;
  }
}

function itemName(m: MessageView, tab: string): string {
  if (m.media_name && m.media_name.trim()) return m.media_name;
  switch (tab) {
    case "photo":
      return "Фото";
    case "video":
      return m.media_kind === "video_note" ? "Видеокружок" : "Видео";
    case "audio":
      return "Аудиофайл";
    case "voice":
      return "Голосовое сообщение";
    default:
      return "Файл";
  }
}

export default function ChatInfoModal({
  open,
  chat,
  info,
  canEditDescription,
  inviteRevision,
  busy,
  onClose,
  onSaveDescription,
  onJump,
  blockedIds,
  onDisappearTtl,
  onToggleBlock,
  onUploadChatAvatar,
  onDeleteChatAvatar,
}: {
  open: boolean;
  chat: ChatView | null;
  info: ChatE2eInfo | null;
  canEditDescription: boolean;
  inviteRevision: number;
  busy: boolean;
  onClose: () => void;
  onSaveDescription: (description: string) => Promise<void>;
  onJump: (messageId: string) => void;
  blockedIds: string[];
  onDisappearTtl: (ttlSecs: number) => void;
  onToggleBlock: (userId: string) => void;
  onUploadChatAvatar: (file: File, chatId: string) => Promise<boolean>;
  onDeleteChatAvatar: (chatId: string) => Promise<boolean>;
}) {
  const [tab, setTab] = useState("photo");
  const [items, setItems] = useState<MessageView[]>([]);
  const [counts, setCounts] = useState<Record<string, number>>({});
  const [loading, setLoading] = useState(false);
  const [thumbs, setThumbs] = useState<Record<string, string>>({});
  const [description, setDescription] = useState("");
  const [editingDescription, setEditingDescription] = useState(false);
  const [invites, setInvites] = useState<GroupInviteInfo[]>([]);
  const [inviteOpen, setInviteOpen] = useState(false);
  const [inviteSelected, setInviteSelected] = useState<UserSearchResult[]>([]);
  const [inviteBusy, setInviteBusy] = useState(false);
  const [inviteError, setInviteError] = useState<string | null>(null);
  const [avatarBusy, setAvatarBusy] = useState(false);
  const [avatarError, setAvatarError] = useState<string | null>(null);
  const [avatarPreview, setAvatarPreview] = useState(false);
  const avatarInputRef = useRef<HTMLInputElement | null>(null);
  const avatarUrl = useAvatarUrl(chat?.avatar_id, chat?.avatar_hash);

  const members = info?.members ?? [];
  const isGroup = chat?.kind === "group";
  const isAdmin = chat?.kind === "group" && chat.role === "admin";
  const canEditAvatar = canEditChatAvatar(chat);
  const avatarPresent = hasChatAvatar(chat);
  const canEdit = canEditDescription;
  const peer = chat?.kind === "direct" ? members.find((m) => !m.is_me) : undefined;
  const peerBlocked = Boolean(peer && blockedIds.includes(peer.user_id));
  const ttl = chat?.disappear_ttl_secs ?? 0;
  const isGrid = tab === "photo" || tab === "video";

  useEffect(() => {
    if (!open) return;
    const onKey = (event: KeyboardEvent) => {
      if (event.key !== "Escape") return;
      if (avatarPreview) setAvatarPreview(false);
      else onClose();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [open, onClose, avatarPreview]);

  useEffect(() => {
    if (!open || !chat) return;
    setTab("photo");
    setEditingDescription(false);
    setDescription(chat.description ?? "");
    setInviteOpen(false);
    setInviteSelected([]);
    setInviteError(null);
    setAvatarBusy(false);
    setAvatarError(null);
    setAvatarPreview(false);
  }, [open, chat?.id, chat?.description]);

  // Pending invitations are admin-only and must stay fresh while the card is open.
  useEffect(() => {
    if (!open || !chat || chat.kind !== "group" || chat.role !== "admin") {
      setInvites([]);
      return;
    }
    let cancelled = false;
    void invoke<GroupInviteInfo[]>("group_chat_invites", { chatId: chat.id })
      .then((rows) => {
        if (!cancelled) setInvites(rows);
      })
      .catch(() => {
        if (!cancelled) setInvites([]);
      });
    return () => {
      cancelled = true;
    };
  }, [open, chat?.id, chat?.kind, chat?.role, inviteRevision]);

  // Tab counts (badges).
  useEffect(() => {
    if (!open || !chat) return;
    let cancelled = false;
    void invoke<MediaCategoryCount[]>("chat_media_counts", { chatId: chat.id })
      .then((rows) => {
        if (cancelled) return;
        const next: Record<string, number> = {};
        for (const row of rows) next[row.category] = row.count;
        setCounts(next);
      })
      .catch(() => {
        /* counts are cosmetic */
      });
    return () => {
      cancelled = true;
    };
  }, [open, chat?.id, items.length]);

  // Items of the active tab.
  useEffect(() => {
    if (!open || !chat) return;
    let cancelled = false;
    setLoading(true);
    void invoke<MessageView[]>("list_chat_media", { chatId: chat.id, category: tab })
      .then((rows) => {
        if (!cancelled) setItems(rows);
      })
      .catch(() => {
        if (!cancelled) setItems([]);
      })
      .finally(() => {
        if (!cancelled) setLoading(false);
      });
    return () => {
      cancelled = true;
    };
  }, [open, chat?.id, tab]);

  // Превью для сетки фото/видео: те же байты, что и в ленте, но без base64 —
  // на десктопе они приходят отдельной командой как ArrayBuffer. Пачка по 3,
  // а не строго последовательно: галерея из 40 фото больше не ждёт 40
  // round-trip’ов. blob: URL живут, пока карточка открыта.
  useEffect(() => {
    if (!open || (tab !== "photo" && tab !== "video")) {
      setThumbs({});
      return;
    }
    let cancelled = false;
    const created: string[] = [];
    setThumbs({});
    const local = items.filter((item) => item.media_state === "local");
    let cursor = 0;
    void (async () => {
      const worker = async () => {
        while (cursor < local.length) {
          const item = local[cursor];
          cursor += 1;
          try {
            const loaded = await fetchMediaBytes(item);
            if (!loaded) continue;
            if (cancelled) return;
            const url = URL.createObjectURL(
              new Blob([bytesBlobPart(loaded.bytes)], { type: loaded.mime }),
            );
            created.push(url);
            setThumbs((prev) => ({ ...prev, [item.id]: url }));
          } catch {
            /* пропускаем: плитка покажет иконку-заглушку */
          }
        }
      };
      await Promise.all(Array.from({ length: Math.min(3, local.length) }, () => worker()));
    })();
    return () => {
      cancelled = true;
      for (const url of created) URL.revokeObjectURL(url);
    };
  }, [open, tab, items]);

  const subtitle = useMemo(() => {
    if (isGroup) return `${members.length || "…"} участников · группа`;
    const peer = members.find((m) => !m.is_me);
    return peer ? `@${peer.username} · личный чат` : "личный чат";
  }, [isGroup, members]);

  if (!open || !chat) return null;

  async function saveDescription() {
    try {
      await onSaveDescription(description.trim());
      setEditingDescription(false);
    } catch {
      /* App shows the error toast */
    }
  }

  async function sendInvites() {
    if (!chat || inviteSelected.length === 0) return;
    setInviteBusy(true);
    setInviteError(null);
    try {
      const rows = await invoke<GroupInviteInfo[]>("invite_to_group", {
        chatId: chat.id,
        userIds: inviteSelected.map((user) => user.user_id),
      });
      setInvites(rows);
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

  async function uploadAvatar(file: File) {
    if (!chat) return;
    const problem = avatarFileProblem(file);
    if (problem) {
      setAvatarError(problem);
      return;
    }
    setAvatarBusy(true);
    setAvatarError(null);
    try {
      const ok = await onUploadChatAvatar(file, chat.id);
      if (!ok) setAvatarError("Не удалось обновить фото. Попробуйте ещё раз.");
    } catch (err) {
      setAvatarError(String(err));
    } finally {
      setAvatarBusy(false);
    }
  }

  async function removeAvatar() {
    if (!chat) return;
    setAvatarBusy(true);
    setAvatarError(null);
    try {
      const ok = await onDeleteChatAvatar(chat.id);
      if (!ok) setAvatarError("Не удалось удалить фото. Попробуйте ещё раз.");
      else setAvatarPreview(false);
    } catch (err) {
      setAvatarError(String(err));
    } finally {
      setAvatarBusy(false);
    }
  }

  return (
    <div
      className="modal-backdrop"
      role="dialog"
      aria-modal="true"
      aria-label="Информация о чате"
      onClick={(event) => {
        if (event.target === event.currentTarget) onClose();
      }}
    >
      <div className="modal chat-info-modal">
        <div className="modal-head">
          <h3>О чате</h3>
          <button className="icon" onClick={onClose} aria-label="Закрыть">
            <Icon name="x" size={18} />
          </button>
        </div>

        <div className="chat-info-body">
        <div className="chat-info-head">
          <div className="avatar-edit-wrap chat-info-avatar-wrap">
            <button
              type="button"
              className={`chat-info-avatar-btn${
                canEditAvatar || avatarPresent ? " avatar-editable" : ""
              }`}
              title={
                avatarPresent
                  ? "Открыть фото"
                  : canEditAvatar
                    ? "Добавить фото"
                    : chat.title
              }
              aria-label={canEditAvatar ? "Фото группы" : undefined}
              disabled={avatarBusy}
              onClick={() => {
                if (avatarPresent) setAvatarPreview(true);
                else if (canEditAvatar) avatarInputRef.current?.click();
              }}
            >
              <Avatar
                className="profile-avatar-large"
                user={peer}
                avatarId={chat.avatar_id}
                hash={chat.avatar_hash}
                name={chat.title}
              />
            </button>
            {canEditAvatar && (
              <>
                <input
                  ref={avatarInputRef}
                  type="file"
                  accept="image/*"
                  hidden
                  onChange={(event) => {
                    const file = event.target.files?.[0];
                    if (file) void uploadAvatar(file);
                    event.target.value = "";
                  }}
                />
                {avatarPresent && (
                  <button
                    type="button"
                    className="avatar-remove"
                    title="Удалить фото"
                    aria-label="Удалить фото"
                    disabled={avatarBusy}
                    onClick={() => void removeAvatar()}
                  >
                    <Icon name="x" size={12} />
                  </button>
                )}
              </>
            )}
          </div>
          <div className="chat-info-head-body">
            <div className="setting-title">{chat.title}<PerkBadge user={peer} /></div>
            <div className="muted small">{subtitle}</div>
            {(canEditAvatar || avatarPresent || avatarError) && (
              <div className="chat-info-avatar-actions">
                {canEditAvatar && (
                  <button
                    type="button"
                    className="ghost small-btn"
                    disabled={avatarBusy}
                    onClick={() => avatarInputRef.current?.click()}
                  >
                    <Icon name="image" size={14} />
                    {avatarBusy
                      ? "Сохраняем…"
                      : avatarPresent
                        ? "Изменить фото"
                        : "Добавить фото"}
                  </button>
                )}
                {canEditAvatar && avatarPresent && (
                  <button
                    type="button"
                    className="ghost small-btn"
                    disabled={avatarBusy}
                    onClick={() => void removeAvatar()}
                  >
                    <Icon name="trash" size={14} /> Удалить фото
                  </button>
                )}
                {!canEditAvatar && avatarPresent && (
                  <button
                    type="button"
                    className="ghost small-btn"
                    onClick={() => setAvatarPreview(true)}
                  >
                    <Icon name="eye" size={14} /> Открыть фото
                  </button>
                )}
              </div>
            )}
            {avatarError && <div className="error small">{avatarError}</div>}
            {members.length > 0 && (
              <div className="chat-info-members">
                {members.slice(0, 6).map((member) => (
                  <span className="chat-info-member" key={member.user_id}>
                    {member.username}<PerkBadge user={member} />
                    {member.is_me ? " (вы)" : ""}
                  </span>
                ))}
                {members.length > 6 && (
                  <span className="muted small">+{members.length - 6}</span>
                )}
              </div>
            )}
          </div>
        </div>

        <div className="chat-info-description">
          <div className="settings-row">
            <div>
              <div className="setting-title">Исчезающие сообщения</div>
              <div className="muted small">
                Старые сообщения этого чата удаляются локально на этом устройстве.
              </div>
            </div>
            <select
              value={ttl}
              onChange={(event) => onDisappearTtl(Number(event.target.value))}
            >
              <option value={0}>Выключены</option>
              <option value={60}>1 минута</option>
              <option value={300}>5 минут</option>
              <option value={3600}>1 час</option>
              <option value={86400}>24 часа</option>
              <option value={604800}>7 дней</option>
            </select>
          </div>
          {peer && (
            <div className="settings-row">
              <div>
                <div className="setting-title">
                  {peerBlocked ? "Пользователь заблокирован" : "Чёрный список"}
                </div>
                <div className="muted small">
                  {peerBlocked
                    ? `@${peer.username} больше не может вам писать.`
                    : `Скрыть сообщения от @${peer.username}.`}
                </div>
              </div>
              <button
                className={peerBlocked ? "ghost small-btn" : "danger small-btn"}
                onClick={() => onToggleBlock(peer.user_id)}
              >
                {peerBlocked ? "Разблокировать" : "Заблокировать"}
              </button>
            </div>
          )}
          <div className="settings-row">
            <div className="setting-title">Описание</div>
            {canEdit && !editingDescription && (
              <button className="ghost small-btn" onClick={() => setEditingDescription(true)}>
                {chat.description ? "Изменить" : "Добавить"}
              </button>
            )}
          </div>
          {editingDescription ? (
            <div className="description-editor">
              <textarea
                value={description}
                maxLength={500}
                rows={3}
                placeholder="Расскажите о чате…"
                onChange={(event) => setDescription(event.target.value)}
              />
              <div className="description-actions">
                <span className="muted small">{description.length}/500</span>
                <button
                  className="ghost small-btn"
                  onClick={() => {
                    setDescription(chat.description ?? "");
                    setEditingDescription(false);
                  }}
                >
                  Отмена
                </button>
                <button
                  className="small-btn"
                  disabled={busy || description.trim() === (chat.description ?? "")}
                  onClick={() => void saveDescription()}
                >
                  Сохранить
                </button>
              </div>
            </div>
          ) : (
            <div className={chat.description ? "muted" : "muted small"}>
              {chat.description || "Описание не задано."}
            </div>
          )}
        </div>

        {isAdmin && (
          <div className="chat-info-invites">
            <div className="settings-row">
              <div>
                <div className="setting-title">Участники</div>
                <div className="muted small">
                  Приглашённые вступят в группу только после подтверждения.
                </div>
              </div>
              <button
                type="button"
                className="small-btn"
                onClick={() => setInviteOpen((value) => !value)}
              >
                {inviteOpen ? "Свернуть" : "+ Пригласить участников"}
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
                    Отмена
                  </button>
                  <button
                    type="button"
                    className="primary"
                    disabled={inviteBusy || inviteSelected.length === 0}
                    onClick={() => void sendInvites()}
                  >
                    {inviteBusy ? "Приглашаем…" : `Пригласить (${inviteSelected.length})`}
                  </button>
                </div>
              </div>
            )}
            {inviteError && <div className="error small">{inviteError}</div>}
            {invites.length > 0 && (
              <div className="pending-invites">
                <div className="setting-title">Ожидают ответа ({invites.length})</div>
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
                      Отменить
                    </button>
                  </div>
                ))}
              </div>
            )}
          </div>
        )}

        <div className="chat-info-tabs" role="tablist">
          {TABS.map((entry) => (
            <button
              key={entry.id}
              type="button"
              role="tab"
              aria-selected={tab === entry.id}
              className={`chat-info-tab ${tab === entry.id ? "active" : ""}`}
              onClick={() => setTab(entry.id)}
            >
              <Icon name={entry.icon} size={15} aria-hidden="true" /> {entry.label}
              <span className="chat-info-count">{counts[entry.id] ?? 0}</span>
            </button>
          ))}
        </div>

        <div className={isGrid ? "chat-info-grid" : "chat-info-media"}>
          {loading && <div className="muted small">Загрузка…</div>}
          {!loading && items.length === 0 && (
            <div className="muted small">В этой категории пока ничего нет.</div>
          )}
          {!loading &&
            items.map((item) => {
              const badge = stateLabel(item.media_state);
              if (isGrid) {
                const url = thumbs[item.id];
                return (
                  <button
                    type="button"
                    className="chat-info-tile"
                    key={item.id}
                    onClick={() => {
                      onJump(item.id);
                      onClose();
                    }}
                    title={`${itemName(item, tab)} · ${formatTime(item.created_at)}`}
                  >
                    {url ? (
                      tab === "photo" ? (
                        <img src={url} alt={itemName(item, tab)} loading="lazy" />
                      ) : (
                        <video src={url} muted playsInline preload="metadata" />
                      )
                    ) : (
                      <span className="chat-info-tile-ph">
                        <Icon name={tab === "video" ? "video" : "image"} size={20} />
                      </span>
                    )}
                    {tab === "video" && item.media_duration_ms ? (
                      <span className="chat-info-tile-dur">
                        {Math.max(1, Math.round(item.media_duration_ms / 1000))} с
                      </span>
                    ) : null}
                    {item.media_protected && (
                      <span className="chat-info-tile-lock" title="Защищено от очистки">
                        <Icon name="shield" size={11} />
                      </span>
                    )}
                    {badge && <span className="chat-info-tile-badge">{badge}</span>}
                  </button>
                );
              }
              return (
                <button
                  type="button"
                  className="chat-info-item"
                  key={item.id}
                  onClick={() => {
                    onJump(item.id);
                    onClose();
                  }}
                  title="Перейти к сообщению"
                >
                  <span className={`icon-badge kind-${tab}`}>
                    <Icon name={TABS.find((t) => t.id === tab)?.icon ?? "file"} size={16} />
                  </span>
                  <span className="chat-info-item-main">
                    <span className="chat-info-item-name">{itemName(item, tab)}</span>
                    <span className="muted small">
                      {formatTime(item.created_at)}
                      {item.media_size ? ` · ${formatBytes(item.media_size)}` : ""}
                      {item.media_duration_ms
                        ? ` · ${Math.round(item.media_duration_ms / 1000)} с`
                        : ""}
                    </span>
                  </span>
                  {item.media_protected && (
                    <span className="chat-info-protected" title="Защищено от очистки">
                      <Icon name="shield" size={13} />
                    </span>
                  )}
                  {badge && <span className="chat-info-state">{badge}</span>}
                </button>
              );
            })}
        </div>

        </div>

        <div className="chat-info-secure">
          <Icon name="lock" size={13} /> Переписка защищена сквозным шифрованием
        </div>

        {avatarPreview &&
          avatarUrl &&
          createPortal(
            <div
              className="avatar-preview"
              role="dialog"
              aria-modal="true"
              aria-label={`Фото чата ${chat.title}`}
              onClick={() => setAvatarPreview(false)}
            >
              <img
                className="avatar-preview-img"
                src={avatarUrl}
                alt={chat.title}
                onClick={(event) => event.stopPropagation()}
              />
              <button
                type="button"
                className="icon avatar-preview-close"
                aria-label="Закрыть"
                onClick={() => setAvatarPreview(false)}
              >
                <Icon name="x" size={20} />
              </button>
            </div>,
            document.body,
          )}
      </div>
    </div>
  );
}
