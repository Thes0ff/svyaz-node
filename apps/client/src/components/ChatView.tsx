import { locale, subscribeLanguage } from "../i18n.ts";
import { useFederationDelivery } from '../useFederationDelivery';
import type { DeliveryMap } from '../federationDelivery';
import { t as tr } from "../i18n.ts";
import { RatchetPanel, SecureComposer, useRatchet } from './RatchetPanel';
import { ratchetLabels } from '../ratchet';
import {
  Fragment,
  useSyncExternalStore,
  memo,
  useCallback,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  type RefObject,
} from "react";
import {
  createFeedScrollState,
  isAtBottom,
  jumpCompleted,
  jumpRequested,
  shouldFollow,
  showJumpButton,
  switchChat,
  userScrolled,
  userScrolledUp,
  type FeedScrollState,
  type ScrollMetrics,
} from "../chatScroll";
import { dayKey, formatDayLabel, formatTime, plainPreview, systemText } from "../format";
import { centerScrollTop } from "../messageJump";
import { shouldLoadOlder, scrollTopAfterPrepend } from "../chatSwitch";
import { subscriberLabel } from "../channels";
import { chatPresenceStatus } from "../presence";
import {
  groupCallBannerText,
  groupCallHeaderVisible,
  type GroupCallState,
} from "../groupCall";
import type {
  ChatE2eInfo,
  ConnectionState,
  E2eMemberInfo,
  ChatView as Chat,
  LoadedMedia,
  MessageView,
  SearchHit,
  UploadState,
} from "../types";
import Composer, { type PendingMedia } from "./Composer";
import { groupAlbums } from "../mediaAlbum";
import Avatar from "./Avatar";
import type { LightboxItem } from "./Lightbox";
import MessageBubble, { FILE_ACTION_ICON, type ReplyPreview } from "./MessageBubble";
import MessageActionMenu, { type ActionMenuTarget } from "./MessageActionMenu";
import Icon from "./Icon";
import { useEvent } from "../useEvent";
import { menuCapabilities, menuSurface } from "../messageMenu";
import { clearTextSelectionDeferred } from "../selection";
import {
  platformSecondAction,
  type FileAction,
  type FilePlatform,
  type FileTransferView,
} from "../fileTransferState";

export interface SearchState {
  open: boolean;
  query: string;
  hits: SearchHit[];
  allChats: boolean;
  busy: boolean;
  onOpen: () => void;
  onClose: () => void;
  onQuery: (value: string) => void;
  onToggleAll: () => void;
  onJump: (hit: SearchHit) => void;
}

function formatLastSeen(ms: number | null): string {
  if (!ms) return tr("ChatView306");
  const diff = Date.now() - ms;
  if (diff < 60_000) return tr("ChatView307");
  if (diff < 3_600_000) return tr("ChatView308", { v0: Math.floor(diff / 60_000) });
  const d = new Date(ms);
  const today = new Date();
  const sameDay =
    d.getFullYear() === today.getFullYear() &&
    d.getMonth() === today.getMonth() &&
    d.getDate() === today.getDate();
  if (sameDay) return tr("ChatView309", { v0: formatTime(ms) });
  return tr("ChatView310", { v0: d.toLocaleDateString(locale(), {
    day: "numeric",
    month: "long",
  }) });
}

function previewOf(m: MessageView): string {
  if (m.kind === "system") return plainPreview(systemText(m.body));
  if (m.kind === "text") return plainPreview(m.body);
  if (m.kind === "call") return tr("App1");
  switch (m.media_kind) {
    case "photo":
      return tr("App2");
    case "video":
      return tr("App3");
    case "video_note":
      return tr("App4");
    case "voice":
      return tr("App5");
    case "audio":
      return tr("App6");
    default:
      return m.media_name ?? tr("App7");
  }
}

const GROUP_GAP_MS = 5 * 60 * 1000;

function metricsOf(el: HTMLElement): ScrollMetrics {
  return { scrollTop: el.scrollTop, scrollHeight: el.scrollHeight, clientHeight: el.clientHeight };
}

interface MessageFeedProps {
  messages: MessageView[];
  unread: number;
  media: Record<string, LoadedMedia>;
  uploads?: Record<string, UploadState>;
  fileTransfers?: Record<string, FileTransferView>;
  isGroup: boolean;
  isChannel: boolean;
  channelTitle: string;
  commentsEnabled: boolean;
  meId: string;
  peerReadSeq: number;
  delivery?: DeliveryMap;
  highlightId: string | null;
  names: Map<string, string>;
  avatars: Map<string, E2eMemberInfo>;
  replyPreviews: Map<string, ReplyPreview | null>;
  onOpenPhoto: (item: LightboxItem) => void;
  onReact: (m: MessageView, emoji: string) => void;
  onJumpTo: (id: string) => void;
  onDownloadDeferred: (m: MessageView) => void;
  onFileAction: (m: MessageView, action: FileAction) => void;
  onRequestMenu: (m: MessageView, element: HTMLElement, point: { x: number; y: number } | null) => void;
  onRequestUpdate: () => void;
  onCancelUpload: (m: MessageView) => void;
  onResumeUpload: (m: MessageView) => void;
  onOpenComments: (post: MessageView) => void;
  contentRef: RefObject<HTMLDivElement>;
}

/**
 * The bubble list on its own. `ChatView` re-renders for things that never touch
 * the feed (typing indicator, reply banner, search box, header menu); memoising
 * this subtree means those renders cost a handful of nodes instead of every
 * row in a long conversation.
 */
function MessageFeed({
  messages,
  unread,
  media,
  uploads,
  fileTransfers,
  isGroup,
  isChannel,
  channelTitle,
  commentsEnabled,
  meId,
  peerReadSeq,
  delivery,
  highlightId,
  names,
  avatars,
  replyPreviews,
  onOpenPhoto,
  onReact,
  onJumpTo,
  onDownloadDeferred,
  onFileAction,
  onRequestMenu,
  onRequestUpdate,
  onCancelUpload,
  onResumeUpload,
  onOpenComments,
  contentRef,
}: MessageFeedProps) {
  useSyncExternalStore(subscribeLanguage, locale, locale);
  const rows = useMemo(() => {
    let remaining = unread;
    let unreadId: string | undefined;
    for (let i = messages.length - 1; i >= 0 && remaining > 0; i--) {
      const m = messages[i];
      if (!m.is_mine && !m.deleted && m.kind !== "system" && --remaining === 0) unreadId = m.id;
    }
    return groupAlbums(messages, unreadId);
  }, [messages, unread]);
  let currentDay = "";
  return (
    <div className="messages-content" ref={contentRef}>
      {rows.map(({message, album}, index) => {
        const key = dayKey(message.created_at);
        const showDivider = key !== currentDay && message.kind !== "system";
        if (message.kind !== "system") currentDay = key;
        const previous = rows[index - 1];
        const prev = previous?.album ? previous.album[previous.album.length - 1] : previous?.message ?? null;
        const joined =
          !showDivider &&
          message.kind !== "system" &&
          prev !== null &&
          prev.kind !== "system" &&
          prev.sender_id === message.sender_id &&
          Math.abs(message.created_at - prev.created_at) < GROUP_GAP_MS;
        return (
          <Fragment key={message.id}>
            {showDivider && (
              <div className="day-divider">
                <span>{formatDayLabel(message.created_at)}</span>
              </div>
            )}
            <MessageBubble
              joined={joined}
              m={message}
              album={album}
              albumMedia={album ? media : undefined}
              albumUploads={album ? uploads : undefined}
              albumTransfers={album ? fileTransfers : undefined}
              media={media[message.id]}
              isGroup={isGroup}
              isChannel={isChannel}
              channelTitle={channelTitle}
              commentsEnabled={commentsEnabled}
              onOpenComments={onOpenComments}
              senderName={names.get(message.sender_id)}
              senderAvatar={avatars.get(message.sender_id)}
              meId={meId}
              peerReadSeq={peerReadSeq}
              delivery={delivery}
              highlight={highlightId === message.id || !!album?.some(item => item.id === highlightId)}
              replyPreview={replyPreviews.get(message.id) ?? null}
              onOpenPhoto={onOpenPhoto}
              onReact={onReact}
              onJumpTo={onJumpTo}
              onDownloadDeferred={onDownloadDeferred}
              fileTransfer={fileTransfers?.[message.id]}
              onFileAction={onFileAction}
              onRequestMenu={onRequestMenu}
              onRequestUpdate={onRequestUpdate}
              upload={uploads?.[message.id]}
              onCancelUpload={onCancelUpload}
              onResumeUpload={onResumeUpload}
            />
          </Fragment>
        );
      })}
    </div>
  );
}

const MemoMessageFeed = memo(MessageFeed);

export default function ChatView({
  chat,
  meId,
  messages,
  media,
  e2eInfo,
  online,
  connectionState = online ? "connected" : "disconnected",
  home = false,
  busy,
  typingLabel,
  highlightId,
  migrationNotice = null,
  detachedFromTail = false,
  onReloadTail,
  search,
  replyTo,
  onBack,
  onOpenGroupInfo,
  onOpenInfo,
  onSendText,
  onSendMedia,
  uploadMiB,
  onTyping,
  onOpenPhoto,
  onError,
  onCallAudio,
  onCallVideo,
  inCall,
  onReply,
  onCancelReply,
  onEdit,
  onDelete,
  onReact,
  onExport,
  onToggleProtect,
  onDownloadDeferred,
  onPin,
  onUnpin,
  onForward,
  onToggleMute,
  onSaveDraft,
  draft,
  onUploadChatAvatar,
  onDeleteChatAvatar,
  onJumpTo,
  onRequestUpdate,
  uploads,
  fileTransfers,
  filePlatform,
  onFileAction,
  onCancelUpload,
  onResumeUpload,
  onOpenComments,
  onLoadOlder,
  onMarkViews,
  groupCallCount = 0,
  groupCallJoined = false,
  groupCallState = "idle",
  onStartGroupCall,
  onJoinGroupCall,
  onAcceptRequest,
  onDeclineRequest,
}: {
  chat: Chat;
  meId: string;
  messages: MessageView[];
  media: Record<string, LoadedMedia>;
  e2eInfo: ChatE2eInfo | null;
  online: boolean;
  connectionState?: ConnectionState;
  home?: boolean;
  busy: boolean;
  typingLabel: string | null;
  highlightId: string | null;
  /** Stage 4A: verified peer migration to a new home node. */
  migrationNotice?: string | null;
  /** The loaded feed is a jump/history slice that ends before the chat tail. */
  detachedFromTail?: boolean;
  /** Re-read the newest page and replace the stale slice. */
  onReloadTail: (chatId: string) => Promise<MessageView[]>;
  search: SearchState;
  replyTo: MessageView | null;
  onBack: () => void;
  onOpenGroupInfo: () => void;
  onOpenInfo: () => void;
  onSendText: (body: string) => Promise<boolean>;
  onSendMedia: (items: PendingMedia[], caption: string) => Promise<boolean>;
  uploadMiB?: number;
  onTyping: () => void;
  onOpenPhoto: (item: LightboxItem) => void;
  onError: (message: string) => void;
  onCallAudio: () => void;
  onCallVideo: () => void;
  inCall: boolean;
  onReply: (m: MessageView) => void;
  onCancelReply: () => void;
  onEdit: (m: MessageView) => void;
  onDelete: (m: MessageView, forEveryone: boolean) => void;
  onReact: (m: MessageView, emoji: string) => void;
  onExport: (m: MessageView) => void;
  onToggleProtect: (m: MessageView, protectedNext: boolean) => void;
  onDownloadDeferred: (m: MessageView) => void;
  fileTransfers?: Record<string, FileTransferView>;
  filePlatform: FilePlatform;
  onFileAction: (m: MessageView, action: FileAction) => void;
  onPin: (m: MessageView) => void;
  onUnpin: () => void;
  onForward: (m: MessageView) => void;
  onToggleMute: () => void;
  onSaveDraft: (value: string) => void;
  draft: string;
  onUploadChatAvatar: (file: File) => void;
  onDeleteChatAvatar: () => void;
  onJumpTo: (id: string) => void;
  onRequestUpdate: () => void;
  uploads?: Record<string, UploadState>;
  onCancelUpload?: (m: MessageView) => void;
  onResumeUpload?: (m: MessageView) => void;
  onOpenComments: (post: MessageView) => void;
  onLoadOlder: (chatId: string, beforeId: string) => Promise<number>;
  onMarkViews: (chatId: string, messageIds: string[]) => void;
  /** Participants of a running room in this chat (banner), 0 when idle. */
  groupCallCount?: number;
  /** We are already inside that room, so the banner must stay hidden. */
  groupCallJoined?: boolean;
  groupCallState?: GroupCallState;
  onStartGroupCall?: () => void;
  onJoinGroupCall?: () => void;
  /** Accept an incoming federated message request. */
  onAcceptRequest: () => Promise<void>;
  /** Decline the request; `block` also blocks the sender on this node. */
  onDeclineRequest: (block: boolean) => Promise<void>;
}) {
  const isGroup = chat.kind === "group";
  const federation = useFederationDelivery(chat.peer_node_id || chat.owner_node_id ? chat.id : undefined, messages);
  const isSaved = chat.kind === "saved";
  const isChannel = chat.is_channel;
  const eligible = !isSaved && !isChannel && !chat.is_official && chat.request_state === "none";
  const secure = useRatchet(chat.id, eligible);
  const canEditAvatar = isGroup && chat.role === "admin";
  const canPin = !isGroup || chat.role === "admin";
  // A downloaded attachment is not “saved” again: the menu row uses the same
  // platform action as the card's second button, so its label never lies.
  const secondFileAction = useMemo(() => {
    const action = platformSecondAction(filePlatform);
    return { label: action.label, icon: FILE_ACTION_ICON[action.action] };
  }, [filePlatform]);
  const avatarInputRef = useRef<HTMLInputElement | null>(null);
  const listRef = useRef<HTMLDivElement | null>(null);
  const contentRef = useRef<HTMLDivElement>(null);
  // “Load older” cursor: one page at a time. `exhaustedAt` remembers an empty
  // page, but only for a few seconds: catch-up may still be filling the local
  // history in the background, so a permanent latch could hide it forever.
  const olderRef = useRef({ chatId: chat.id, loading: false, exhaustedAt: 0 });
  const prependAnchorRef = useRef<{ scrollTop: number; scrollHeight: number } | null>(null);
  // Authoritative “pinned to the end” state; React only mirrors it for the UI.
  const pinRef = useRef<FeedScrollState>(createFeedScrollState(chat.id));
  const highlightRef = useRef<string | null>(null);
  const [feedScroll, setFeedScroll] = useState<FeedScrollState>(pinRef.current);
  const settleTimerRef = useRef<number | null>(null);
  const [menuOpen, setMenuOpen] = useState(false);
  const chatMenuRef = useRef<HTMLDivElement | null>(null);
  // One shared action menu for the whole feed. Right-click and long-press both
  // land here, so no bubble ever mounts a menu of its own.
  const [actionTarget, setActionTarget] = useState<ActionMenuTarget | null>(null);
  const closeActionMenu = useCallback(() => setActionTarget(null), []);

  // Outside click / Escape closes the header menu; without it the popover could
  // sit on top of the feed after the user tapped elsewhere on a phone.
  useEffect(() => {
    if (!menuOpen) return;
    const onPointerDown = (event: PointerEvent) => {
      const target = event.target as Node | null;
      if (target && chatMenuRef.current?.contains(target)) return;
      setMenuOpen(false);
    };
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape") setMenuOpen(false);
    };
    window.addEventListener("pointerdown", onPointerDown, true);
    window.addEventListener("keydown", onKeyDown);
    return () => {
      window.removeEventListener("pointerdown", onPointerDown, true);
      window.removeEventListener("keydown", onKeyDown);
    };
  }, [menuOpen]);

  const names = useMemo(() => {
    const map = new Map<string, string>();
    for (const member of e2eInfo?.members ?? []) map.set(member.user_id, member.username);
    return map;
  }, [e2eInfo]);

  const byId = useMemo(() => {
    const map = new Map<string, MessageView>();
    for (const message of messages) map.set(message.id, message);
    return map;
  }, [messages]);

  const avatars = useMemo(() => {
    return new Map(e2eInfo?.members.map(member => [member.user_id, member]));
  }, [e2eInfo]);

  const language = locale();
  const replyPreviewFor = useCallback(
    (m: MessageView): ReplyPreview | null => {
      if (!m.reply_to_message_id) return null;
      const target = byId.get(m.reply_to_message_id);
      if (!target) return { author: tr("chatMenu119"), text: tr("ChatView311") };
      const author = target.is_mine ? tr("App26") : names.get(target.sender_id) ?? tr("CallOverlay173");
      return { author, text: previewOf(target) };
    },
    [byId, names, language],
  );

  // One preview object per message, reused across renders while its text is
  // unchanged: freshly built objects would defeat the bubble memo.
  const replyCacheRef = useRef(new Map<string, ReplyPreview | null>());
  const replyPreviews = useMemo(() => {
    const next = new Map<string, ReplyPreview | null>();
    const cache = replyCacheRef.current;
    for (const message of messages) {
      const built = replyPreviewFor(message);
      const previous = cache.get(message.id);
      next.set(
        message.id,
        previous &&
          previous.author === built?.author &&
          previous.text === built?.text &&
          previous.mediaKind === built?.mediaKind
          ? previous
          : built,
      );
    }
    replyCacheRef.current = next;
    return next;
  }, [messages, replyPreviewFor]);

  // Stable dispatchers for the memoised feed: `App` passes inline arrows, so
  // without this every App render would hand the list brand-new callbacks.
  const feedOpenPhoto = useEvent(onOpenPhoto);
  const feedReply = useEvent(onReply);
  const feedEdit = useEvent(onEdit);
  const feedDelete = useEvent(onDelete);
  const feedReact = useEvent(onReact);
  const feedJumpTo = useEvent(onJumpTo);
  const feedExport = useEvent(onExport);
  const feedToggleProtect = useEvent(onToggleProtect);
  const feedDownloadDeferred = useEvent(onDownloadDeferred);
  const feedFileAction = useEvent(onFileAction);
  const feedPin = useEvent(onPin);
  const feedUnpin = useEvent(onUnpin);
  const feedForward = useEvent(onForward);
  const feedRequestUpdate = useEvent(onRequestUpdate);
  const feedCancelUpload = useEvent(onCancelUpload ?? (() => undefined));
  const feedResumeUpload = useEvent(onResumeUpload ?? (() => undefined));
  const feedOpenComments = useEvent(onOpenComments);

  const feedRequestMenu = useEvent(
    (m: MessageView, element: HTMLElement, point: { x: number; y: number } | null) => {
      const rect = element.getBoundingClientRect();
      let selectionText: string | null = null;
      // A long-press (no cursor point) must never carry the native range into
      // the menu. A right-click keeps the selection so “Копировать выделенное”
      // still sees exactly what the mouse selected.
      if (point) {
        const selection = window.getSelection();
        const text = selection?.toString() ?? "";
        const anchor = selection?.anchorNode ?? null;
        if (text.trim() && anchor && element.contains(anchor)) selectionText = text;
      } else {
        clearTextSelectionDeferred();
      }
      const isChannelPost = isChannel && !m.thread_root_id;
      setActionTarget({
        message: m,
        surface: menuSurface(
          window.innerWidth,
          typeof window.matchMedia === "function" &&
            window.matchMedia("(pointer: coarse)").matches,
        ),
        point,
        rect: { top: rect.top, left: rect.left, width: rect.width, height: rect.height },
        capabilities: menuCapabilities({
          isMine: m.is_mine,
          isGroup,
          isAdmin: chat.role === "admin",
          isChannelPost,
          isComment: false,
          isOfficial: Boolean(chat.is_official),
          canPin: canPin,
          pinned: chat.pinned_message_id === m.id,
          hasBody:
            (m.kind === "text" && Boolean(m.body?.trim())) ||
            (m.kind === "media" && Boolean(m.body?.trim())),
          hasLocalMedia:
            m.kind === "media" &&
            (m.media_state === "local" || Boolean(m.file_downloaded)),
          fileAction:
            m.kind === "media" && m.media_kind === "file" && m.file_downloaded
              ? secondFileAction
              : null,
          mediaProtected: Boolean(m.media_protected),
          hasSelection: Boolean(selectionText),
          allowReply: !isChannelPost,
          // A super-admin/channel admin edits any official post; elsewhere only
          // the author does, and an ordinary member never edits a feed post.
          allowEdit:
            m.kind === "text" &&
            (chat.is_official ? chat.role === "admin" : m.is_mine),
        }),
        meId,
        author: m.is_mine ? tr("App26") : names.get(m.sender_id) ?? tr("CallOverlay173"),
        media: media[m.id],
        selectionText,
      });
    },
  );

  /** Mirror the authoritative pin state into React (no-op when unchanged). */
  const commitScroll = useCallback((next: FeedScrollState) => {
    if (next === pinRef.current) return;
    pinRef.current = next;
    setFeedScroll(next);
  }, []);

  const settle = useCallback(() => {
    const el = listRef.current;
    if (!el) return;
    commitScroll(jumpCompleted(pinRef.current, metricsOf(el)));
  }, [commitScroll]);

  /**
   * Jump to the very last message **instantly**. `scrollTop = scrollHeight` is
   * used on purpose: a smooth animation on a long chat is interrupted by media
   * decoding and layout, which is exactly what left the feed in the middle. The
   * old CSS `scroll-behavior: smooth` animated even this assignment, so it was
   * removed from `.messages`.
   */
  const snapToBottom = useCallback(() => {
    const el = listRef.current;
    if (!el) return;
    el.scrollTop = el.scrollHeight;
    settle();
  }, [settle]);

  /** Centre one bubble in the feed without animation. Returns `false` when the
   * row is not in the DOM yet (the jump window is still loading). */
  const centerOn = useCallback((id: string): boolean => {
    const el = listRef.current;
    const target = document.getElementById(`msg-${id}`);
    if (!el || !target || !el.contains(target)) return false;
    const elRect = el.getBoundingClientRect();
    const targetRect = target.getBoundingClientRect();
    el.scrollTop = centerScrollTop(
      el.scrollTop,
      targetRect.top - elRect.top,
      targetRect.height,
      el.clientHeight,
      el.scrollHeight,
    );
    return true;
  }, []);

  /** Smooth scroll used by the explicit “down to new messages” button. */
  const smoothToBottom = useCallback(() => {
    const el = listRef.current;
    if (!el) return;
    commitScroll(jumpRequested(pinRef.current));
    if (settleTimerRef.current !== null) window.clearTimeout(settleTimerRef.current);
    el.scrollTo({ top: el.scrollHeight, behavior: "smooth" });
    // Some WebViews ignore `behavior: "smooth"`; settle anyway so the button
    // can never stay stuck hidden.
    settleTimerRef.current = window.setTimeout(() => {
      settleTimerRef.current = null;
      if (!pinRef.current.settling) return;
      if (el.scrollTop < el.scrollHeight - el.clientHeight) el.scrollTop = el.scrollHeight;
      settle();
    }, 700);
  }, [commitScroll, settle]);

  /**
   * The explicit “down” action. A normal feed only scrolls; a jump slice must
   * fetch the real tail first — its own bottom is still far from the newest
   * message, so scrolling there would leave the button pointing at nothing.
   */
  const goToTail = useCallback(() => {
    if (!detachedFromTail) {
      smoothToBottom();
      return;
    }
    commitScroll(jumpRequested(pinRef.current));
    void onReloadTail(chat.id)
      .then(() => snapToBottom())
      .catch(() => settle());
  }, [
    chat.id,
    commitScroll,
    detachedFromTail,
    onReloadTail,
    settle,
    smoothToBottom,
    snapToBottom,
  ]);

  // Entering a chat (including the last one at start) always begins pinned to
  // the end. The jump runs in a layout effect so the first paint is already on
  // the last message and the “down” button never flashes.
  useLayoutEffect(() => {
    if (settleTimerRef.current !== null) {
      window.clearTimeout(settleTimerRef.current);
      settleTimerRef.current = null;
    }
    commitScroll(switchChat(pinRef.current, chat.id));
    snapToBottom();
  }, [chat.id, commitScroll, snapToBottom]);

  // A new chat starts with a fresh older-history cursor; the anchor of the
  // previous chat must not shift the new feed.
  useLayoutEffect(() => {
    olderRef.current = { chatId: chat.id, loading: false, exhaustedAt: 0 };
    prependAnchorRef.current = null;
  }, [chat.id]);

  // Messages arrive asynchronously after `open_chat`; until the list belongs to
  // the chat in the header, hide the previous chat's bubbles instead of showing
  // them and scrolling through them.
  const feedReady = messages.length === 0 || messages[0].chat_id === chat.id;
  const visibleMessages = feedReady ? messages : [];
  const lastId =
    visibleMessages.length > 0 ? visibleMessages[visibleMessages.length - 1].id : "";

  useLayoutEffect(() => {
    if (!feedReady) return;
    if (shouldFollow(pinRef.current)) snapToBottom();
  }, [lastId, visibleMessages.length, feedReady, snapToBottom]);

  /** Pull one older page when the feed reaches the top. */
  const requestOlder = useCallback(() => {
    const el = listRef.current;
    const state = olderRef.current;
    if (!el || state.chatId !== chat.id || state.loading) return;
    // An empty page is retried after a pause: the background catch-up may add
    // the missing history a moment later.
    if (state.exhaustedAt > 0 && Date.now() - state.exhaustedAt < 5000) return;
    if (visibleMessages.length === 0) return;
    const beforeId = visibleMessages[0].id;
    state.loading = true;
    prependAnchorRef.current = { scrollTop: el.scrollTop, scrollHeight: el.scrollHeight };
    void onLoadOlder(chat.id, beforeId)
      .then((added) => {
        if (olderRef.current.chatId !== chat.id) return;
        olderRef.current.loading = false;
        if (added === 0) {
          olderRef.current.exhaustedAt = Date.now();
          prependAnchorRef.current = null;
        } else if (added < 0) {
          // Stale page (chat switch or jump): drop the anchor and retry later
          // instead of latching “no more history”.
          prependAnchorRef.current = null;
        } else {
          olderRef.current.exhaustedAt = 0;
        }
      })
      .catch(() => {
        if (olderRef.current.chatId !== chat.id) return;
        olderRef.current.loading = false;
        prependAnchorRef.current = null;
      });
  }, [chat.id, visibleMessages, onLoadOlder]);

  // Older rows were prepended: shift `scrollTop` by exactly the height that was
  // inserted so the bubble the user was reading stays under the cursor. Keyed
  // on the first visible row: an appended message must not consume the anchor.
  const firstVisibleId = visibleMessages.length > 0 ? visibleMessages[0].id : "";
  useLayoutEffect(() => {
    const anchor = prependAnchorRef.current;
    const el = listRef.current;
    if (!anchor || !el || !feedReady) return;
    el.scrollTop = scrollTopAfterPrepend(anchor, el.scrollHeight);
    prependAnchorRef.current = null;
  }, [firstVisibleId, feedReady]);

  // Growing content (photos, videos, fonts) and a shrinking viewport (keyboard)
  // must not leave the feed hanging above the last message while pinned. While
  // a jump is active the feed stays unpinned and the target is re-centred
  // instead, so a late image that grows above it cannot push it off screen.
  useEffect(() => {
    const list = listRef.current;
    if (!list || typeof ResizeObserver === "undefined") return;
    const observer = new ResizeObserver(() => {
      const target = highlightRef.current;
      if (target) {
        centerOn(target);
        return;
      }
      if (shouldFollow(pinRef.current)) snapToBottom();
    });
    observer.observe(list);
    if (contentRef.current) observer.observe(contentRef.current);
    return () => observer.disconnect();
  }, [chat.id, snapToBottom, centerOn]);

  // Wheel/touch up is an explicit “I am reading history” signal: unpin at once,
  // without waiting to cross the 90 px threshold. Scrollbar dragging reaches the
  // same state through the `scroll` event.
  useEffect(() => {
    const el = listRef.current;
    if (!el) return;
    let touchY: number | null = null;
    const onWheel = (event: WheelEvent) => {
      if (event.deltaY < 0) commitScroll(userScrolledUp(pinRef.current));
    };
    const onTouchStart = (event: TouchEvent) => {
      touchY = event.touches[0]?.clientY ?? null;
    };
    const onTouchMove = (event: TouchEvent) => {
      const y = event.touches[0]?.clientY ?? null;
      if (y !== null && touchY !== null && y - touchY > 6) {
        commitScroll(userScrolledUp(pinRef.current));
      }
      touchY = y;
    };
    el.addEventListener("wheel", onWheel, { passive: true });
    el.addEventListener("touchstart", onTouchStart, { passive: true });
    el.addEventListener("touchmove", onTouchMove, { passive: true });
    return () => {
      el.removeEventListener("wheel", onWheel);
      el.removeEventListener("touchstart", onTouchStart);
      el.removeEventListener("touchmove", onTouchMove);
    };
  }, [commitScroll]);

  useEffect(
    () => () => {
      if (settleTimerRef.current !== null) window.clearTimeout(settleTimerRef.current);
    },
    [],
  );

  // Jump to a message (search hit, profile media, reply quote, pinned bar):
  // release the bottom pin in a layout effect (before paint, so the feed is
  // never snapped back), then centre the target. The bubble may not be in the
  // DOM yet — `open_chat_at` loads the window asynchronously — so retry for a
  // couple of seconds instead of relying on one short timer. The scroll is an
  // instant `scrollTop` assignment: a smooth animation on a long feed is
  // interrupted by image decoding and layout and freezes mid-way.
  useLayoutEffect(() => {
    highlightRef.current = highlightId;
    if (!highlightId) return;
    commitScroll(userScrolledUp(pinRef.current));
    let tries = 0;
    let timer: number | null = null;
    const attempt = () => {
      timer = null;
      if (highlightRef.current !== highlightId) return;
      if (centerOn(highlightId)) return;
      if (tries++ < 40) timer = window.setTimeout(attempt, 50);
    };
    attempt();
    return () => {
      if (timer !== null) window.clearTimeout(timer);
    };
  }, [highlightId, messages, commitScroll, centerOn]);

  function onScroll() {
    const el = listRef.current;
    if (!el) return;
    const metrics = metricsOf(el);
    if (pinRef.current.settling) {
      if (isAtBottom(metrics)) commitScroll(jumpCompleted(pinRef.current, metrics));
      return;
    }
    commitScroll(userScrolled(pinRef.current, metrics));
    // Reading history at the top: fetch the previous page from SQLite. A jump
    // must not trigger it (the target may legitimately sit near the top).
    if (!highlightRef.current && shouldLoadOlder(metrics)) requestOlder();
  }

  /** Sending our own message re-pins the feed to the end. */
  const pinForOwnMessage = useCallback(() => {
    commitScroll(jumpRequested(pinRef.current));
    snapToBottom();
  }, [commitScroll, snapToBottom]);

  const handleSendText = useCallback(
    async (body: string): Promise<boolean> => {
      pinForOwnMessage();
      return onSendText(body);
    },
    [onSendText, pinForOwnMessage],
  );

  const handleSendMedia = useCallback(
    async (items: PendingMedia[], caption: string): Promise<boolean> => {
      pinForOwnMessage();
      return onSendMedia(items, caption);
    },
    [onSendMedia, pinForOwnMessage],
  );

  const showJump = showJumpButton(feedScroll) || detachedFromTail;

  // Channel view counter: one batched, de-duplicated report per post that
  // actually enters the viewport. The engine re-emits the patched rows, so the
  // local `views_count` updates without another read.
  const viewedRef = useRef<Set<string>>(new Set());
  useEffect(() => {
    if (!chat.is_channel) return;
    if (typeof IntersectionObserver === "undefined") return;
    const pending = new Set<string>();
    let timer: number | null = null;
    const flush = () => {
      timer = null;
      const ids = Array.from(pending).filter((id) => !viewedRef.current.has(id));
      pending.clear();
      if (ids.length === 0) return;
      for (const id of ids) viewedRef.current.add(id);
      onMarkViews(chat.id, ids);
    };
    const observer = new IntersectionObserver(
      (entries) => {
        for (const entry of entries) {
          if (!entry.isIntersecting) continue;
          const id = (entry.target as HTMLElement).dataset.messageId;
          if (!id || viewedRef.current.has(id)) continue;
          pending.add(id);
        }
        if (pending.size > 0 && timer === null) {
          timer = window.setTimeout(flush, 700);
        }
      },
      { root: listRef.current, threshold: 0.5 },
    );
    const nodes = contentRef.current?.querySelectorAll<HTMLElement>("[data-message-id]");
    nodes?.forEach((node) => observer.observe(node));
    return () => {
      observer.disconnect();
      if (timer !== null) window.clearTimeout(timer);
    };
  }, [chat.id, chat.is_channel, visibleMessages.length, onMarkViews]);

  // Stage 2D: a photo whose original was evicted from the local LRU is fetched
  // back as soon as its bubble is actually in view. A cache miss alone must not
  // look like “срок хранения истёк” — the node may still hold the file.
  const autoRefetchRef = useRef<Set<string>>(new Set());
  useEffect(() => {
    if (typeof IntersectionObserver === "undefined") return;
    const list = listRef.current;
    if (!list) return;
    const byId = new Map(visibleMessages.map((message) => [message.id, message]));
    let chain: Promise<void> = Promise.resolve();
    const observer = new IntersectionObserver(
      (entries) => {
        for (const entry of entries) {
          if (!entry.isIntersecting) continue;
          const id = (entry.target as HTMLElement).dataset.messageId;
          const message = id ? byId.get(id) : undefined;
          if (!message || message.media_kind !== "photo") continue;
          if (message.media_state !== "evicted") continue;
          if (autoRefetchRef.current.has(message.id)) continue;
          autoRefetchRef.current.add(message.id);
          observer.unobserve(entry.target);
          chain = chain
            .then(() => Promise.resolve(onDownloadDeferred(message)))
            .catch(() => undefined);
        }
      },
      { root: list, threshold: 0.6 },
    );
    const nodes = contentRef.current?.querySelectorAll<HTMLElement>("[data-message-id]");
    nodes?.forEach((node) => {
      const message = byId.get(node.dataset.messageId ?? "");
      if (message?.media_kind === "photo" && message.media_state === "evicted") {
        observer.observe(node);
      }
    });
    return () => observer.disconnect();
  }, [chat.id, visibleMessages, media, onDownloadDeferred]);

  const memberCount = e2eInfo?.members.length ?? 0;
  const pinnedMessage = chat.pinned_message_id
    ? byId.get(chat.pinned_message_id) ?? null
    : null;

  let subtitle: string;
  const peerStatus = isSaved || isGroup || isChannel ? null : chatPresenceStatus(chat);
  if (home) {
    subtitle = isSaved || isGroup || isChannel ? tr("ChatView312") : tr("ChatView313");
  } else if (isSaved) {
    // «Избранное» has exactly one member — the owner. A presence line would be
    // meaningless, so the subtitle explains what the chat is for instead.
    subtitle = tr("ChatView314");
  } else if (typingLabel) {
    subtitle = typingLabel;
  } else if (connectionState === "server_outdated") {
    subtitle = tr("ChatView315");
  } else if (connectionState === "client_outdated") {
    subtitle = tr("ChatView316");
  } else if (!online) {
    subtitle = tr("ChatView317");
  } else if (isChannel) {
    subtitle = memberCount > 0 ? subscriberLabel(memberCount) : tr("ChatView318");
  } else if (isGroup) {
    subtitle = memberCount > 0 ? tr("ChatView319", { v0: memberCount }) : tr("App49");
  } else if (peerStatus === "online") {
    subtitle = tr("ChatView320");
  } else if (peerStatus === "away") {
    subtitle = tr("ChatView321");
  } else {
    subtitle = formatLastSeen(chat.peer_last_seen_at);
  }

  return (
    <>
      <header className="chat-head">
        <button className="icon back" title={tr("ChatView322")} onClick={onBack} aria-label={tr("ChatView322")}>
          <Icon name="chevron-left" size={22} />
        </button>
        {canEditAvatar ? (
          <div className="avatar-edit-wrap">
            <button
              type="button"
              className="small-avatar chat-head-avatar-btn avatar-editable"
              title={tr("ChatView323")}
              onClick={() => avatarInputRef.current?.click()}
            >
              <Avatar
                className="group-avatar"
                avatarId={chat.avatar_id}
                hash={chat.avatar_hash}
                name={chat.title}
              />
            </button>
            <input
              ref={avatarInputRef}
              type="file"
              accept="image/*"
              hidden
              onChange={(event) => {
                const file = event.target.files?.[0];
                if (file) onUploadChatAvatar(file);
                event.target.value = "";
              }}
            />
            {(chat.avatar_id || chat.avatar_hash) && (
              <button
                type="button"
                className="avatar-remove"
                title={tr("ChatView324")}
                onClick={onDeleteChatAvatar}
              >
                <Icon name="x" size={12} />
              </button>
            )}
          </div>
        ) : (
          <Avatar
            className={`small-avatar${isGroup ? " group-avatar" : ""}`}
            user={chat.kind === "direct" && chat.peer_id ? avatars.get(chat.peer_id) : undefined}
            avatarId={chat.avatar_id}
            hash={chat.avatar_hash}
            name={chat.title}
          />
        )}
        <button
          className="chat-head-main"
          onClick={isChannel ? onOpenGroupInfo : onOpenInfo}
          title={isChannel ? tr("ChatView325") : tr("ChatView326")}
        >
          <span className="chat-title">
            {isChannel && (
              <span className="chat-head-channel" title={tr("ChatView327")} aria-hidden="true">
                <Icon name="megaphone" size={13} />
              </span>
            )}
            <span className="chat-title-text">{chat.title}</span>
            {chat.peer_node_id && (
              <span
                className="chat-head-node"
                title={tr("ChatView328", { v0: chat.peer_node_name || chat.peer_node_id })}
              >
                <Icon name="globe" size={11} />
                <span className="chat-head-node-label">
                  {chat.peer_node_name || tr("ChatView329")}
                </span>
              </span>
            )}
            {!chat.peer_node_id && chat.owner_node_id && (
              <span
                className="chat-head-node"
                title={tr("ChatView330", { v0: chat.owner_node_name || chat.owner_node_id })}
              >
                <Icon name="globe" size={11} />
                <span className="chat-head-node-label">
                  {chat.owner_node_name || tr("ChatView329")}
                </span>
              </span>
            )}
            {chat.is_official ? (
              <span
                className="chat-head-official"
                title={tr("ChatView331")}
                aria-label={tr("ChatView332")}
              >
                <Icon name="badge-check" size={14} />
              </span>
            ) : (
              <span
                className="chat-head-lock"
                title={tr("ChatInfoModal304")}
                aria-hidden="true"
              >
                <Icon name="lock" size={12} />
              </span>
            )}
          </span>
          <span
            className={`muted small chat-subtitle ${typingLabel ? "typing" : ""} ${
              !isGroup && !typingLabel && peerStatus ? `presence-${peerStatus}` : ""
            }`}
          >
            {secure.protected ? ratchetLabels[secure.view.status] : subtitle}
          </span>
        </button>
        <div className="chat-head-actions">
          {eligible && (
            <button className="icon" title={tr("ChatView333")} onClick={() => secure.show(true)}>v3</button>
          )}
          <button
            className={`icon search-head-btn ${search.open ? "active" : ""}`}
            title={tr("ChatView334")}
            aria-label={tr("ChatView334")}
            onClick={search.open ? search.onClose : search.onOpen}
          >
            <Icon name="search" size={19} />
          </button>
          <button
            className={`icon mute-head-btn ${chat.muted ? "active" : ""}`}
            title={chat.muted ? tr("chatMenu101") : tr("ChatView335")}
            aria-label={chat.muted ? tr("chatMenu101") : tr("ChatView335")}
            onClick={onToggleMute}
          >
            <Icon name={chat.muted ? "bell-off" : "bell"} size={19} />
          </button>
          {!isSaved && !isChannel && (
            <>
              <button
                className="icon call-head-btn"
                title={tr("ChatView336")}
                aria-label={tr("ChatView336")}
                onClick={onCallAudio}
                disabled={!online || inCall}
              >
                <Icon name="phone" size={19} />
              </button>
              <button
                className="icon call-head-btn"
                title={tr("ChatView337")}
                aria-label={tr("ChatView337")}
                onClick={onCallVideo}
                disabled={!online || inCall}
              >
                <Icon name="video-cam" size={20} />
              </button>
            </>
          )}
          {groupCallHeaderVisible(chat, groupCallState) && (
            <button
              className="icon group-call-head-btn"
              title={tr("App25")}
              aria-label={tr("App25")}
              onClick={() => onStartGroupCall?.()}
            >
              <Icon name="users" size={20} />
            </button>
          )}
          {isGroup && (
            <button
              className="icon group-info-btn"
              title={tr("ChatView338")}
              aria-label={tr("ChatView339")}
              onClick={onOpenGroupInfo}
            >
              <Icon name="info" size={19} />
            </button>
          )}
          <div className="chat-menu" ref={chatMenuRef}>
            <button
              type="button"
              className="icon chat-menu-btn"
              title={tr("ChatView340")}
              aria-label={tr("ChatView340")}
              aria-expanded={menuOpen}
              onClick={() => setMenuOpen((value) => !value)}
            >
              <Icon name="more-vertical" size={20} />
            </button>
            {menuOpen && (
              <div className="chat-menu-pop" role="menu">
                <button
                  type="button"
                  role="menuitem"
                  onClick={() => {
                    setMenuOpen(false);
                    if (search.open) search.onClose();
                    else search.onOpen();
                  }}
                >
                  <Icon name="search" size={18} /> {tr("ChatView341")}
                </button>
                <button
                  type="button"
                  role="menuitem"
                  onClick={() => {
                    setMenuOpen(false);
                    onToggleMute();
                  }}
                >
                  <Icon name={chat.muted ? "bell" : "bell-off"} size={18} />
                  {chat.muted ? tr("ChatView342") : tr("ChatView343")}
                </button>
                <button
                  type="button"
                  role="menuitem"
                  onClick={() => {
                    setMenuOpen(false);
                    if (isChannel) onOpenGroupInfo();
                    else onOpenInfo();
                  }}
                >
                  <Icon name="info" size={18} /> {isChannel ? tr("ChatView344") : tr("ChatView345")}
                </button>
                {isGroup && (
                  <button
                    type="button"
                    role="menuitem"
                    onClick={() => {
                      setMenuOpen(false);
                      onOpenGroupInfo();
                    }}
                  >
                    <Icon name="users" size={18} /> {tr("ChatInfoModal292")}
                  </button>
                )}
                {isGroup && (
                  <button
                    type="button"
                    role="menuitem"
                    onClick={() => {
                      setMenuOpen(false);
                      onStartGroupCall?.();
                    }}
                  >
                    <Icon name="phone" size={18} /> {tr("App25")}
                  </button>
                )}
              </div>
            )}
          </div>
        </div>
      </header>
      {federation?.off && <div className="federation-warning" role="status">{tr('federationPaused')}</div>}

      {search.open && (
        <div className="search-panel">
          <div className="search-bar">
            <input
              autoFocus
              value={search.query}
              onChange={(event) => search.onQuery(event.target.value)}
              placeholder={search.allChats ? tr("ChatView346") : tr("ChatView347")}
            />
            <label className="search-scope">
              <input type="checkbox" checked={search.allChats} onChange={search.onToggleAll} />
              {tr("ChatView348")}
            </label>
            <button
              type="button"
              className="icon"
              onClick={search.onClose}
              aria-label={tr("ChatView349")}
            >
              <Icon name="x" size={18} />
            </button>
          </div>
          {search.query.trim() && (
            <div className="search-results">
              {search.hits.length === 0 && !search.busy && (
                <div className="muted small search-empty">{tr("ChatView350")}</div>
              )}
              {search.hits.map((hit) => (
                <button
                  key={`${hit.chat_id}-${hit.message_id}`}
                  type="button"
                  className="search-hit"
                  onClick={() => search.onJump(hit)}
                >
                  {search.allChats && <span className="search-hit-chat">{hit.chat_title}</span>}
                  <span className="search-hit-time">{formatTime(hit.created_at)}</span>
                  <span className="search-hit-text">{hit.snippet}</span>
                </button>
              ))}
            </div>
          )}
        </div>
      )}

      {groupCallCount > 0 && !groupCallJoined && isGroup && !chat.is_official && (
        <div className="group-call-banner">
          <span className="group-call-banner-icon" aria-hidden="true">
            <Icon name="users" size={16} />
          </span>
          <span className="group-call-banner-text">{groupCallBannerText(groupCallCount)}</span>
          <button type="button" className="group-call-join" onClick={() => onJoinGroupCall?.()}>
            {tr("ChatView351")}
          </button>
        </div>
      )}

      {pinnedMessage && (
        <button
          type="button"
          className="pinned-bar"
          onClick={() => onJumpTo(pinnedMessage.id)}
          title={tr("ChatView352")}
        >
          <span className="pinned-icon">
            <Icon name="pin" size={15} />
          </span>
          <span className="pinned-body">
            <span className="pinned-author">
              {pinnedMessage.is_mine
                ? tr("App26")
                : names.get(pinnedMessage.sender_id) ?? tr("CallOverlay173")}
            </span>
            <span className="pinned-text">{previewOf(pinnedMessage)}</span>
          </span>
          <span
            className="pinned-close"
            role="button"
            title={tr("chatMenu99")}
            onClick={(event) => {
              event.stopPropagation();
              onUnpin();
            }}
          >
            <Icon name="x" size={14} />
          </span>
        </button>
      )}

      {migrationNotice && (
        <div className="migration-notice" role="status">
          <Icon name="shield" size={14} />
          <span>
            {tr("ChatView353")} <strong>{migrationNotice}</strong> {tr("ChatView354")}
          </span>
        </div>
      )}

      <div className="messages-wrap">
        <div className="messages" ref={listRef} onScroll={onScroll}>
          {feedReady && visibleMessages.length === 0 && !secure.view.rows?.length && (
            <div className="messages-empty muted">
              {isChannel
                ? chat.role === "admin"
                  ? tr("ChatView355")
                  : tr("ChatView356")
                : tr("ChatView357")}
            </div>
          )}
          <MemoMessageFeed
            messages={visibleMessages}
            unread={chat.unread}
            media={media}
            uploads={uploads}
            fileTransfers={fileTransfers}
            isGroup={isGroup}
            isChannel={isChannel}
            channelTitle={chat.title}
            commentsEnabled={chat.comments_enabled}
            meId={meId}
            peerReadSeq={chat.peer_read_seq}
            delivery={federation?.states}
            highlightId={highlightId}
            names={names}
            avatars={avatars}
            replyPreviews={replyPreviews}
            onOpenPhoto={feedOpenPhoto}
            onReact={feedReact}
            onJumpTo={feedJumpTo}
            onDownloadDeferred={feedDownloadDeferred}
            onFileAction={feedFileAction}
            onRequestMenu={feedRequestMenu}
            onRequestUpdate={feedRequestUpdate}
            onCancelUpload={feedCancelUpload}
            onResumeUpload={feedResumeUpload}
            onOpenComments={feedOpenComments}
            contentRef={contentRef}
          />
          {secure.view.rows?.map(row => (
            <div key={row.id} style={{ padding: "6px 14px", textAlign: row.mine ? "right" : "left", overflowWrap: "anywhere", whiteSpace: "pre-wrap" }}>
              <small className="muted">
                {row.mine ? tr("App26") : isGroup ? tr("ChatView358", { v0: row.sender.slice(0, 8) }) : tr("ChatView359")} · v3
              </small><br />{row.body}
            </div>
          ))}
        </div>
        {showJump && (
          <button
            className="jump-btn"
            title={tr("ChatView360")}
            onClick={goToTail}
            aria-label={tr("ChatView360")}
          >
            <Icon name="arrow-down" size={20} />
            {chat.unread > 0 && <span className="jump-badge">{chat.unread}</span>}
          </button>
        )}
      </div>

      {chat.request_state === "incoming_request" ? (
        <div className="request-card" role="region" aria-label={tr("ChatView361")}>
          <div className="request-card-text">
            <strong className="request-card-title">{tr("ChatView361")}</strong>
            <span className="muted small">
              {chat.title} {tr("ChatView362")}
            </span>
          </div>
          <div className="request-card-actions">
            <button
              type="button"
              className="primary small-btn"
              disabled={busy}
              onClick={() => void onAcceptRequest()}
            >
              {tr("ToastApp50")}
            </button>
            <button
              type="button"
              className="ghost small-btn"
              disabled={busy}
              onClick={() => void onDeclineRequest(false)}
            >
              {tr("ToastApp51")}
            </button>
            <button
              type="button"
              className="ghost small-btn danger"
              disabled={busy}
              onClick={() => void onDeclineRequest(true)}
            >
              {tr("chatMenu108")}
            </button>
          </div>
        </div>
      ) : secure.protected ? (
        <SecureComposer key={chat.id} controls={secure} home={home} onError={onError} />
      ) : isChannel && chat.role !== "admin" ? (
        <div className="channel-subscribe-bar">
          <button
            type="button"
            className={`channel-subscribe-btn${chat.muted ? " muted" : ""}`}
            onClick={onToggleMute}
          >
            <Icon name={chat.muted ? "bell" : "bell-off"} size={18} />
            {chat.muted ? tr("chatMenu101") : tr("chatMenu102")}
          </button>
        </div>
      ) : (
        <>
        {chat.request_state === "outgoing_request" && (
          <div className="request-pending-hint">
            {tr("ChatView363")}
          </div>
        )}
        <Composer
          key={chat.id}
          allowDrop={chat.request_state !== "outgoing_request"}
          uploadMiB={uploadMiB}
          busy={busy}
          replyTo={replyTo}
          placeholder={isChannel ? tr("ChatView364") : undefined}
          replyAuthor={
            replyTo
              ? replyTo.is_mine
                ? tr("App26")
                : names.get(replyTo.sender_id) ?? tr("CallOverlay173")
              : undefined
          }
          onCancelReply={onCancelReply}
          onSendText={handleSendText}
          onSendMedia={handleSendMedia}
          onTyping={onTyping}
          onError={onError}
          draft={draft}
          draftKey={chat.id}
          onSaveDraft={onSaveDraft}
        />
        </>
      )}

      {eligible && secure.open && <RatchetPanel key={chat.id} controls={secure} />}
      {actionTarget && (
        <MessageActionMenu
          target={actionTarget}
          onClose={closeActionMenu}
          onReact={feedReact}
          onReply={feedReply}
          onEdit={feedEdit}
          onDelete={feedDelete}
          onPin={feedPin}
          onUnpin={feedUnpin}
          onForward={feedForward}
          onExport={feedExport}
          onToggleProtect={feedToggleProtect}
        />
      )}
    </>
  );
}
