import { memo, useEffect, useMemo, useRef, useState } from "react";
import {
  chatPassesFilter,
  showsPinMark,
  sortChats,
  type ChatFilter,
} from "../chatSort";
import { chatRowEqual } from "../chatAvatar";
import { showsOwnPrefix } from "../chatPreview";
import { showsManualUnreadDot, type ChatMenuActionId } from "../chatMenu";
import { formatTime, plainPreview } from "../format";
import type {
  ChatView,
  ConnectionState,
  DirectorySearchResult,
  GroupInviteDto,
  SearchHit,
  UserDto,
} from "../types";
import { chatPresenceStatus } from "../presence";
import Avatar from "./Avatar";
import ChatActionMenu, { chatMenuSurface, type ChatMenuTarget } from "./ChatActionMenu";
import Icon, { type IconName } from "./Icon";
import SupportProjectModal from "./SupportProject";
import { useChatMenuGesture } from "./useChatMenuGesture";
import { useEvent } from "../useEvent";
import { SUPPORT_TITLE } from "../support";
import { showBoostySidebar } from "../projectLinks";

function useNavigatorOnline(): boolean {
  const [value, setValue] = useState(() =>
    typeof navigator === "undefined" ? true : navigator.onLine !== false,
  );
  useEffect(() => {
    const on = () => setValue(true);
    const off = () => setValue(false);
    window.addEventListener("online", on);
    window.addEventListener("offline", off);
    return () => {
      window.removeEventListener("online", on);
      window.removeEventListener("offline", off);
    };
  }, []);
  return value;
}

function Highlight({ text, needle }: { text: string; needle: string }) {
  const query = needle.trim();
  if (!query) return <>{text}</>;
  const lower = text.toLowerCase();
  const target = query.toLowerCase();
  const parts: React.ReactNode[] = [];
  let from = 0;
  let index = lower.indexOf(target);
  let key = 0;
  while (index >= 0) {
    if (index > from) parts.push(text.slice(from, index));
    parts.push(
      <mark key={`m-${key}`} className="search-mark">
        {text.slice(index, index + query.length)}
      </mark>,
    );
    key += 1;
    from = index + query.length;
    index = lower.indexOf(target, from);
  }
  if (from < text.length) parts.push(text.slice(from));
  return <>{parts}</>;
}

/**
 * Превью в списке чатов приходит строкой из локальной БД и исторически несёт
 * системные эмодзи. Здесь они заменяются на монохромную иконку и слово, чтобы
 * список выглядел одинаково на Windows, Android и в iOS WebView.
 */
function previewOf(raw: string | null): { icon?: IconName; text: string } {
  const text = (raw ?? "").trim();
  if (!text) return { text: "нет сообщений" };
  if (text.startsWith("⚠")) return { icon: "alert", text: "Не расшифровано" };
  if (text === "📞 Звонок") return { icon: "phone", text: "Звонок" };
  if (text === "🔒 медиа") return { icon: "lock", text: "Медиа" };
  if (text === "🔒 сообщение") return { icon: "lock", text: "Сообщение" };
  if (text === "медиа") return { icon: "image", text: "Медиа" };
  return { text: plainPreview(text) };
}

/**
 * One row of the chat list.
 *
 * Memoised on purpose: a typing indicator, a draft save or a keystroke in the
 * composer re-renders `Sidebar`, and without this every chat row (avatar,
 * preview, badges) was reconciled as well. Props are primitives plus stable
 * callbacks from `useEvent`, so only the row that actually changed re-renders.
 */
const ChatRow = memo(
  function ChatRow({
  chat,
  meId,
  active,
  typing,
  needle,
  onSelect,
  onRequestMenu,
}: {
  chat: ChatView;
  meId: string;
  active: boolean;
  typing: string | undefined;
  needle: string;
  onSelect: (chatId: string) => void;
  onRequestMenu: (
    chatId: string,
    element: HTMLElement,
    point: { x: number; y: number } | null,
  ) => void;
}) {
  const isGroup = chat.kind === "group";
  const peerStatus = chatPresenceStatus(chat);
  const preview = previewOf(chat.last_message);
  const ownPrefix = showsOwnPrefix(chat, meId);
  const fixed = showsPinMark(chat);
  const pick = () => onSelect(chat.id);
  const gesture = useChatMenuGesture(chat.id, onRequestMenu);
  const manualUnread = showsManualUnreadDot(chat);
  return (
    <div
      role="button"
      tabIndex={0}
      className={`chat-item ${active ? "active" : ""} ${
        chat.unread > 0 ? "has-unread" : ""
      } ${manualUnread ? "manual-unread" : ""} ${fixed ? "pinned" : ""}`}
      onClick={pick}
      onKeyDown={(event) => {
        if (event.key === "Enter" || event.key === " ") {
          event.preventDefault();
          pick();
        }
      }}
      {...gesture}
    >
      <div className="chat-avatar-wrap">
        <Avatar
          className={isGroup ? "group-avatar" : ""}
          avatarId={chat.avatar_id}
          hash={chat.avatar_hash}
          name={chat.title}
        />
        {!isGroup && peerStatus !== "offline" && (
          <span
            className={`online-dot ${peerStatus === "away" ? "away" : ""}`}
            title={peerStatus === "away" ? "нет на месте" : "в сети"}
          />
        )}
      </div>
      <div className="chat-meta">
        <div className="chat-title-row">
          <span className="chat-title">
            <Highlight text={chat.title} needle={needle} />
          </span>
          {chat.is_channel && (
            <span
              className={`channel-mark${chat.is_official ? " official" : ""}`}
              title={chat.is_official ? "Официальный канал" : "Новостной канал"}
            >
              <Icon name={chat.is_official ? "badge-check" : "megaphone"} size={13} />
            </span>
          )}
          {chat.peer_node_id && (
            <span
              className="federation-mark"
              title={`Собеседник на узле: ${chat.peer_node_name || chat.peer_node_id}`}
            >
              <Icon name="globe" size={12} />
            </span>
          )}
          {!chat.peer_node_id && chat.owner_node_id && (
            <span
              className="federation-mark"
              title={`Федеративная группа · владелец: ${chat.owner_node_name || chat.owner_node_id}`}
            >
              <Icon name="globe" size={12} />
            </span>
          )}
          {fixed && (
            <span className="pin-mark" title={chat.is_official ? "Всегда сверху" : "Закреплён"}>
              <Icon name="pin" size={13} />
            </span>
          )}
          {chat.muted && (
            <span className="muted-mark" title="Без звука">
              <Icon name="bell-off" size={13} />
            </span>
          )}
          {chat.unread > 0 ? (
            <span className={`unread-badge ${chat.muted ? "quiet" : ""}`}>{chat.unread}</span>
          ) : manualUnread ? (
            <span
              className="unread-badge manual-dot"
              title="Непрочитанное"
              aria-label="Непрочитанное"
            />
          ) : null}
        </div>
        {typing ? (
          <div className="chat-preview typing">{typing}</div>
        ) : chat.draft ? (
          <div className="chat-preview">
            <span className="chat-preview-text">Черновик: {chat.draft}</span>
          </div>
        ) : (
          <div className="chat-preview">
            {ownPrefix && <span className="chat-preview-you">Вы:</span>}
            {preview.icon && (
              <span className="chat-preview-icon">
                <Icon name={preview.icon} size={14} />
              </span>
            )}
            <span className="chat-preview-text">{preview.text}</span>
          </div>
        )}
      </div>
      <div className="chat-time">{formatTime(chat.last_message_at)}</div>
    </div>
  );
  },
  // Compare the snapshot `ChatRow` paints instead of object identity: a chat
  // list refresh creates new objects, yet only the row whose visible fields
  // (including the content-addressed avatar) changed has to re-render.
  (prev, next) =>
    prev.active === next.active &&
    prev.meId === next.meId &&
    prev.typing === next.typing &&
    prev.needle === next.needle &&
    prev.onSelect === next.onSelect &&
    prev.onRequestMenu === next.onRequestMenu &&
    chatRowEqual(prev.chat, next.chat),
);

export default function Sidebar({
  me,
  online,
  connectionState = online ? "connected" : "disconnected",
  home = false,
  chats,
  activeId,
  busy,
  typingByChat,
  invites,
  composeSignal,
  onSelect,
  onCreateChat,
  onCreateGroup,
  onCreateSaved,
  onAcceptInvite,
  onDeclineInvite,
  blockedIds,
  onChatAction,
  onSettings,
  onSearch,
  onJumpToHit,
  onDirectorySearch,
}: {
  me: UserDto;
  online: boolean;
  connectionState?: ConnectionState;
  home?: boolean;
  chats: ChatView[];
  activeId: string | null;
  busy: boolean;
  typingByChat: Record<string, string>;
  invites: GroupInviteDto[];
  /** Счётчик из App: каждое изменение открывает поповер «Новый чат». */
  composeSignal?: number;
  onSelect: (chatId: string) => void;
  onCreateChat: (peer: string) => Promise<void>;
  onCreateGroup: () => void;
  onCreateSaved: () => Promise<void>;
  onAcceptInvite: (inviteId: string) => Promise<void>;
  onDeclineInvite: (inviteId: string) => Promise<void>;
  /** Direct-chat peers in the local blacklist mirror. */
  blockedIds: string[];
  /** One handler for every row of the shared chat context menu. */
  onChatAction: (id: ChatMenuActionId, chat: ChatView) => void;
  onSettings: () => void;
  onSearch: (query: string) => Promise<SearchHit[]>;
  onJumpToHit: (hit: SearchHit) => void;
  /** Stage 2C: nicknames of other nodes from the verified gossip cache. */
  onDirectorySearch: (query: string) => Promise<DirectorySearchResult[]>;
}) {
  const [peer, setPeer] = useState("");
  const [query, setQuery] = useState("");
  const [hits, setHits] = useState<SearchHit[]>([]);
  const [searching, setSearching] = useState(false);
  const [filter, setFilter] = useState<ChatFilter>("all");
  const [pendingInvite, setPendingInvite] = useState<string | null>(null);
  const [directoryHits, setDirectoryHits] = useState<DirectorySearchResult[]>([]);
  const [directorySearching, setDirectorySearching] = useState(false);
  const [requestsOpen, setRequestsOpen] = useState(true);
  const [supportOpen, setSupportOpen] = useState(false);
  const [composeOpen, setComposeOpen] = useState(false);
  const [composeMode, setComposeMode] = useState<"menu" | "direct">("menu");
  const peerInputRef = useRef<HTMLInputElement | null>(null);

  function closeCompose() {
    setComposeOpen(false);
    setComposeMode("menu");
    setPeer("");
  }

  async function submit(event: React.FormEvent) {
    event.preventDefault();
    const value = peer.trim();
    if (!value) return;
    try {
      await onCreateChat(value);
      closeCompose();
    } catch {
      /* the App shows the error toast */
    }
  }

  useEffect(() => {
    if (!composeOpen) return;
    const onKey = (event: KeyboardEvent) => {
      if (event.key === "Escape") closeCompose();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [composeOpen]);

  useEffect(() => {
    if (composeMode === "direct") peerInputRef.current?.focus();
  }, [composeMode]);

  useEffect(() => {
    if (!composeSignal) return;
    setComposeOpen(true);
    setComposeMode("direct");
  }, [composeSignal]);

  const needle = query.trim();
  const savedChat = chats.find((chat) => chat.kind === "saved") ?? null;
  const requestChats = chats.filter(
    (chat) => chat.kind !== "saved" && chat.request_state !== "none",
  );
  const visibleChats = useMemo(() => {
    // Pending message requests live in their own quiet folder, never in the
    // main list, however new their last message is.
    const base = chats.filter((chat) => chat.kind !== "saved" && chat.request_state === "none");
    // Tab and name search on general grounds: the official channel is hidden
    // in “Личные” and found by title like any other chat.
    const filtered = base.filter((chat) => chatPassesFilter(chat, filter, needle));
    // Official channel first, then user pins, then the newest activity.
    return sortChats(filtered);
  }, [chats, needle, filter]);

  // Cross-node nickname search: a debounce keeps one request per pause, not per
  // keystroke, and two characters match the server-side minimum.
  useEffect(() => {
    const value = query.trim();
    if (value.length < 2) {
      setDirectoryHits([]);
      setDirectorySearching(false);
      return;
    }
    let cancelled = false;
    setDirectorySearching(true);
    const timer = window.setTimeout(() => {
      void onDirectorySearch(value)
        .then((rows) => {
          if (!cancelled) setDirectoryHits(rows);
        })
        .catch(() => {
          if (!cancelled) setDirectoryHits([]);
        })
        .finally(() => {
          if (!cancelled) setDirectorySearching(false);
        });
    }, 250);
    return () => {
      cancelled = true;
      window.clearTimeout(timer);
    };
  }, [query, onDirectorySearch]);
  // “Избранное” is a fixed row of its own; the official channel must render
  // strictly above it, so both groups are rendered around that row.
  const officialChats = visibleChats.filter((chat) => chat.is_official);
  const feedChats = visibleChats.filter((chat) => !chat.is_official);

  // Global plaintext search runs on-device through a Tauri command; debounce
  // so typing in the sidebar doesn't scan the whole history per keystroke.
  useEffect(() => {
    const value = query.trim();
    if (value.length < 2) {
      setHits([]);
      setSearching(false);
      return;
    }
    let cancelled = false;
    setSearching(true);
    const handle = window.setTimeout(() => {
      void onSearch(value)
        .then((rows) => {
          if (!cancelled) setHits(rows);
        })
        .catch(() => {
          if (!cancelled) setHits([]);
        })
        .finally(() => {
          if (!cancelled) setSearching(false);
        });
    }, 250);
    return () => {
      cancelled = true;
      window.clearTimeout(handle);
    };
  }, [query, onSearch]);

  const networkUp = useNavigatorOnline();
  const outdated = connectionState === "server_outdated" || connectionState === "client_outdated";
  const connState = outdated ? "offline" : online ? "online" : networkUp ? "connecting" : "offline";
  const connLabel = connectionState === "server_outdated"
    ? "узел устарел — попросите владельца обновить сервер"
    : connectionState === "client_outdated"
      ? "обновите приложение"
      : home ? "на связи · дома по Wi-Fi" : online ? "на связи" : networkUp ? "подключение…" : "нет сети";
  const savedPreview = previewOf(savedChat?.last_message ?? null);
  const showSidebarSupport = showBoostySidebar(import.meta.env.VITE_SHOW_BOOSTY_SIDEBAR);

  // One shared renderer: the official channel sits above “Избранное”, the rest
  // of the list below it, and all rows must look identical.
  const selectChat = useEvent((chatId: string) => onSelect(chatId));

  // The menu is a single portal for the whole sidebar. A row only reports the
  // gesture; `requestMenu` looks the fresh chat up and remembers where it was.
  const chatsRef = useRef(chats);
  chatsRef.current = chats;
  const blockedSet = useMemo(() => new Set(blockedIds), [blockedIds]);
  const [menuTarget, setMenuTarget] = useState<ChatMenuTarget | null>(null);
  const requestMenu = useEvent(
    (chatId: string, element: HTMLElement, point: { x: number; y: number } | null) => {
      const chat = chatsRef.current.find((item) => item.id === chatId);
      if (!chat) return;
      setMenuTarget({
        chat,
        surface: chatMenuSurface(),
        point,
        rect: element.getBoundingClientRect(),
        blocked: chat.kind === "direct" && Boolean(chat.peer_id && blockedSet.has(chat.peer_id)),
      });
    },
  );
  const closeMenu = useEvent(() => setMenuTarget(null));
  const runChatAction = useEvent((id: ChatMenuActionId, chat: ChatView) => onChatAction(id, chat));
  const savedGesture = useChatMenuGesture(savedChat?.id ?? "", requestMenu);

  return (
    <aside className="sidebar">
      <header className="sidebar-head">
        <div className="profile-chip">
          <span className="profile-avatar-wrap">
            <Avatar
              className="profile-avatar"
              user={me}
              avatarId={me.avatar_id}
              hash={me.avatar_hash}
              name={me.username}
            />
            <span className={`profile-presence ${connState}`} aria-hidden="true" />
          </span>
          <div className="profile-chip-text">
            <div className="me">{me.username}</div>
            <div className={`conn-state ${connState}`} role="status" title={connLabel}>
              {connLabel}
            </div>
          </div>
        </div>
        <div className="sidebar-head-actions">
          <button
            type="button"
            className={`icon-btn ${composeOpen ? "accent" : ""}`}
            title="Написать"
            aria-label="Написать"
            aria-expanded={composeOpen}
            onClick={() => {
              if (composeOpen) closeCompose();
              else setComposeOpen(true);
            }}
          >
            <Icon name="plus" size={20} />
          </button>
          <button
            type="button"
            className="icon-btn"
            title="Настройки"
            aria-label="Настройки"
            onClick={onSettings}
          >
            <Icon name="settings" size={19} />
          </button>
        </div>
      </header>

      {composeOpen && (
        <>
          <div className="compose-pop-backdrop" onClick={closeCompose} aria-hidden="true" />
          <div className="compose-pop" role="menu" aria-label="Новый чат">
            <button
              type="button"
              className={`compose-pop-item ${composeMode === "direct" ? "active" : ""}`}
              onClick={() => setComposeMode("direct")}
            >
              <span className="icon-badge kind-photo">
                <Icon name="user-plus" size={16} />
              </span>
              Новый личный чат
            </button>
            <button
              type="button"
              className="compose-pop-item"
              onClick={() => {
                closeCompose();
                onCreateGroup();
              }}
            >
              <span className="icon-badge kind-audio">
                <Icon name="users" size={16} />
              </span>
              Новая группа
            </button>
            {composeMode === "direct" && (
              <form className="compose-direct" onSubmit={submit}>
                <input
                  ref={peerInputRef}
                  value={peer}
                  onChange={(event) => setPeer(event.target.value)}
                  placeholder="Никнейм или никнейм@узел"
                  spellCheck={false}
                  autoCapitalize="none"
                  aria-label="Никнейм собеседника или никнейм@узел"
                />
                <button type="submit" className="primary" disabled={busy || !peer.trim()}>
                  Начать
                </button>
              </form>
            )}
          </div>
        </>
      )}

      {invites.length > 0 && (
        <div className="sidebar-invites">
          <div className="sidebar-invites-head">Приглашения в группы ({invites.length})</div>
          {invites.map((invite) => (
            <div className="sidebar-invite" key={invite.id}>
              <div className="sidebar-invite-main">
                <div className="sidebar-invite-title">{invite.chat_title}</div>
                <div className="muted small">
                  {invite.inviter_display_name || invite.inviter_username} ·{" "}
                  {invite.member_count}{" "}
                  {invite.member_count === 1 ? "участник" : "участников"}
                </div>
              </div>
              <div className="sidebar-invite-actions">
                <button
                  type="button"
                  className="primary small-btn"
                  disabled={pendingInvite !== null}
                  onClick={async () => {
                    setPendingInvite(invite.id);
                    try {
                      await onAcceptInvite(invite.id);
                    } finally {
                      setPendingInvite(null);
                    }
                  }}
                >
                  Принять
                </button>
                <button
                  type="button"
                  className="ghost small-btn"
                  disabled={pendingInvite !== null}
                  onClick={async () => {
                    setPendingInvite(invite.id);
                    try {
                      await onDeclineInvite(invite.id);
                    } finally {
                      setPendingInvite(null);
                    }
                  }}
                >
                  Отклонить
                </button>
              </div>
            </div>
          ))}
        </div>
      )}

      {requestChats.length > 0 && (
        <div className="sidebar-requests">
          <button
            type="button"
            className="sidebar-requests-head"
            onClick={() => setRequestsOpen((open) => !open)}
            aria-expanded={requestsOpen}
          >
            <span className="sidebar-requests-label">
              <Icon name="user-plus" size={15} /> Запросы ({requestChats.length})
            </span>
            <span className="muted small">{requestsOpen ? "Свернуть" : "Показать"}</span>
          </button>
          {requestsOpen &&
            requestChats.map((chat) => (
              <ChatRow
                key={chat.id}
                chat={chat}
                meId={me.id}
                active={chat.id === activeId}
                typing={undefined}
                needle={needle}
                onSelect={selectChat}
                onRequestMenu={requestMenu}
              />
            ))}
        </div>
      )}

      <div className="sidebar-search">
        <span className="sidebar-search-icon" aria-hidden="true">
          <Icon name="search" size={16} />
        </span>
        <input
          value={query}
          onChange={(event) => setQuery(event.target.value)}
          placeholder="Поиск"
          spellCheck={false}
          autoCapitalize="none"
          aria-label="Глобальный поиск"
        />
        {query && (
          <button
            type="button"
            className="icon-btn sidebar-search-clear"
            title="Очистить"
            aria-label="Очистить поиск"
            onClick={() => setQuery("")}
          >
            <Icon name="x" size={14} />
          </button>
        )}
      </div>

      <div className="chat-filters">
        {(
          [
            ["all", "Все"],
            ["direct", "Личные"],
            ["groups", "Группы"],
            ["archive", "Архив"],
          ] as const
        ).map(([id, label]) => (
          <button
            key={id}
            type="button"
            className={`chat-filter ${filter === id ? "active" : ""}`}
            onClick={() => setFilter(id)}
          >
            {label}
          </button>
        ))}
      </div>

      <div className="chat-list">
        {/* The official channel is fixed above “Избранное”. */}
        {officialChats.map((chat) => (
          <ChatRow
            key={chat.id}
            chat={chat}
            meId={me.id}
            active={chat.id === activeId}
            typing={typingByChat[chat.id]}
            needle={needle}
            onSelect={selectChat}
            onRequestMenu={requestMenu}
          />
        ))}
        <div
          role="button"
          tabIndex={0}
          className={`chat-item saved-item ${savedChat && savedChat.id === activeId ? "active" : ""}`}
          onClick={() => void onCreateSaved()}
          onKeyDown={(event) => {
            if (event.key === "Enter" || event.key === " ") {
              event.preventDefault();
              void onCreateSaved();
            }
          }}
          {...savedGesture}
          title="Личные заметки и пересланные сообщения"
        >
          <div className="avatar saved-avatar">
            <Icon name="bookmark" size={20} />
          </div>
          <div className="chat-meta">
            <div className="chat-title-row">
              <span className="chat-title">Избранное</span>
              {savedChat && savedChat.unread > 0 && (
                <span className="unread-badge">{savedChat.unread}</span>
              )}
            </div>
            <div className="chat-preview">
              {savedChat?.draft ? (
                <span className="chat-preview-text">Черновик: {savedChat.draft}</span>
              ) : savedChat?.last_message ? (
                <>
                  {savedPreview.icon && (
                    <span className="chat-preview-icon">
                      <Icon name={savedPreview.icon} size={14} />
                    </span>
                  )}
                  <span className="chat-preview-text">{savedPreview.text}</span>
                </>
              ) : (
                <span className="chat-preview-text">Сохраните здесь заметки и файлы</span>
              )}
            </div>
          </div>
          {savedChat && (
            <div className="chat-time">{formatTime(savedChat.last_message_at)}</div>
          )}
        </div>

        {feedChats.map((chat) => (
          <ChatRow
            key={chat.id}
            chat={chat}
            meId={me.id}
            active={chat.id === activeId}
            typing={typingByChat[chat.id]}
            needle={needle}
            onSelect={selectChat}
            onRequestMenu={requestMenu}
          />
        ))}

        {visibleChats.length === 0 && (
          <div className="chat-list-empty">
            {needle
              ? "Чаты с таким названием не найдены."
              : filter === "archive"
                ? "Архив пуст."
                : "Чатов пока нет. Нажмите «+», чтобы начать переписку."}
          </div>
        )}
      </div>

      {needle.length >= 2 && (
        <div className="sidebar-results">
          {directoryHits.length > 0 && (
            <div className="sidebar-directory">
              <div className="sidebar-results-head">
                <span>В других узлах сети</span>
                {directorySearching && <span className="muted small">…</span>}
              </div>
              {directoryHits.map((row) => (
                <button
                  type="button"
                  className="sidebar-directory-row"
                  key={row.canonical_address}
                  onClick={() => void onCreateChat(row.canonical_address)}
                  title={`Написать ${row.canonical_address}`}
                >
                  <span className="sidebar-directory-name">
                    @{row.username}
                    {row.display_name && row.display_name !== row.username
                      ? ` · ${row.display_name}`
                      : ""}
                  </span>
                  <span className="node-badge">
                    {row.node_name || "другой узел"} · {row.node_fingerprint}
                  </span>
                </button>
              ))}
            </div>
          )}
          <div className="sidebar-results-head">
            <span>Сообщения</span>
            {searching && <span className="muted small">…</span>}
          </div>
          {!searching && hits.length === 0 && directoryHits.length === 0 && (
            <div className="muted small">Ничего не найдено.</div>
          )}
          {hits.map((hit) => (
            <button
              type="button"
              className="sidebar-hit"
              key={hit.message_id}
              onClick={() => onJumpToHit(hit)}
              title="Перейти к сообщению"
            >
              <div className="sidebar-hit-chat">{hit.chat_title}</div>
              <div className="sidebar-hit-snippet">
                <Highlight text={hit.snippet} needle={needle} />
              </div>
              <div className="muted small sidebar-hit-time">{formatTime(hit.created_at)}</div>
            </button>
          ))}
        </div>
      )}

      {showSidebarSupport && (
        <>
          <div className="sidebar-support">
            <button
              type="button"
              className="support-pill"
              onClick={() => setSupportOpen(true)}
              title={SUPPORT_TITLE}
            >
              <span className="support-heart" aria-hidden="true">
                <Icon name="heart" size={16} />
              </span>
              <span className="support-pill-label">{SUPPORT_TITLE}</span>
            </button>
          </div>

          <SupportProjectModal open={supportOpen} onClose={() => setSupportOpen(false)} />
        </>
      )}

      {menuTarget && (
        <ChatActionMenu target={menuTarget} onClose={closeMenu} onAction={runChatAction} />
      )}
    </aside>
  );
}
