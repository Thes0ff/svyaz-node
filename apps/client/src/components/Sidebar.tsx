import { t as tr } from "../i18n.ts";
import { stage5 } from '../stage5';
import { memo, useEffect, useMemo, useRef, useState } from "react";
import {
  chatPassesFilter,
  showsPinMark,
  sortChats,
  type ChatFilter,
} from "../chatSort";
import { chatRowEqual, profileName } from "../chatAvatar";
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
  if (!text) return { text: tr("Sidebar1310") };
  if (text.startsWith("⚠")) return { icon: "alert", text: tr("chatMenu114") };
  if (text === tr("chatMenu115")) return { icon: "phone", text: tr("App1") };
  if (text === tr("chatMenu116")) return { icon: "lock", text: tr("chatMenu117") };
  if (text === tr("chatMenu118")) return { icon: "lock", text: tr("chatMenu119") };
  if (text === tr("chatMenu120")) return { icon: "image", text: tr("chatMenu117") };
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
  useSyncExternalStore(observeLanguage, currentLanguage, currentLanguage);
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
            title={peerStatus === "away" ? tr("ChatView321") : tr("ChatView320")}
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
              title={chat.is_official ? tr("ChatView332") : tr("ChatView327")}
            >
              <Icon name={chat.is_official ? "badge-check" : "megaphone"} size={13} />
            </span>
          )}
          {chat.peer_node_id && (
            <span
              className="federation-mark"
              title={tr("Sidebar1311", { v0: chat.peer_node_name || chat.peer_node_id })}
            >
              <Icon name="globe" size={12} />
            </span>
          )}
          {!chat.peer_node_id && chat.owner_node_id && (
            <span
              className="federation-mark"
              title={tr("Sidebar1312", { v0: chat.owner_node_name || chat.owner_node_id })}
            >
              <Icon name="globe" size={12} />
            </span>
          )}
          {fixed && (
            <span className="pin-mark" title={chat.is_official ? tr("Sidebar1313") : tr("Sidebar1314")}>
              <Icon name="pin" size={13} />
            </span>
          )}
          {chat.muted && (
            <span className="muted-mark" title={tr("ChatView343")}>
              <Icon name="bell-off" size={13} />
            </span>
          )}
          {chat.unread > 0 ? (
            <span className={`unread-badge ${chat.muted ? "quiet" : ""}`}>{chat.unread}</span>
          ) : manualUnread ? (
            <span
              className="unread-badge manual-dot"
              title={tr("Sidebar1315")}
              aria-label={tr("Sidebar1315")}
            />
          ) : null}
        </div>
        {typing ? (
          <div className="chat-preview typing">{typing}</div>
        ) : chat.draft ? (
          <div className="chat-preview">
            <span className="chat-preview-text">{tr("Sidebar1316")} {chat.draft}</span>
          </div>
        ) : (
          <div className="chat-preview">
            {ownPrefix && <span className="chat-preview-you">{tr("Sidebar1317")}</span>}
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
  const [federationOff, setFederationOff] = useState(false);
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
    let timer: number;
    const refresh = () => {
      void Promise.all([onDirectorySearch(value),
        stage5<{federation_mode: string}>('GET', '/api/node/info').catch(() => null)])
        .then(([rows, info]) => {
          if (cancelled) return;
          if (info) setFederationOff(info.federation_mode === 'off');
          setDirectoryHits(rows);
        })
        .catch(() => {
          if (!cancelled) setDirectoryHits([]);
        })
        .finally(() => {
          if (cancelled) return;
          setDirectorySearching(false);
          timer = window.setTimeout(refresh, 5000);
        });
    };
    timer = window.setTimeout(refresh, 250);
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
    ? tr("ChatView315")
    : connectionState === "client_outdated"
      ? tr("ChatView316")
      : home ? tr("Sidebar1318") : online ? tr("Sidebar1319") : networkUp ? tr("Sidebar1320") : tr("Sidebar1321");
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
  const myName = profileName(me);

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
              name={myName}
            />
            <span className={`profile-presence ${connState}`} aria-hidden="true" />
          </span>
          <div className="profile-chip-text">
            <div className="me" title={me.username}>{myName}</div>
            <div className={`conn-state ${connState}`} role="status" title={connLabel}>
              {connLabel}
            </div>
          </div>
        </div>
        <div className="sidebar-head-actions">
          <button
            type="button"
            className={`icon-btn ${composeOpen ? "accent" : ""}`}
            title={tr("Sidebar1322")}
            aria-label={tr("Sidebar1322")}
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
            title={tr("SettingsScreen1237")}
            aria-label={tr("SettingsScreen1237")}
            onClick={onSettings}
          >
            <Icon name="settings" size={19} />
          </button>
        </div>
      </header>

      {composeOpen && (
        <>
          <div className="compose-pop-backdrop" onClick={closeCompose} aria-hidden="true" />
          <div className="compose-pop" role="menu" aria-label={tr("Sidebar1323")}>
            <button
              type="button"
              className={`compose-pop-item ${composeMode === "direct" ? "active" : ""}`}
              onClick={() => setComposeMode("direct")}
            >
              <span className="icon-badge kind-photo">
                <Icon name="user-plus" size={16} />
              </span>
              {tr("Sidebar1324")}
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
              {tr("CreateGroupModal390")}
            </button>
            {composeMode === "direct" && (
              <form className="compose-direct" onSubmit={submit}>
                <input
                  ref={peerInputRef}
                  value={peer}
                  onChange={(event) => setPeer(event.target.value)}
                  placeholder={tr("Sidebar1325")}
                  spellCheck={false}
                  autoCapitalize="none"
                  aria-label={tr("Sidebar1326")}
                />
                <button type="submit" className="primary" disabled={busy || !peer.trim()}>
                  {tr("Sidebar1327")}
                </button>
              </form>
            )}
          </div>
        </>
      )}

      {invites.length > 0 && (
        <div className="sidebar-invites">
          <div className="sidebar-invites-head">{tr("Sidebar1328")}{invites.length})</div>
          {invites.map((invite) => (
            <div className="sidebar-invite" key={invite.id}>
              <div className="sidebar-invite-main">
                <div className="sidebar-invite-title">{invite.chat_title}</div>
                <div className="muted small">
                  {invite.inviter_display_name || invite.inviter_username} ·{" "}
                  {invite.member_count}{" "}
                  {invite.member_count === 1 ? tr("App16") : tr("CallOverlay186")}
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
                  {tr("ToastApp50")}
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
                  {tr("ToastApp51")}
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
              <Icon name="user-plus" size={15} /> {tr("Sidebar1329")}{requestChats.length})
            </span>
            <span className="muted small">{requestsOpen ? tr("CallOverlay180") : tr("Sidebar1330")}</span>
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
          placeholder={tr("ChatView341")}
          spellCheck={false}
          autoCapitalize="none"
          aria-label={tr("Sidebar1331")}
        />
        {query && (
          <button
            type="button"
            className="icon-btn sidebar-search-clear"
            title={tr("Composer377")}
            aria-label={tr("Sidebar1332")}
            onClick={() => setQuery("")}
          >
            <Icon name="x" size={14} />
          </button>
        )}
      </div>

      <div className="chat-filters">
        {(
          [
            ["all", tr("Sidebar1333")],
            ["direct", tr("Sidebar1334")],
            ["groups", tr("Sidebar1335")],
            ["archive", tr("Sidebar1336")],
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
          title={tr("Sidebar1337")}
        >
          <div className="avatar saved-avatar">
            <Icon name="bookmark" size={20} />
          </div>
          <div className="chat-meta">
            <div className="chat-title-row">
              <span className="chat-title">{tr("Sidebar1338")}</span>
              {savedChat && savedChat.unread > 0 && (
                <span className="unread-badge">{savedChat.unread}</span>
              )}
            </div>
            <div className="chat-preview">
              {savedChat?.draft ? (
                <span className="chat-preview-text">{tr("Sidebar1316")} {savedChat.draft}</span>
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
                <span className="chat-preview-text">{tr("Sidebar1339")}</span>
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
              ? tr("Sidebar1340")
              : filter === "archive"
                ? tr("Sidebar1341")
                : tr("Sidebar1342")}
          </div>
        )}
      </div>

      {needle.length >= 2 && (
        <div className="sidebar-results">
          {federationOff && <div className="federation-warning" role="status">{tr('federationOff')}</div>}
          {!federationOff && directoryHits.length > 0 && (
            <div className="sidebar-directory">
              <div className="sidebar-results-head">
                <span>{tr("Sidebar1343")}</span>
                {directorySearching && <span className="muted small">…</span>}
              </div>
              {directoryHits.map((row) => (
                <button
                  type="button"
                  className="sidebar-directory-row"
                  key={row.canonical_address}
                  onClick={() => void onCreateChat(row.canonical_address)}
                  title={tr("Sidebar1344", { v0: row.canonical_address })}
                >
                  <span className="sidebar-directory-name">
                    @{row.username}
                    {row.display_name && row.display_name !== row.username
                      ? ` · ${row.display_name}`
                      : ""}
                  </span>
                  <span className="node-badge">
                    {row.node_name || tr("ChatView329")} · {row.node_fingerprint}
                  </span>
                </button>
              ))}
            </div>
          )}
          <div className="sidebar-results-head">
            <span>{tr("Sidebar1345")}</span>
            {searching && <span className="muted small">…</span>}
          </div>
          {!searching && hits.length === 0 && directoryHits.length === 0 && (
            <div className="muted small">{tr("Sidebar1346")}</div>
          )}
          {hits.map((hit) => (
            <button
              type="button"
              className="sidebar-hit"
              key={hit.message_id}
              onClick={() => onJumpToHit(hit)}
              title={tr("ChatInfoModal302")}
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
import { useSyncExternalStore } from 'react';
import { locale as currentLanguage, subscribeLanguage as observeLanguage } from '../i18n.ts';
