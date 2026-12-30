import { t as tr, locale, ru, en } from "./i18n.ts";
import { lazy, Suspense, useCallback, useEffect, useMemo, useRef, useState } from "react";
import { invoke, isTauri, listen } from "./bridge";
import { saveRecoveryKey } from './components/SaveRecoveryKey';
import { playNotificationChime } from "./audio";
import BrandLogo from "./components/BrandLogo";
import Icon from "./components/Icon";
import CallOverlay from "./components/CallOverlay";
import CallStartModal from "./components/CallStartModal";
import { fetchMedia } from "./mediaIpc";
import { MediaLru } from "./mediaLru";
import { groupAlbums, planMedia } from "./mediaAlbum";
import { mediaKindForFile } from "./attach";
import { commentBeforeSeq, HIGHLIGHT_MS } from "./messageJump";
import {
  isDetachedFromTail,
  jumpDetachedFromTail,
  shouldHoldLiveMessage,
} from "./feedTail";
import { stopOrphanedNativeCall } from "./nativeCall";
import ChatView from "./components/ChatView";
import ChannelComments from "./components/ChannelComments";
import { isCommentOf, isFeedMessage, mergeComment } from "./channels";
import type { PendingMedia } from "./components/Composer";

import EditMessageModal from "./components/EditMessageModal";

import ForwardModal from "./components/ForwardModal";
import GroupInfoModal from "./components/GroupInfoModal";
import GroupCallOverlay from "./components/GroupCallOverlay";
import IncomingCallModal from "./components/IncomingCallModal";
import Lightbox, { type LightboxItem } from "./components/Lightbox";
import LoginScreen, { type AuthMode, type InviteCheck } from "./components/LoginScreen";
import NodeConnectScreen from "./components/NodeConnectScreen";
import StartScreen from "./components/StartScreen";
import CreateServerWizard from "./components/CreateServerWizard";
import {
  LOCAL_SERVER_RECHECK_EVENT,
  canRunLocalServer,
  isNetworkConnectionError,
  showStartScreen,
  type StartPath,
} from "./localServer";
import SetupWizard, { type SetupAdminValues } from "./components/SetupWizard";
import { FirstRunPermissions } from "./components/PermissionPanel";

import PinLockOverlay from "./components/PinLockOverlay";
import Sidebar from "./components/Sidebar";
import WindowTitleBar from "./components/WindowTitleBar";
import UpdateModal, { isNewerVersion } from "./components/UpdateModal";
import { DEFAULT_UPDATE_FEED, desktopRelease, parseUpdateManifest, resolveAppUpdate } from "./updateFeed";
import { LegalAcceptanceBanner } from "./components/LegalDocuments";
import { acceptedAll, type LegalChecks } from "./legalText";
import { ErrorBanner } from "./components/ErrorBanner";
import { errorMessage } from "./errorText";
import { diag } from "./diagnostics";
import { createEventQueue, type EventQueue } from "./eventQueue";
import {
  CHAT_SWITCH_DEBOUNCE_MS,
  createDebouncer,
  createSwitchGuard,
  createSwitchQueue,
  type Debouncer,
  type SwitchGuard,
  type SwitchQueue,
} from "./chatSwitch";
import {
  detectFilePlatform,
  inlineTransfer,
  runDeferredDownload,
  platformSecondAction,
  resolveFileTransfer,
  type FileAction,
  type FileTransferView,
} from "./fileTransferState";
import { mergePeerPresenceState } from "./presence";
import type { ChatMenuActionId } from "./chatMenu";
import { fileToBase64 } from "./format";

import { prepareAvatar } from "./avatar";
import { callBlockedReason, isGroupCallEligible } from "./groupCall";
import { shouldRecordCallHistory } from "./callHistory";
import { chatSupportsGroupCall, useGroupCall } from "./hooks/useGroupCall";
import { useCall } from "./hooks/useCall";
import {
  dismissDesktopToastsForChat,
  isDesktopWindowActive,
  isNativeAndroid,
  showDesktopToast,
  showMessageNotification,
} from "./native";
import type {
  AvatarUploadResponse,
  BlockedUserDto,
  CallDto,
  CallHistory,
  CallKind,
  ChatE2eInfo,
  ChatMemberRole,
  ChatView as Chat,
  ConnectionState,
  DirectorySearchResult,
  EngineEvent,
  FederatedUserInfo,
  FileDownloadState,
  GroupInviteDto,
  LoadedMedia,
  LoginResult,
  MessageLocation,
  MessageView,
  ProfileInfo,
  ReactionDto,
  RecoveryResultUi,
  ReleaseInfo,
  SearchHit,
  ServerInfoResponse,
  SetupClaimOutcome,
  StorageStats,
  Theme,
  UploadState,
  UserDto,
} from "./types";
import {
  claimProblem,
  addNodeHistoryEntry,
  fetchNodeInfo,
  inviteNodeAddress,
  savePinnedNode,
  loadPinnedNode,
  localStoragePinStorage,
  migratePinnedNodeToHistory,
  parseSetupLink,
  pinnedFromInfo,
  type NodeInfo,
  type PinnedNode,
  type SetupLink,
} from "./nodeSetup";

// Screens that are opened rarely are split into their own chunks: the startup
// bundle stays small and the WebView parses less code on a cold-tray wake.
// Lightbox/CallOverlay stay eager — they must open on the same frame as a tap.
const SettingsScreen = lazy(() => import("./components/SettingsScreen"));
const ChatInfoModal = lazy(() => import("./components/ChatInfoModal"));
const CreateGroupModal = lazy(() => import("./components/CreateGroupModal"));
const ForgotPasswordModal = lazy(() => import("./components/ForgotPasswordModal"));

type Screen = "chats" | "settings";

/** Avatar bytes for corner cards; content-addressed so no invalidation needed. */
const toastAvatarCache = new Map<string, string | null>();

async function chatAvatarDataUrl(chat: Chat | undefined): Promise<string | null> {
  const avatarId = chat?.avatar_id;
  const hash = chat?.avatar_hash;
  if (!avatarId || !hash) return null;
  const key = `${avatarId}:${hash}`;
  if (toastAvatarCache.has(key)) return toastAvatarCache.get(key) ?? null;
  try {
    const url = await invoke<string>("avatar_data", { avatarId, hash });
    toastAvatarCache.set(key, url || null);
    return url || null;
  } catch {
    toastAvatarCache.set(key, null);
    return null;
  }
}

/** Text for a card preview, including compact labels for media. */
function toastPreviewText(message: MessageView): string {
  if (message.kind === "call") return tr("App1");
  const text = (message.body ?? "").trim();
  if (text) return text;
  switch (message.media_kind) {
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
    case "file":
      return tr("App7");
    default:
      return tr("App8");
  }
}

function upsert(list: MessageView[], message: MessageView): MessageView[] {
  const index = list.findIndex((item) => item.id === message.id);
  const next =
    index >= 0 ? list.map((item) => (item.id === message.id ? message : item)) : [...list, message];
  next.sort((a, b) => a.created_at - b.created_at || a.seq - b.seq);
  return next;
}

function searchDirectory(query: string) {
  return invoke<DirectorySearchResult[]>('directory_search', { query });
}

export default function App() {
  useEffect(() => {
    // A missed drop must never navigate the WebView away from the app.
    function preventNavigation(event: DragEvent) {
      if (event.dataTransfer?.types.includes("Files")) event.preventDefault();
    }
    window.addEventListener("dragover", preventNavigation);
    window.addEventListener("drop", preventNavigation);
    return () => {
      window.removeEventListener("dragover", preventNavigation);
      window.removeEventListener("drop", preventNavigation);
    };
  }, []);
  const [info, setInfo] = useState<ProfileInfo | null>(null);
  const [me, setMe] = useState<UserDto | null>(null);
  const [rawChats, setChats] = useState<Chat[]>([]);
  const language = locale();
  const chats = useMemo(() => rawChats.map(chat => {
    if (chat.kind === 'saved') return { ...chat, title: tr('Sidebar1338') };
    if (!chat.is_official) return chat;
    const defaults = [ru, en];
    return {
      ...chat,
      title: defaults.some(d => chat.title === d.nodeSetup1691) ? tr('nodeSetup1691') : chat.title,
      description: defaults.some(d => chat.description === d.officialDescription) ? tr('officialDescription') : chat.description,
    };
  }), [rawChats, language]);
  const [activeId, setActiveId] = useState<string | null>(null);
  const [messages, setMessages] = useState<MessageView[]>([]);
  const [media, setMedia] = useState<Record<string, LoadedMedia>>({});
  const [stats, setStats] = useState<StorageStats | null>(null);
  const [limits, setLimits] = useState<number[]>([]);
  const [screen, setScreen] = useState<Screen>("chats");
  const [showUpdates, setShowUpdates] = useState(false);
  const settingsBack = useRef<(() => void) | null>(null);
  const [connectionState, setConnectionState] = useState<ConnectionState>("disconnected");
  const online = connectionState === "connected";
  const [home, setHome] = useState(false);
  useEffect(() => {
    let cancelled = false;
    setHome(false);
    if (online) void invoke<string>("connection_route").then(route => {
      if (!cancelled) setHome(route === "lan_fallback");
    }).catch(() => undefined);
    return () => { cancelled = true; };
  }, [online]);
  const [error, setErrorState] = useState<string | null>(null);
  const [errorRevision, setErrorRevision] = useState(0);
  const [uploads, setUploads] = useState<Record<string, UploadState>>({});
  // Live saves of attachments into the device download folder. Progress
  // events replace this record; the `ready` row lands in the message itself.
  const [fileDownloads, setFileDownloads] = useState<Record<string, FileDownloadState>>({});
  const downloadingRef = useRef(new Set<string>());
  const cancelledDownloadsRef = useRef(new Set<string>());
  const fileViewsRef = useRef(new Map<string, FileTransferView>());
  // Every new error restarts the banner's auto-hide countdown, even when the
  // text repeats.
  const setError = useCallback((value: string | null) => {
    if (value) value = errorMessage(value);
    setErrorState(value);
    if (value) {
      setErrorRevision((n) => n + 1);
      diag.warn("ui", "error shown", { message: value });
    }
  }, []);
  const [warning, setWarning] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [loginName, setLoginName] = useState("");
  const [loginPassword, setLoginPassword] = useState("");
  const [confirmPassword, setConfirmPassword] = useState("");
  const [displayName, setDisplayName] = useState("");
  const nativeShell = isTauri() || isNativeAndroid();
  const [inviteCode, setInviteCode] = useState("");
  const [inviteCheck, setInviteCheck] = useState<InviteCheck>({ state: "idle" });
  const [authMode, setAuthMode] = useState<AuthMode>("login");
  const [checks, setChecks] = useState<LegalChecks>({});
  const [legalBannerDismissed, setLegalBannerDismissed] = useState(false);
  const [twoFactorChallenge, setTwoFactorChallenge] = useState<string | null>(null);
  const [twoFactorCode, setTwoFactorCode] = useState("");
  const [forgotOpen, setForgotOpen] = useState(false);
  const forgotOpenRef = useRef(false);
  forgotOpenRef.current = forgotOpen;
  const [serverInfo, setServerInfo] = useState<ServerInfoResponse | null>(null);
  const [pinnedNode, setPinnedNode] = useState<PinnedNode | null>(() => {
    const storage = localStoragePinStorage();
    const saved = loadPinnedNode(storage);
    migratePinnedNodeToHistory(storage, saved);
    return saved;
  });
  const legalAccepted = acceptedAll(pinnedNode?.legal, checks);
  useEffect(() => setChecks({}), [authMode, pinnedNode?.url, pinnedNode?.legal?.version]);
  const [nodeConnectOpen, setNodeConnectOpen] = useState(false);
  const [nodeConnectKey, setNodeConnectKey] = useState(0);
  const [nodeConnectNote, setNodeConnectNote] = useState<string | null>(null);
  // Address the picker starts with when a flow already knows it (VPS address
  // from the create-server wizard); a pinned node is the fallback.
  const [nodeConnectSeed, setNodeConnectSeed] = useState<string | null>(null);
  // «Меня пригласили» explains where the invite code will be asked for.
  const [nodeConnectIntro, setNodeConnectIntro] = useState<string | null>(null);
  const [createServerOpen, setCreateServerOpen] = useState(false);
  const [migrationNotice, setMigrationNotice] = useState<{
    chatId: string;
    newNodeName: string;
  } | null>(null);
  const [setupLink, setSetupLink] = useState<SetupLink | null>(null);
  const [setupWizard, setSetupWizard] = useState<{
    url: string;
    info: NodeInfo;
    token: string;
  } | null>(null);
  const [setupBusy, setSetupBusy] = useState(false);
  const [setupError, setSetupError] = useState<string | null>(null);
  const [e2eInfo, setE2eInfo] = useState<ChatE2eInfo | null>(null);
  const [groupOpen, setGroupOpen] = useState(false);
  const [composeSignal, setComposeSignal] = useState(0);
  const [invites, setInvites] = useState<GroupInviteDto[]>([]);
  const [inviteRevision, setInviteRevision] = useState(0);
  const [groupInfoOpen, setGroupInfoOpen] = useState(false);
  const [chatInfoOpen, setChatInfoOpen] = useState(false);
  const [lightbox, setLightbox] = useState<LightboxItem | null>(null);
  const [theme, setTheme] = useState<Theme>("dark");
  const [notifySound, setNotifySound] = useState(true);
  // Desktop previews the message text by default; Android stays blind unless
  // the user explicitly opts in.
  const [notifyShowText, setNotifyShowText] = useState(() => !isNativeAndroid());
  const [desktopToastEnabled, setDesktopToastEnabled] = useState(() => !isNativeAndroid());
  const [callStartOpen, setCallStartOpen] = useState(false);
  const [callStartKind, setCallStartKind] = useState<CallKind>("audio");
  const [forwardTarget, setForwardTarget] = useState<MessageView | null>(null);
  const [blockedIds, setBlockedIds] = useState<string[]>([]);
  const [pinLocked, setPinLocked] = useState(false);
  const [updateRelease, setUpdateRelease] = useState<ReleaseInfo | null>(null);
  const inviteRequired = !serverInfo?.bootstrap_open && (pinnedNode?.policies
    ? pinnedNode.policies.registration_mode !== "open"
    : Boolean(serverInfo?.invite_required));

  const [replyTo, setReplyTo] = useState<MessageView | null>(null);
  const [editTarget, setEditTarget] = useState<MessageView | null>(null);
  const [highlightId, setHighlightId] = useState<string | null>(null);
  // A channel comment opened from a search hit: the thread has to scroll to it.
  const [commentsHighlightId, setCommentsHighlightId] = useState<string | null>(null);
  const [typingByChat, setTypingByChat] = useState<Record<string, string>>({});

  const [searchOpen, setSearchOpen] = useState(false);
  const [searchQuery, setSearchQuery] = useState("");
  const [searchAllChats, setSearchAllChats] = useState(false);
  const [searchHits, setSearchHits] = useState<SearchHit[]>([]);
  const [searchBusy, setSearchBusy] = useState(false);

  // Channel comment thread opened from a feed post. Comments are fetched per
  // post and never mixed into the channel timeline.
  const [commentsTarget, setCommentsTarget] = useState<MessageView | null>(null);
  const [comments, setComments] = useState<MessageView[]>([]);
  const [commentsLoading, setCommentsLoading] = useState(false);
  const [commentsLoadingMore, setCommentsLoadingMore] = useState(false);
  const [commentsHasMore, setCommentsHasMore] = useState(false);

  const callCtl = useCall(
    me,
    notifySound,
    (message) => setWarning(message),
    (ended, initiatedHere) => endedHandlerRef.current(ended, initiatedHere),
  );

  // Group calls are a separate SFU session; the header and the banner drive it.
  const groupCallCtl = useGroupCall(me?.id ?? null, notifySound);
  const groupCallRef = useRef(groupCallCtl);
  groupCallRef.current = groupCallCtl;

  const activeRef = useRef<string | null>(null);
  const meRef = useRef<UserDto | null>(null);
  const notifyRef = useRef(true);
  const notifyTextRef = useRef(false);
  const desktopToastRef = useRef(true);
  const screenRef = useRef<Screen>("chats");
  const callHistorySentRef = useRef<Set<string>>(new Set());
  const connectionRequestIdRef = useRef(0);
  const endedHandlerRef = useRef<(call: CallDto, initiatedHere: boolean) => void>(() => {});
  const handleEventRef = useRef<(event: EngineEvent) => void>(() => {});
  // One frame per burst: catch-up can push hundreds of engine events, and each
  // IPC callback used to be its own React commit.
  const eventQueueRef = useRef<EventQueue<EngineEvent> | null>(null);
  if (!eventQueueRef.current) {
    eventQueueRef.current = createEventQueue<EngineEvent>(
      (event) => handleEventRef.current(event),
      { coalesce: ["chats", "storage"] },
    );
  }
  const callCtlRef = useRef(callCtl);
  const openChatRef = useRef<(chatId: string) => void>(() => {});
  const pendingNotificationChatRef = useRef<string | null>(null);
  const pendingCallActionRef = useRef<{ action: string; callId: string } | null>(null);
  const mediaRef = useRef<Record<string, LoadedMedia>>({});
  // Latest-wins token: a slow `open_chat` reply may only touch the feed while
  // its generation is still the newest one.
  const switchGuardRef = useRef<SwitchGuard | null>(null);
  if (!switchGuardRef.current) switchGuardRef.current = createSwitchGuard();
  // Coalesces heavy secondary reloads (catch-up, deferred media, file states)
  // so five quick clicks cost one `open_chat`, not five.
  const chatReloadDebouncerRef = useRef<Debouncer<{ chatId: string; token: number }> | null>(
    null,
  );
  if (!chatReloadDebouncerRef.current) {
    chatReloadDebouncerRef.current = createDebouncer<{ chatId: string; token: number }>(
      CHAT_SWITCH_DEBOUNCE_MS,
    );
  }
  // Bounded media loader. A chat switch cancels the previous chat's queue, so
  // intermediate chats never start a decryption storm.
  const mediaQueueItemsRef = useRef(new Map<string, MessageView>());
  const mediaQueueRef = useRef<SwitchQueue | null>(null);
  if (!mediaQueueRef.current) {
    mediaQueueRef.current = createSwitchQueue<LoadedMedia>({
      limit: 4,
      load: async (id) => {
        const message = mediaQueueItemsRef.current.get(id);
        if (!message) return { status: "missing" };
        try {
          const entry = await fetchMedia(message);
          // A tile can finish downloading while its preview is still being read.
          const latest = mediaQueueItemsRef.current.get(id);
          if (message.media_state !== "local" && latest?.media_state === "local" && entry.status !== "local") {
            if (entry.url) URL.revokeObjectURL(entry.url);
            return await fetchMedia(latest);
          }
          return entry;
        } catch {
          return { status: "missing" };
        } finally {
          mediaQueueItemsRef.current.delete(id);
        }
      },
      onBatch: (loaded) => {
        const lru = mediaLruRef.current;
        if (!lru) return;
        let added = false;
        for (const [id, entry] of Object.entries(loaded)) {
          lru.set(id, entry);
          added = true;
        }
        if (!added) return;
        mediaRef.current = lru.snapshot();
        setMedia(mediaRef.current);
      },
    });
  }
  // Bounded cache of decrypted blobs, so returning to a chat does not re-read
  // and re-decode every photo. Entries visible right now are pinned.
  const mediaLruRef = useRef<MediaLru | null>(null);
  if (!mediaLruRef.current) {
    mediaLruRef.current = new MediaLru({
      dispose: (entry) => {
        if (entry.url) URL.revokeObjectURL(entry.url);
      },
    });
  }
  const chatsRef = useRef<Chat[]>([]);
  const pendingAttachment = useRef<{ chatId: string; item: PendingMedia; messageId?: string } | null>(null);
  const messagesRef = useRef<MessageView[]>([]);
  // The feed on screen holds a jump/history slice rather than the chat tail.
  // While true the “down” button reloads the newest page (scrolling inside the
  // slice would only reach its own bottom) and live rows are held back so the
  // unfetched gap never becomes an invisible splice. The ref mirrors the state
  // so the engine-event callback always reads the current value.
  const [feedDetached, setFeedDetached] = useState(false);
  const feedDetachedRef = useRef(false);
  const markFeedDetached = useCallback((value: boolean) => {
    feedDetachedRef.current = value;
    setFeedDetached(value);
  }, []);
  const e2eInfoRef = useRef<ChatE2eInfo | null>(null);
  const commentsTargetRef = useRef<MessageView | null>(null);
  // Monotonic token so a slow “jump to message” cannot steal the view from a
  // newer jump or from a chat the user opened by hand.
  const jumpTokenRef = useRef(0);
  const typingTimersRef = useRef<Record<string, number>>({});
  const typingSentRef = useRef(0);
  const typingResetRef = useRef<number | null>(null);

  activeRef.current = activeId;
  meRef.current = me;
  notifyRef.current = notifySound;
  notifyTextRef.current = notifyShowText;
  desktopToastRef.current = desktopToastEnabled;
  screenRef.current = screen;
  chatsRef.current = chats;
  messagesRef.current = messages;
  e2eInfoRef.current = e2eInfo;
  commentsTargetRef.current = commentsTarget;
  callCtlRef.current = callCtl;

  const markChannelViews = useCallback((chatId: string, messageIds: string[]) => {
    void invoke("mark_channel_views", { chatId, messageIds }).catch(() => undefined);
  }, []);

  const refreshChats = useCallback(async () => {
    try {
      setChats(await invoke<Chat[]>("list_chats"));
    } catch {
      /* server may be offline; keep the cached list */
    }
  }, []);

  const refreshInvites = useCallback(async () => {
    try {
      setInvites(await invoke<GroupInviteDto[]>("list_group_invites"));
    } catch {
      /* offline: keep the cached banners */
    }
  }, []);

  const cancelMediaQueue = useCallback(() => {
    mediaQueueRef.current?.cancel();
    mediaQueueItemsRef.current.clear();
  }, []);

  const loadMediaFor = useCallback(
    (list: MessageView[]) => {
      const lru = mediaLruRef.current;
      const queue = mediaQueueRef.current;
      if (!lru || !queue) return;
      const pending: MessageView[] = [];
      for (const message of list) {
        if (message.kind !== "media" || message.media_kind === "file") continue;
        // Stage 2D: photos also load when the original is missing — the queue
        // then resolves their encrypted preview thumbnail.
        if (message.media_kind !== "photo" && message.media_state !== "local") continue;
        if (mediaQueueItemsRef.current.has(message.id)) {
          if (message.media_state === "local") mediaQueueItemsRef.current.set(message.id, message);
          continue;
        }
        if (message.media_state === "local") {
          // A thumbnail placeholder must not shadow the original that just
          // landed in the cache.
          const existing = lru.peek(message.id);
          if (message.album_id && existing?.status === "local" && existing.url) continue;
          if (existing?.preview) lru.delete(message.id);
        } else if (lru.has(message.id)) {
          continue;
        }
        pending.push(message);
      }
      if (pending.length === 0) return;
      for (const message of pending) mediaQueueItemsRef.current.set(message.id, message);
      // The feed is pinned to the bottom, so the newest rows are the ones on
      // screen: decrypt those first and let the older context follow.
      const ids = pending.map((message) => message.id);
      queue.enqueue(ids, [...ids].reverse());
    },
    [],
  );

  const refreshStorage = useCallback(async () => {
    try {
      setStats(await invoke<StorageStats>("storage_stats"));
    } catch {
      /* ignore */
    }
  }, []);

  const reloadChat = useCallback(
    async (chatId: string, token?: number) => {
      const list = await invoke<MessageView[]>("open_chat", { chatId });
      // A reply from an older generation (or for a chat the user already left)
      // must never replace the feed that is on screen now.
      if (token !== undefined && !switchGuardRef.current?.isCurrent(token)) return list;
      if (activeRef.current !== null && activeRef.current !== chatId) return list;
      setMessages(list);
      // This read always starts at the newest page, so the feed now ends at the
      // chat tail. Dropping the flag here keeps a background refresh that
      // replaced a jump slice (catch-up, media stored) from looking detached.
      markFeedDetached(false);
      loadMediaFor(list);
      return list;
    },
    [loadMediaFor, markFeedDetached],
  );

  /** Explicit “back to the tail”: drop the stale slice, then read the newest
   * page. Unlike a normal reload this also clears the jump highlight, because
   * the user has already decided to leave the target. */
  const reloadTail = useCallback(
    async (chatId: string): Promise<MessageView[]> => {
      // A newer jump/switch while this read is in flight must keep its window;
      // the guard makes the reply (and the flag reset) a no-op in that case.
      const token = switchGuardRef.current?.current() ?? 0;
      const list = await reloadChat(chatId, token);
      if (!switchGuardRef.current?.isCurrent(token)) return list;
      if (activeRef.current !== chatId) return list;
      setHighlightId(null);
      return list;
    },
    [reloadChat],
  );

  /**
   * Re-read the open chat after catch-up/deferred media, but only once the burst
   * has settled. `chat_history_updated` arrives for every touched chat during a
   * sync, and each used to trigger its own decrypt of the whole window.
   */
  const reloadActiveChatSoon = useCallback(() => {
    const chatId = activeRef.current;
    if (!chatId) return;
    const token = switchGuardRef.current?.current() ?? 0;
    chatReloadDebouncerRef.current?.schedule("active", { chatId, token }, ({ chatId: id, token: gen }) => {
      if (!switchGuardRef.current?.isCurrent(gen)) return;
      if (activeRef.current !== id) return;
      void reloadChat(id, gen).catch(() => undefined);
    });
  }, [reloadChat]);

  // Attachments are saved by Rust; the card only needs to know which platform
  // it is on so the second button says “Открыть папку”, “Поделиться” or
  // “Сохранить”. The answer never changes during a session.
  const filePlatform = useMemo(
    () =>
      detectFilePlatform({
        isTauri: isTauri(),
        userAgent: typeof navigator === "undefined" ? "" : navigator.userAgent,
      }),
    [],
  );

  // One view per file message, reused while nothing about it changed so the
  // memoised feed does not redraw every attachment on each progress tick.
  const fileTransfers = useMemo(() => {
    const views: Record<string, FileTransferView> = {};
    const cache = fileViewsRef.current;
    const seen = new Set<string>();
    const feed = commentsTarget ? [...messages, ...comments] : messages;
    for (const message of feed) {
      if (message.kind !== "media") continue;
      if (message.media_kind !== "file") {
        const download = fileDownloads[message.id];
        const view = download && inlineTransfer(download);
        if (view) views[message.id] = view;
        continue;
      }
      if (seen.has(message.id)) continue;
      seen.add(message.id);
      const view = resolveFileTransfer(
        {
          mediaState: message.media_state,
          fileDownloaded: message.file_downloaded,
          fileSavedName: message.file_saved_name,
          mediaSize: message.media_size,
          upload: uploads[message.id] ?? null,
          download: fileDownloads[message.id] ?? null,
        },
        filePlatform,
      );
      const previous = cache.get(message.id);
      const same =
        previous !== undefined &&
        previous.phase === view.phase &&
        previous.percent === view.percent &&
        previous.received === view.received &&
        previous.total === view.total &&
        previous.status === view.status &&
        previous.savedName === view.savedName &&
        (previous.error ?? null) === (view.error ?? null);
      views[message.id] = same ? previous : view;
      cache.set(message.id, views[message.id]);
    }
    for (const id of Array.from(cache.keys())) {
      if (!seen.has(id)) cache.delete(id);
    }
    return views;
  }, [messages, comments, commentsTarget, fileDownloads, uploads, filePlatform]);

  // Persist a finished call as an E2E `kind = "call"` message. Only metadata is
  // recorded; the server never sees the call JSON. Both accounts and every tab
  // of each account see the room end, so the gate keeps it to one card: only
  // the initiator's originating window writes it (N1 QA follow-up).
  const recordCallHistory = useCallback(
    async (ended: CallDto, initiatedHere: boolean) => {
      const meId = meRef.current?.id;
      if (!meId) return;
      const gate = { startedCallId: initiatedHere ? ended.call_id : null, sent: callHistorySentRef.current };
      if (!shouldRecordCallHistory(ended, meId, gate)) return;
      callHistorySentRef.current.add(ended.call_id);
      const mine = ended.participants.find((p) => p.user_id === meId);
      const joined = ended.participants.filter(
        (p) => p.state === "joined" || p.state === "left",
      ).length;
      const durationSecs =
        joined > 0 ? Math.max(0, Math.round((Date.now() - ended.started_at) / 1000)) : 0;
      let outcome: string;
      if (joined === 0) {
        outcome = ended.initiator_id === meId ? "cancelled" : "missed";
      } else if (mine?.state === "declined") {
        outcome = "declined";
      } else {
        outcome = "completed";
      }
      const history: CallHistory = {
        call_kind: ended.kind,
        outcome,
        duration_secs: durationSecs,
        initiator_id: ended.initiator_id,
        participant_count: ended.participants.length,
      };
      try {
        await invoke("send_call_history", {
          chatId: ended.chat_id,
          payload: JSON.stringify(history),
          callId: ended.call_id,
        });
        if (ended.chat_id === activeRef.current) await reloadChat(ended.chat_id);
        await refreshChats();
      } catch {
        /* call history is best-effort */
      }
    },
    [reloadChat, refreshChats],
  );
  endedHandlerRef.current = recordCallHistory;

  const closeChat = useCallback(() => {
    // Any in-flight jump belongs to the chat being closed, and a pending reload
    // of the closed chat must not resurrect its feed.
    jumpTokenRef.current += 1;
    switchGuardRef.current?.begin();
    chatReloadDebouncerRef.current?.cancelAll();
    cancelMediaQueue();
    setActiveId(null);
    setMessages([]);
    markFeedDetached(false);
    setE2eInfo(null);
    setGroupInfoOpen(false);
    setChatInfoOpen(false);
    setLightbox(null);
    setReplyTo(null);
    setEditTarget(null);
    setSearchOpen(false);
    setSearchQuery("");
    setSearchHits([]);
    setHighlightId(null);
    commentsTargetRef.current = null;
    setCommentsTarget(null);
    setComments([]);
    void invoke("leave_chat");
    void refreshChats();
  }, [markFeedDetached, refreshChats]);

  const openChat = useCallback(
    async (chatId: string) => {
      // A pending “jump to message” must not steal the view after the user
      // opened another chat by hand; a new generation stops the background
      // relay pass of the previous chat and invalidates its late replies.
      jumpTokenRef.current += 1;
      const token = switchGuardRef.current?.begin() ?? 0;
      activeRef.current = chatId;
      chatReloadDebouncerRef.current?.cancel("active");
      cancelMediaQueue();
      setActiveId(chatId);
      // The user is looking at this chat now; its corner card is obsolete.
      dismissDesktopToastsForChat(chatId);
      setScreen("chats");
      setGroupInfoOpen(false);
      setChatInfoOpen(false);
      setLightbox(null);
      setReplyTo(null);
      setEditTarget(null);
      setSearchOpen(false);
      setSearchQuery("");
      setSearchHits([]);
      setHighlightId(null);
      markFeedDetached(false);
      setCommentsHighlightId(null);
      commentsTargetRef.current = null;
      setCommentsTarget(null);
      setComments([]);
      // A room may already be running: the banner above the feed needs its
      // participant count before the first `group_call_participants` frame.
      // Direct chats cannot host a group call, so never ask the server for it.
      const opened = chatsRef.current.find((chat) => chat.id === chatId);
      if (opened && isGroupCallEligible(opened)) {
        void groupCallRef.current.refresh(chatId);
      } else {
        groupCallRef.current.clearChat(chatId);
      }
      try {
        await reloadChat(chatId, token);
        if (!switchGuardRef.current?.isCurrent(token)) return;
        try {
          const info = await invoke<ChatE2eInfo>("chat_e2e_info", { chatId });
          if (!switchGuardRef.current?.isCurrent(token)) return;
          setE2eInfo(info);
        } catch {
          if (switchGuardRef.current?.isCurrent(token)) setE2eInfo(null);
        }
        if (switchGuardRef.current?.isCurrent(token)) await refreshChats();
      } catch (err) {
        if (switchGuardRef.current?.isCurrent(token)) setError(errorMessage(err));
      }
    },
    [cancelMediaQueue, markFeedDetached, refreshChats, reloadChat],
  );
  /**
   * Prepend one page of local history above the first visible bubble. Reads
   * SQLite only: catch-up already stored those rows, so scrolling up never
   * waits for the network and never re-decrypts the whole chat.
   *
   * Returns the number of rows that were added; `0` means the local history is
   * exhausted, `-1` means this page became stale (chat switch or jump) and the
   * caller may retry later instead of latching “no more history”.
   */
  const loadOlderMessages = useCallback(
    async (chatId: string, beforeId: string): Promise<number> => {
      const token = switchGuardRef.current?.current() ?? 0;
      const older = await invoke<MessageView[]>("older_messages", {
        chatId,
        beforeId,
      });
      if (!switchGuardRef.current?.isCurrent(token)) return -1;
      if (activeRef.current !== chatId) return -1;
      if (older.length === 0) return 0;
      const current = messagesRef.current;
      if (current.length === 0 || current[0].chat_id !== chatId) return -1;
      // The anchor moved while the page was loading: the feed already changed,
      // so prepending would create a gap.
      if (current[0].id !== beforeId) return -1;
      const known = new Set(current.map((message) => message.id));
      const page = older.filter((message) => !known.has(message.id));
      if (page.length === 0) return 0;
      setMessages([...page, ...current]);
      loadMediaFor(older);
      return page.length;
    },
    [loadMediaFor],
  );
  openChatRef.current = (chatId: string) => void openChat(chatId);

  // Corner cards on desktop, system notifications elsewhere. Kept in a ref-free
  // callback so `handleEvent` can stay stable.
  const showIncomingToast = useCallback((chat: Chat | undefined, message: MessageView) => {
    const previewOn = notifyTextRef.current;
    const title = chat?.title ?? tr("App9");
    if (!isNativeAndroid() && desktopToastRef.current) {
      const body = previewOn ? toastPreviewText(message) : tr("App8");
      void chatAvatarDataUrl(chat).then((avatarDataUrl) => {
        showDesktopToast({
          id: `msg-${message.id}`,
          chatId: message.chat_id,
          title,
          body,
          avatarDataUrl,
          kind: "message",
        });
      });
      return;
    }
    const bodyText = message.body ?? "";
    const showText = previewOn && bodyText.length > 0;
    const notifyTitle = showText || message.kind === "call" ? title : tr("App9");
    const preview =
      message.kind === "call"
        ? tr("App1")
        : showText
          ? bodyText.slice(0, 140)
          : tr("App10", { v0: title });
    showMessageNotification(message.chat_id, notifyTitle, preview);
  }, []);

  const handleEvent = useCallback(
    (event: EngineEvent) => {
      switch (event.type) {
        case "auth":
          // Password recovery shows its result (including the strict-mode
          // warning) before the authenticated screens replace the modal.
          if (!forgotOpenRef.current) setMe(event.data.user);
          void refreshBlocked();
          void refreshInvites();
          break;
        case "session_revoked": {
          const passwordChanged = event.data.reason === "password_changed";
          void invoke("logout").catch(() => undefined);
          resetSessionUi();
          setError(
            passwordChanged
              ? tr("App11")
              : tr("App12"),
          );
          break;
        }
        case "chats":
          setChats(event.data);
          break;
        case "storage":
          setStats(event.data);
          break;
        case "connection":
          connectionRequestIdRef.current += 1;
          if (event.data.online) setConnectionState("connected");
          else {
            const requestId = connectionRequestIdRef.current;
            setConnectionState("connecting");
            void invoke<ConnectionState>("connection_state")
              .then((state) => {
                if (connectionRequestIdRef.current === requestId) setConnectionState(state);
              })
              .catch(() => undefined);
          }
          diag.info("ws", event.data.online ? "online" : "offline");
          break;
        case "log":
          diag.info("engine", event.data.message);
          break;
        case "warning":
          setWarning(errorMessage(event.data.message));
          break;
        case "integrity_error":
          setError(tr("App13", { v0: event.data.message }));
          break;
        case "peer_key_changed":
          setWarning(
            tr("App14", { v0: event.data.username }),
          );
          break;
        case "message": {
          const message = event.data;
          // Comments live in their own thread: they never enter the channel
          // feed, raise unread, ring or show a notification card.
          if (!isFeedMessage(message)) {
            const target = commentsTargetRef.current;
            if (target && message.chat_id === target.chat_id && isCommentOf(message, target.id)) {
              setComments((current) => mergeComment(current, message));
              if (message.media_state === "local" || message.album_id) void loadMediaFor([message]);
            }
            return;
          }
          const isActive = message.chat_id === activeRef.current;
          const chat = chatsRef.current.find((item) => item.id === message.chat_id);
          const muted = chat?.muted ?? false;
          const fromOther = message.sender_id !== meRef.current?.id;
          const focusedVisible =
            typeof document === "undefined" ||
            (document.visibilityState === "visible" && document.hasFocus());
          const toastEnabled = !isNativeAndroid() && desktopToastRef.current;
          // A card appears when the window is hidden to the tray / minimized or
          // the user is looking at another chat/settings. On Windows the native
          // visibility is authoritative, so ask Rust instead of `document`.
          if (!muted && fromOther) {
            if (toastEnabled) {
              void isDesktopWindowActive().then((active) => {
                const viewingThisChat =
                  active && isActive && screenRef.current === "chats";
                if (!viewingThisChat) showIncomingToast(chat, message);
              });
            } else if (!focusedVisible) {
              showIncomingToast(chat, message);
            }
          }
          if (!isActive) {
            if (!muted && notifyRef.current && fromOther) {
              playNotificationChime();
            }
            // The engine always follows `Message` with a fresh `Chats`
            // snapshot, so a second `list_chats` round-trip here only doubled
            // the work for every incoming message in an inactive chat.
            return;
          }
          if (shouldHoldLiveMessage(messagesRef.current, message.seq, feedDetachedRef.current)) {
            // The feed is a jump slice, not the tail: appending this row would
            // hide the unread history between the slice and the newest message.
            // Keep the slice intact and let the chat snapshot move the badge;
            // an own message means the user is done reading history, so it is
            // the one case that loads the real tail immediately.
            if (!fromOther) void reloadTail(message.chat_id).catch(() => undefined);
            break;
          }
          setMessages((current) => upsert(current, message));
          if (message.media_state === "local" || message.album_id) void loadMediaFor([message]);
          if (message.sender_id !== meRef.current?.id) {
            // The chat is on screen: advance the shared read position.
            void invoke("mark_chat_read", { chatId: message.chat_id }).catch(() => undefined);
          }
          break;
        }
        case "message_deleted": {
          const { chat_id, message_id } = event.data;
          if (chat_id === activeRef.current) {
            setMessages((current) => current.filter((item) => item.id !== message_id));
          }
          if (commentsTargetRef.current?.chat_id === chat_id) {
            setComments((current) => current.filter((item) => item.id !== message_id));
          }
          void refreshChats();
          void refreshStorage();
          break;
        }
        case "presence": {
          // Presence is one of the hottest frames in an active chat. The event
          // carries everything the chat row needs, so merge it in place instead
          // of re-reading the whole chat list on every keystroke a peer types.
          const { user_id, online: presenceOnline, last_seen_at, presence_status } = event.data;
          setChats((current) => {
            let changed = false;
            const next = current.map((chat) => {
              if (!chat.peer_id || chat.peer_id !== user_id) return chat;
              const merged = mergePeerPresenceState(
                {
                  online: chat.peer_online,
                  status: chat.peer_presence_status,
                  lastSeenAt: chat.peer_last_seen_at,
                },
                presenceOnline,
                last_seen_at,
                presence_status,
              );
              if (
                merged.online === chat.peer_online &&
                merged.status === chat.peer_presence_status &&
                merged.lastSeenAt === chat.peer_last_seen_at
              ) {
                return chat;
              }
              changed = true;
              return {
                ...chat,
                peer_online: merged.online,
                peer_presence_status: merged.status,
                peer_last_seen_at: merged.lastSeenAt,
              };
            });
            return changed ? next : current;
          });
          break;
        }
        case "typing": {
          const { chat_id, user_id, is_typing } = event.data;
          const existing = typingTimersRef.current[chat_id];
          if (existing) {
            window.clearTimeout(existing);
            delete typingTimersRef.current[chat_id];
          }
          if (!is_typing) {
            setTypingByChat((current) => {
              if (!(chat_id in current)) return current;
              const next = { ...current };
              delete next[chat_id];
              return next;
            });
            break;
          }
          let label = tr("App15");
          const chat = chatsRef.current.find((item) => item.id === chat_id);
          if (chat?.kind === "group") {
            const name =
              (e2eInfoRef.current?.members ?? []).find((m) => m.user_id === user_id)?.username ??
              tr("App16");
            label = tr("App17", { v0: name });
          }
          setTypingByChat((current) => ({ ...current, [chat_id]: label }));
          typingTimersRef.current[chat_id] = window.setTimeout(() => {
            delete typingTimersRef.current[chat_id];
            setTypingByChat((current) => {
              const next = { ...current };
              delete next[chat_id];
              return next;
            });
          }, 4500);
          break;
        }
        case "contact_migrated": {
          const { chat_id, new_node_id, new_node_name } = event.data;
          setMigrationNotice({
            chatId: chat_id,
            newNodeName: new_node_name || new_node_id,
          });
          // The verified migration rebinds the peer in place: keep local chat
          // history and only refresh the chat list/badge.
          setChats((current) =>
            current.map((chat) =>
              chat.id === chat_id && chat.kind === "direct"
                ? {
                    ...chat,
                    peer_node_id: new_node_id,
                    peer_node_name: new_node_name || chat.peer_node_name,
                  }
                : chat,
            ),
          );
          void refreshChats();
          break;
        }
        case "chat_removed": {
          const { chat_id } = event.data;
          if (chat_id === activeRef.current) {
            setActiveId(null);
            activeRef.current = null;
            switchGuardRef.current?.begin();
            chatReloadDebouncerRef.current?.cancelAll();
            cancelMediaQueue();
            setMessages([]);
            markFeedDetached(false);
            setE2eInfo(null);
            setGroupInfoOpen(false);
            setReplyTo(null);
          }
          void refreshChats();
          void refreshStorage();
          break;
        }
        case "group_invite_received": {
          const { invite } = event.data;
          setInvites((current) =>
            current.some((item) => item.id === invite.id) ? current : [invite, ...current],
          );
          const focusedVisible =
            typeof document === "undefined" ||
            (document.visibilityState === "visible" && document.hasFocus());
          const toastEnabled = !isNativeAndroid() && desktopToastRef.current;
          if (notifyRef.current) playNotificationChime();
          const inviteToast = () => {
            const who = invite.inviter_display_name || invite.inviter_username;
            showDesktopToast({
              id: `invite-${invite.id}`,
              chatId: invite.chat_id,
              title: tr("App18"),
              body: tr("App19", { v0: who, v1: invite.chat_title }),
              kind: "invite",
            });
          };
          if (toastEnabled) {
            void isDesktopWindowActive().then((active) => {
              if (!active || screenRef.current === "settings") inviteToast();
            });
          } else if (!focusedVisible) {
            const who = invite.inviter_display_name || invite.inviter_username;
            showMessageNotification(
              invite.chat_id,
              tr("App18"),
              tr("App19", { v0: who, v1: invite.chat_title }),
            );
          }
          break;
        }
        case "group_invite_updated": {
          const { invite_id, status } = event.data;
          setInviteRevision((value) => value + 1);
          if (status !== "pending") {
            setInvites((current) => current.filter((item) => item.id !== invite_id));
          }
          if (status === "accepted") {
            if (event.data.chat_id === activeRef.current) void refreshE2e();
            void refreshChats();
            void refreshInvites();
          }
          break;
        }
        case "media_deferred": {
          void refreshStorage();
          reloadActiveChatSoon();
          break;
        }
        case "chat_history_updated": {
          // Catch-up/re-decrypt changed stored rows: reload the open chat once
          // the burst settles instead of decrypting on every touched chat.
          if (event.data.chat_id === activeRef.current) reloadActiveChatSoon();
          break;
        }
        case "transport_changed":
          // The settings card subscribes to this event on its own.
          break;
        case "upload_progress": {
          const {
            message_id,
            stage,
            sent,
            total,
            state,
            error,
            chunks_done,
            chunks_total,
          } = event.data;
          // Both engines announce encryption first; the retry record is ready
          // only when the same message starts uploading. Ignore other retries.
          const pending = pendingAttachment.current;
          if (pending && pending.chatId === event.data.chat_id) {
            if (stage === "encrypting") pending.messageId ??= message_id;
            if (stage === "uploading" && pending.messageId === message_id) {
              pendingAttachment.current = null;
              pending.item.onQueued?.();
            }
          }
          setUploads((current) => {
            const next = { ...current };
            if (stage === "done" || stage === "cancelled") {
              delete next[message_id];
            } else if (stage === "failed") {
              // Keep the row so the bubble can offer a resumable retry.
              next[message_id] = {
                stage,
                sent,
                total,
                state: "failed",
                error: error ? errorMessage(error) : null,
                chunksDone: chunks_done,
                chunksTotal: chunks_total,
              };
            } else {
              next[message_id] = {
                stage,
                sent,
                total,
                state: state as "uploading" | "paused" | "failed" | "done" | undefined,
                chunksDone: chunks_done,
                chunksTotal: chunks_total,
              };
            }
            return next;
          });
          if (stage === "failed") diag.warn("media", "upload failed", { message_id, total });
          break;
        }
        case "file_download_progress": {
          const { message_id, stage, received, total, saved_name, error } = event.data;
          // A queued IPC tick can arrive after the command already finished.
          if ((stage === "downloading" || stage === "decrypting") &&
              !downloadingRef.current.has(message_id)) break;
          if (stage === "ready") {
            setFileDownloads((current) => {
              if (!(message_id in current)) return current;
              const next = { ...current };
              delete next[message_id];
              return next;
            });
            // The row now exists in SQLite; patching the open list avoids
            // re-reading (and re-decrypting) the whole chat on every finish.
            const markReady = (list: MessageView[]) =>
              list.map((item) =>
                item.id === message_id
                  ? {
                      ...item,
                      file_downloaded: true,
                      media_size: received > 0 ? received : item.media_size,
                      file_saved_name: saved_name ?? item.file_saved_name,
                    }
                  : item,
              );
            setMessages(markReady);
            setComments(markReady);
            break;
          }
          if (stage === "cancelled") {
            setFileDownloads((current) => {
              if (!(message_id in current)) return current;
              const next = { ...current };
              delete next[message_id];
              return next;
            });
            break;
          }
          setFileDownloads((current) => ({
            ...current,
            [message_id]: {
              stage,
              received,
              total,
              error: error ?? null,
              savedName: saved_name ?? null,
            },
          }));
          if (stage === "failed") diag.warn("media", "file download failed", { message_id });
          break;
        }
        case "media_stored": {
          if (!downloadingRef.current.has(event.data.message_id)) reloadActiveChatSoon();
          break;
        }
      }
    },
    [
      cancelMediaQueue,
      markFeedDetached,
      refreshChats,
      refreshInvites,
      refreshStorage,
      reloadActiveChatSoon,
      reloadTail,
      showIncomingToast,
    ],
  );
  handleEventRef.current = handleEvent;

  // Cold tray unloaded the WebView while the engine kept running: an incoming
  // call or a notification click was buffered in Rust. Replay it exactly once
  // now that the chat list and the engine listener are alive.
  useEffect(() => {
    if (!me) return;
    let cancelled = false;
    void invoke<Array<{ type: string; data?: unknown }>>("take_pending_wakeup")
      .then((events) => {
        if (cancelled) return;
        for (const item of events) {
          if (item.type === "open_chat") {
            const chatId = (item.data as { chat_id?: string } | undefined)?.chat_id;
            if (chatId) openChatRef.current(chatId);
          } else if (item.type === "desktop_toast_call_action") {
            const data = item.data as
              | { call_id?: string; action?: string }
              | undefined;
            if (!data?.call_id || !data.action) continue;
            const ctl = callCtlRef.current;
            if (ctl.call && ctl.call.call_id === data.call_id) {
              if (data.action === "accept") void ctl.accept();
              else if (data.action === "decline") void ctl.decline();
            } else {
              pendingCallActionRef.current = {
                action: data.action,
                callId: data.call_id,
              };
            }
          } else {
            handleEventRef.current(item as unknown as EngineEvent);
          }
        }
      })
      .catch(() => undefined);
    return () => {
      cancelled = true;
    };
  }, [me?.id]);

  // A cold-tray reload or a crash can leave a native audio session running in
  // Rust with no UI attached. One idempotent stop restores the speakers.
  useEffect(() => {
    if (!isTauri()) return;
    void stopOrphanedNativeCall();
  }, []);

  // Android presence: the phone has no “away”. Leaving the foreground pauses
  // the WebSocket and can freeze the JS runtime, so the relay is told `offline`
  // immediately; returning sends `online`. Desktop is excluded on purpose: its
  // status comes from the Rust idle watchdog and the cold-tray WebView being
  // hidden must keep the PC online.
  useEffect(() => {
    if (!isTauri() || !isNativeAndroid()) return;
    const report = (status: "online" | "offline") => {
      void invoke("set_presence", { status }).catch(() => undefined);
    };
    const onVisibility = () => {
      report(document.visibilityState === "hidden" ? "offline" : "online");
    };
    const onPageHide = () => report("offline");
    const onPageShow = () => report("online");
    document.addEventListener("visibilitychange", onVisibility);
    window.addEventListener("pagehide", onPageHide);
    window.addEventListener("pageshow", onPageShow);
    return () => {
      document.removeEventListener("visibilitychange", onVisibility);
      window.removeEventListener("pagehide", onPageHide);
      window.removeEventListener("pageshow", onPageShow);
    };
  }, []);

  useEffect(() => {
    let cancelled = false;
    void (async () => {
      try {
        const engineInfo = await invoke<ProfileInfo>("engine_info");
        if (cancelled) return;
        // The pinned node survives restarts: the native engine starts from the
        // address baked into the build, so a user who connected to their own
        // node would otherwise fall back to that address on every start.
        const savedNode = loadPinnedNode(localStoragePinStorage());
        const base = savedNode?.url ?? engineInfo.server_url;
        setInfo(engineInfo);
        let verified: PinnedNode | null = null;
        if (savedNode || !isTauri()) {
          try {
            if (!isTauri() && base !== engineInfo.server_url) {
              throw new Error(tr("App20"));
            }
            const fresh = await fetchNodeInfo(base, { timeoutMs: 6000 });
            if (cancelled) return;
            if (savedNode && (fresh.public_key !== savedNode.publicKey || fresh.node_id !== savedNode.nodeId)) {
              throw new Error(tr("App21"));
            }
            const resolved = await invoke<ProfileInfo>("set_server_url", { url: base, publicKey: fresh.public_key });
            if (resolved.server_url !== base) throw new Error(tr("App22"));
            setInfo(resolved);
            verified = pinnedFromInfo(base, fresh, savedNode?.pinnedAt);
            savePinnedNode(localStoragePinStorage(), verified);
            addNodeHistoryEntry(localStoragePinStorage(), verified);
            setPinnedNode(verified);
          } catch (error) {
            setNodeConnectSeed(isTauri() ? base : engineInfo.server_url);
            setNodeConnectNote(errorMessage(error));
            setNodeConnectOpen(true);
            return;
          }
        }
        // One round-trip instead of a dozen serial awaits: each `invoke` is a
        // full IPC hop, and the cold-tray wake used to pay for them one by one
        // before anything appeared on screen.
        const [
          server,
          limitOptions,
          pinned,
          savedTheme,
          savedSound,
          savedPreview,
          legacyPreview,
          savedToast,
        ] = await Promise.all([
          nativeShell && !savedNode ? null : invoke<ServerInfoResponse>("server_info").catch(() => null),
          invoke<number[]>("cache_limit_options").catch(() => [] as number[]),
          invoke<boolean>("pin_status").catch(() => false),
          invoke<string | null>("get_setting", { key: "theme" }),
          invoke<string | null>("get_setting", { key: "notify_sound" }),
          invoke<string | null>("get_setting", { key: "notify_show_preview" }),
          invoke<string | null>("get_setting", { key: "notify_show_text" }),
          invoke<string | null>("get_setting", { key: "desktop_toast_enabled" }),
        ]);
        setServerInfo(server);
        setLimits(limitOptions);
        if (pinned) setPinLocked(true);
        if (savedTheme === "light" || savedTheme === "dark") setTheme(savedTheme);
        if (savedSound === "0") setNotifySound(false);
        if (savedPreview === "1" || savedPreview === "0") {
          setNotifyShowText(savedPreview === "1");
        } else if (legacyPreview === "1" || legacyPreview === "0") {
          setNotifyShowText(legacyPreview === "1");
        }
        if (savedToast === "0") setDesktopToastEnabled(false);
        if (cancelled) return;
        const user = verified ? await invoke<UserDto | null>("restore_session") : null;
        if (user) {
          setMe(user);
          await Promise.all([refreshStorage(), refreshChats(), refreshBlocked(), refreshInvites(), rehydrateUploads()]);
        }
        // A window rebuilt from the Windows cold tray starts with a blank
        // “connecting” indicator while the socket may still be live in Rust.
        // The `connection` event can also fire before this listener is attached,
        // so read the authoritative snapshot once the session is restored.
        // Runs next to the update check: neither blocks the first paint.
        void (async () => {
          const connectionRequestId = connectionRequestIdRef.current;
          try {
            const connection = await invoke<ConnectionState>("connection_state");
            if (connectionRequestIdRef.current !== connectionRequestId || cancelled) return;
            setConnectionState(connection);
          } catch {
            /* older builds without the command keep the event-driven state */
          }
        })();
        // Auto-check the self-hosted channel once per start. A skipped version
        // stays quiet until an even newer build is published. The settings
        // toggle disables the request entirely (no background network).
        try {
          const autoCheck = await invoke<string | null>("get_setting", {
            key: "auto_update_check",
          });
          if (autoCheck === "0") return;
          const platform = await invoke<string>("current_platform");
          const currentVersion = await invoke<string>("app_version");
          const skipped = await invoke<string | null>("get_setting", { key: "skipped_update_version" });
          let latest: ReleaseInfo | null;
          if (isTauri() && (platform === "windows" || platform === "linux")) {
            const feedUrl = await invoke<string | null>("get_setting", { key: "update_feed_url" }) || DEFAULT_UPDATE_FEED;
            const text = await invoke<string>("check_app_update", { feedUrl });
            const info = resolveAppUpdate(parseUpdateManifest(JSON.parse(text)), currentVersion, "desktop", platform);
            latest = info?.available ? desktopRelease(info, platform, feedUrl) : null;
          } else {
            latest = await invoke<ReleaseInfo | null>("check_update", { platform });
          }
          if (
            latest &&
            isNewerVersion(latest.version, currentVersion) &&
            latest.version !== (skipped ?? "")
          ) {
            setUpdateRelease(latest);
          }
        } catch {
          /* an older server without a release channel is fine */
        }
      } catch (err) {
        setError(errorMessage(err));
      }
    })();

    const unlisten = listen<EngineEvent>("engine-event", (event) => {
      const queue = eventQueueRef.current;
      if (queue) queue.push(event.payload);
      else handleEvent(event.payload);
    });
    return () => {
      cancelled = true;
      void unlisten.then((fn) => fn());
      eventQueueRef.current?.dispose();
    };
  }, [handleEvent, refreshChats, refreshInvites, refreshStorage]);

  useEffect(() => {
    if (me) return;
    setServerInfo((current) => current ?? null);
  }, [me]);

  useEffect(() => {
    document.documentElement.dataset.theme = theme;
  }, [theme]);

  // Deep link / landing page hand-off: `svyaz-node://invite/CODE`.
  useEffect(() => {
    const applyInvite = (raw: unknown) => {
      if (typeof raw !== "string" || !raw.trim()) return;
      const match = raw.match(/invite\/([^/?#]+)/i);
      const code = (match ? match[1] : raw.trim()).toUpperCase();
      // The native bridge retries the deep link until the handler exists. Only the
      // first delivery may switch the form to “Регистрация”; otherwise a late retry
      // would undo the user's switch to “Вход”.
      const bridge = window as unknown as {
        __messegerInvite?: (code: string) => void;
        __messegerInviteApplied?: string;
      };
      if (bridge.__messegerInviteApplied === code) return;
      bridge.__messegerInviteApplied = code;
      const target = inviteNodeAddress(raw);
      const saved = loadPinnedNode(localStoragePinStorage());
      if ((!saved && nativeShell) || (target && target !== saved?.url)) {
        setNodeConnectIntro(target ? null : tr("App23"));
        setSetupLink(null);
        setNodeConnectKey(value => value + 1);
        setNodeConnectSeed(target);
        setNodeConnectOpen(true);
      }
      setInviteCode(code);
      setAuthMode("register");
      setError(null);
    };
    (window as unknown as { __messegerInvite?: (code: string) => void }).__messegerInvite =
      applyInvite;
    const pending = (window as unknown as { __messegerPendingInvite?: string })
      .__messegerPendingInvite;
    if (pending) {
      applyInvite(pending);
      delete (window as unknown as { __messegerPendingInvite?: string }).__messegerPendingInvite;
    }
    // Web/PWA landing page hand-off: `/invite/<CODE>` links and the invite page
    // button open the app with `?invite=<CODE>`.
    const urlInvite = new URLSearchParams(window.location.search).get("invite");
    if (urlInvite) applyInvite(urlInvite);
    return () => {
      delete (window as unknown as { __messegerInvite?: (code: string) => void })
        .__messegerInvite;
    };
  }, []);

  // Setup deep links: `svyaz-node://setup?...` from a QR code, the Windows
  // protocol handler or the Android intent. The link opens the node connect
  // screen, which verifies the signature before anything is pinned.
  useEffect(() => {
    let stop: (() => void) | null = null;
    let disposed = false;
    // The native side keeps a deep link until the UI asks for it. Once the
    // link is handled (from the event or the fragment), drain the pending copy
    // so a stale link cannot reopen the wizard on the next start.
    const drain = () => {
      void invoke<string | null>("take_pending_deep_link").catch(() => undefined);
    };
    const apply = (raw: unknown) => {
      if (typeof raw !== "string" || !raw.trim()) return;
      drain();
      const link = parseSetupLink(raw);
      if (link) {
        setSetupWizard(null);
        setSetupLink(link);
        setNodeConnectNote(null);
        setNodeConnectSeed(null);
        setNodeConnectIntro(null);
        setCreateServerOpen(false);
        setNodeConnectKey((value) => value + 1);
        setNodeConnectOpen(true);
        return;
      }
      // Not a setup link: keep the invite hand-off working.
      (
        window as unknown as { __messegerInvite?: (codeOrLink: string) => void }
      ).__messegerInvite?.(raw);
    };
    // PWA hand-off: the node's own web app receives the link in the fragment,
    // which is never sent to the server. Strip it before the user sees it.
    const params = new URLSearchParams(window.location.hash.replace(/^#/, ""));
    const fromHash = params.get("svyaz-setup");
    if (fromHash) {
      window.history.replaceState(null, "", window.location.pathname + window.location.search);
      apply(fromHash);
    }
    void invoke<string | null>("take_pending_deep_link")
      .then((raw) => {
        if (raw) apply(raw);
      })
      .catch(() => undefined);
    void listen<string>("deep-link", (event) => apply(event.payload)).then((unlisten) => {
      if (disposed) unlisten();
      else stop = unlisten;
    });
    return () => {
      disposed = true;
      stop?.();
    };
  }, []);

  // Notification tap / call action hand-off from `MainActivity`. The Kotlin side
  // retries until these handlers exist, so the one-shot guards live here.
  useEffect(() => {
    const bridge = window as unknown as {
      __messegerOpenChat?: (chatId: string) => void;
      __messegerPendingOpenChat?: string;
      __messegerOpenChatApplied?: string;
      __messegerCallAction?: (action: string, callId: string, extra?: unknown) => void;
      __messegerCallActionApplied?: string;
    };
    const openFromNotification = (raw: unknown) => {
      if (typeof raw !== "string" || !raw.trim()) return;
      // Before login the chat cannot be opened yet; remember it and retry as
      // soon as the session is restored.
      if (!meRef.current) {
        pendingNotificationChatRef.current = raw;
        return;
      }
      if (bridge.__messegerOpenChatApplied === raw) return;
      bridge.__messegerOpenChatApplied = raw;
      openChatRef.current(raw);
    };
    bridge.__messegerOpenChat = openFromNotification;
    // Web Push notification clicks land here as `?chat=<id>` (the service
    // worker focuses an existing tab and rewrites the query string).
    const urlChat = new URLSearchParams(window.location.search).get("chat");
    if (urlChat) openFromNotification(urlChat);
    // `?call=<id>` (urgent call push tap): the chat opens and the server's call
    // snapshot shows the answer screen. No auto-accept: media permissions need a
    // real user gesture.
    if (new URLSearchParams(window.location.search).has("call")) {
      const clean = new URL(window.location.href);
      clean.searchParams.delete("call");
      window.history.replaceState(null, "", clean.pathname + clean.search + clean.hash);
    }

    const applyCallAction = (action: unknown, callId: unknown, extra?: unknown) => {
      if (typeof action !== "string" || typeof callId !== "string") return;
      const key = `${action}:${callId}`;
      if (bridge.__messegerCallActionApplied === key) return;
      const extraChat =
        extra && typeof extra === "object" ? (extra as { chat_id?: unknown }).chat_id : undefined;
      if (typeof extraChat === "string" && extraChat && meRef.current) {
        openChatRef.current(extraChat);
      }
      const ctl = callCtlRef.current;
      // The room may still be restoring after a cold start; keep the action
      // until the matching call shows up.
      if (!ctl.call || ctl.call.call_id !== callId) {
        pendingCallActionRef.current = { action, callId };
        return;
      }
      bridge.__messegerCallActionApplied = key;
      if (action === "accept") void ctl.accept();
      else if (action === "decline") void ctl.decline();
    };
    bridge.__messegerCallAction = applyCallAction;

    const pendingChat = bridge.__messegerPendingOpenChat;
    if (pendingChat) {
      openFromNotification(pendingChat);
      delete bridge.__messegerPendingOpenChat;
    }
    return () => {
      delete bridge.__messegerOpenChat;
      delete bridge.__messegerCallAction;
    };
  }, []);

  // Desktop toast clicks come from the separate `toast` window through Rust.
  useEffect(() => {
    const unlistenOpen = listen<{ chat_id: string }>("desktop_toast_open_chat", (event) => {
      const chatId = event.payload.chat_id;
      if (!meRef.current) {
        pendingNotificationChatRef.current = chatId;
        return;
      }
      openChatRef.current(chatId);
    });
    const unlistenCall = listen<{ call_id: string; chat_id: string; action: string }>(
      "desktop_toast_call_action",
      (event) => {
        const { call_id, action } = event.payload;
        const ctl = callCtlRef.current;
        if (!ctl.call || ctl.call.call_id !== call_id) {
          pendingCallActionRef.current = { action, callId: call_id };
          return;
        }
        if (action === "accept") void ctl.accept();
        else if (action === "decline") void ctl.decline();
      },
    );
    return () => {
      void unlistenOpen.then((fn) => fn());
      void unlistenCall.then((fn) => fn());
    };
  }, []);

  // Returning to a chat that is already open makes its corner card redundant.
  useEffect(() => {
    const onFocus = () => {
      if (screenRef.current === "chats" && activeRef.current) {
        dismissDesktopToastsForChat(activeRef.current);
      }
    };
    window.addEventListener("focus", onFocus);
    return () => window.removeEventListener("focus", onFocus);
  }, []);

  // Flush a notification tap that arrived before the session was restored.
  useEffect(() => {
    if (!me) return;
    const pending = pendingNotificationChatRef.current;
    if (pending) {
      pendingNotificationChatRef.current = null;
      void openChat(pending);
    }
  }, [me, openChat]);

  // Flush an «accept»/«decline» pressed before the call room was restored.
  useEffect(() => {
    const pending = pendingCallActionRef.current;
    if (!pending || !callCtl.call || callCtl.call.call_id !== pending.callId) return;
    pendingCallActionRef.current = null;
    if (pending.action === "accept") void callCtl.accept();
    else if (pending.action === "decline") void callCtl.decline();
  }, [callCtl.call?.call_id, callCtl]);

  // Check an invite link before the registration form can be submitted.
  useEffect(() => {
    if (me || authMode !== "register" || !inviteRequired || nodeConnectOpen || (nativeShell && !pinnedNode)) {
      setInviteCheck({ state: "idle" });
      return;
    }
    const code = inviteCode.trim();
    if (!code) {
      setInviteCheck({ state: "idle" });
      return;
    }
    setInviteCheck({ state: "checking" });
    const handle = window.setTimeout(() => {
      void invoke<{ valid: boolean; reason?: string | null }>("validate_invite", { code })
        .then((result) =>
          setInviteCheck(
            result.valid
              ? { state: "valid" }
              : { state: "invalid", message: result.reason ?? null },
          ),
        )
        .catch(() => setInviteCheck({ state: "invalid", message: tr("App24") }));
    }, 500);
    return () => window.clearTimeout(handle);
  }, [inviteCode, authMode, inviteRequired, me, nodeConnectOpen, nativeShell, pinnedNode]);

  useEffect(() => {
    if (!warning) return;
    const timer = window.setTimeout(() => setWarning(null), 8000);
    return () => window.clearTimeout(timer);
  }, [warning]);

  // Clear the jump highlight after a short pulse.
  useEffect(() => {
    if (!highlightId) return;
    const timer = window.setTimeout(() => setHighlightId(null), HIGHLIGHT_MS);
    return () => window.clearTimeout(timer);
  }, [highlightId]);

  useEffect(() => {
    if (!commentsHighlightId) return;
    const timer = window.setTimeout(() => setCommentsHighlightId(null), HIGHLIGHT_MS);
    return () => window.clearTimeout(timer);
  }, [commentsHighlightId]);

  // Local plaintext search (debounced, on-device only).
  useEffect(() => {
    if (!searchOpen) return;
    const query = searchQuery.trim();
    if (!query) {
      setSearchHits([]);
      return;
    }
    const handle = window.setTimeout(() => {
      setSearchBusy(true);
      void invoke<SearchHit[]>("search_messages", {
        chatId: searchAllChats ? null : activeId,
        query,
        limit: 200,
      })
        .then(setSearchHits)
        .catch((err) => setError(errorMessage(err)))
        .finally(() => setSearchBusy(false));
    }, 220);
    return () => window.clearTimeout(handle);
  }, [searchOpen, searchQuery, searchAllChats, activeId]);

  const unreadTotal = useMemo(
    () => chats.reduce((total, chat) => total + Math.max(0, chat.unread), 0),
    [chats],
  );

  useEffect(() => {
    if (!me) return;
    void invoke("update_window_title", {
      unread: unreadTotal,
      profile: info?.profile ?? "",
    }).catch(() => undefined);
  }, [unreadTotal, me, info]);

  // Android system Back: close overlays, leave the chat, otherwise let Kotlin
  // send the app to the background (moveTaskToBack).
  useEffect(() => {
    (window as unknown as { __messegerBack?: () => boolean }).__messegerBack = () => {
      if (callStartOpen) {
        setCallStartOpen(false);
        return true;
      }
      if (callCtl.call && callCtl.role === "active" && !callCtl.minimized) {
        callCtl.minimize();
        return true;
      }
      if (editTarget) {
        setEditTarget(null);
        return true;
      }
      if (lightbox) {
        setLightbox(null);
        return true;
      }
      if (searchOpen) {
        setSearchOpen(false);
        return true;
      }
      if (groupInfoOpen) {
        setGroupInfoOpen(false);
        return true;
      }
      if (groupOpen) {
        setGroupOpen(false);
        return true;
      }
      if (replyTo) {
        setReplyTo(null);
        return true;
      }
      if (screen === "settings") {
        if (settingsBack.current) settingsBack.current();
        else setScreen("chats");
        return true;
      }
      if (activeId) {
        closeChat();
        return true;
      }
      return false;
    };
    return () => {
      delete (window as unknown as { __messegerBack?: () => boolean }).__messegerBack;
    };
  }, [
    lightbox,
    groupOpen,
    groupInfoOpen,
    searchOpen,
    replyTo,
    editTarget,
    screen,
    activeId,
    closeChat,
    callStartOpen,
    callCtl.call,
    callCtl.role,
    callCtl.minimized,
    callCtl.minimize,
  ]);

  // Pin everything that is on screen right now: the open chat, the comment
  // thread and the lightbox. Entries are no longer thrown away on a chat
  // switch (that re-read every photo on the way back); the LRU evicts by
  // budget instead, and pinned URLs are never revoked under a live player.
  useEffect(() => {
    const lru = mediaLruRef.current;
    if (!lru) return;
    const keep: string[] = [];
    for (const message of messages) {
      if (message.media_state === "local" || (message.album_id && lru.peek(message.id)?.preview)) keep.push(message.id);
      else lru.delete(message.id);
    }
    for (const comment of comments) {
      if (comment.media_state === "local" || (comment.album_id && lru.peek(comment.id)?.preview)) keep.push(comment.id);
    }
    if (lightbox?.message?.id) keep.push(lightbox.message.id);
    for (const entry of lightbox?.album ?? []) keep.push(entry.message.id);
    lru.pin(keep);
    const snapshot = lru.snapshot();
    const previous = mediaRef.current;
    const unchanged =
      Object.keys(snapshot).length === Object.keys(previous).length &&
      Object.entries(snapshot).every(([id, entry]) => previous[id] === entry);
    mediaRef.current = snapshot;
    if (!unchanged) setMedia(snapshot);
  }, [messages, comments, lightbox]);

  useEffect(() => {
    return () => {
      mediaLruRef.current?.clear();
      mediaLruRef.current = null;
      mediaRef.current = {};
    };
  }, []);

  const activeChat = useMemo(
    () => chats.find((chat) => chat.id === activeId) ?? null,
    [chats, activeId],
  );

  const callChat = useMemo(
    () => (callCtl.call ? chats.find((chat) => chat.id === callCtl.call?.chat_id) ?? null : null),
    [chats, callCtl.call],
  );
  const callIsGroup = callChat?.kind === "group";
  const callTitle = callCtl.call
    ? callIsGroup
      ? callChat?.title ?? tr("App25")
      : callCtl.call.participants.find((p) => p.user_id !== me?.id)?.username ?? tr("App1")
    : "";
  const groupCallMembers = useMemo(
    () => (e2eInfo?.members ?? []).filter((m) => m.user_id !== me?.id),
    [e2eInfo, me?.id],
  );

  const typingLabel = activeId ? typingByChat[activeId] ?? null : null;

  // Root post of the open comment thread, kept in sync with fresh counts.
  const commentsPost = useMemo(() => {
    if (!commentsTarget) return null;
    return messages.find((item) => item.id === commentsTarget.id) ?? commentsTarget;
  }, [commentsTarget, messages]);

  const postAlbum = useMemo(() => commentsPost?.album_id
    ? groupAlbums(messages).find(row => row.album?.some(m => m.id === commentsPost.id))?.album
    : undefined, [commentsPost, messages]);

  const commentAuthors = useMemo(() => {
    const map = new Map<string, string>();
    for (const member of e2eInfo?.members ?? []) map.set(member.user_id, member.username);
    if (me) map.set(me.id, tr("App26"));
    return map;
  }, [e2eInfo, me]);

  /** Open the node picker, optionally pre-filled with a setup link or address. */
  function openNodeConnect(
    link: SetupLink | null,
    seedUrl: string | null = null,
    intro: string | null = null,
  ) {
    setSetupLink(link);
    setSetupWizard(null);
    setSetupError(null);
    setNodeConnectNote(null);
    setNodeConnectSeed(seedUrl);
    setNodeConnectIntro(intro);
    setCreateServerOpen(false);
    setNodeConnectKey((value) => value + 1);
    setNodeConnectOpen(true);
    setError(null);
  }

  /** A verified node was confirmed (and pinned) on the connect screen. */
  async function handleNodeConnected({
    url,
    info: node,
    setup,
  }: {
    url: string;
    info: NodeInfo;
    setup: SetupLink | null;
  }) {
    const resolved = await invoke<ProfileInfo>("set_server_url", { url, publicKey: node.public_key });
    if (resolved.server_url !== url) throw new Error(tr("App22"));
    if (!resolved.user_id) resetSessionUi();
    setInfo(resolved);
    const pin = pinnedFromInfo(url, node);
    savePinnedNode(localStoragePinStorage(), pin);
    addNodeHistoryEntry(localStoragePinStorage(), pin);
    setPinnedNode(pin);
    const fresh = await invoke<ServerInfoResponse>("server_info").catch(() => null);
    setServerInfo(
      fresh ?? {
        invite_required: node.registration_mode === "invite_only",
        bootstrap_open: node.setup_required,
        turn_configured: node.capabilities.turn,
        version: node.version,
      },
    );
    setNodeConnectOpen(false);
    setSetupLink(null);
    setNodeConnectNote(null);
    setError(null);
    setInviteCheck({ state: "idle" });
    if (node.setup_required && setup) {
      setSetupError(null);
      setSetupWizard({ url, info: node, token: setup.token });
      return;
    }
    setSetupWizard(null);
    // No token: the first account on a bare node registers without an invite.
    setAuthMode(node.setup_required || inviteCode ? "register" : "login");
  }

  /** After a pre-login local-server start/restart/config save, re-check
   *  `/api/node/info` so the login/connect screen reflects the fresh node. */
  async function handleLocalServerChanged() {
    const current = pinnedNode;
    if (!current?.url) return;
    try {
      const fresh = await fetchNodeInfo(current.url, { timeoutMs: 6000 });
      if (fresh.public_key !== current.publicKey) return;
      const refreshed = pinnedFromInfo(current.url, fresh, current.pinnedAt);
      savePinnedNode(localStoragePinStorage(), refreshed);
      setPinnedNode(refreshed);
    } catch {
      /* node may still be booting; the next manual check will retry */
    }
    const freshServer = await invoke<ServerInfoResponse>("server_info").catch(
      () => null,
    );
    if (freshServer) setServerInfo(freshServer);
  }

  /** Submit the first-admin wizard (`POST /api/setup/claim`). */
  async function doSetupClaim(values: SetupAdminValues) {
    if (!setupWizard) return;
    setSetupBusy(true);
    setSetupError(null);
    try {
      const savedKey = await saveRecoveryKey('register');
      if (!savedKey) return;
      const outcome = await invoke<SetupClaimOutcome>("setup_claim", {
        savedKey,
        setupToken: setupWizard.token,
        username: values.username,
        password: values.password,
        displayName: values.displayName || null,
      });
      if (outcome.result === "failed") {
        const problem = claimProblem({
          status: outcome.http_status,
          message: outcome.message,
        });
        setSetupError(problem.message);
        if (problem.action === "login") {
          setSetupWizard(null);
          setAuthMode("login");
          setLoginName(values.username);
          setError(problem.message);
        }
        return;
      }
      setSetupWizard(null);
      await finishLogin(outcome.user);
    } catch (error) {
      setSetupError(errorMessage(error));
    } finally {
      setSetupBusy(false);
    }
  }

  /** «Сменить узел»: open the picker first; the current session is closed only
   *  when a different node is actually confirmed. */
  function changeNode() {
    openNodeConnect(null);
  }

  async function doLogin(event: React.FormEvent) {
    event.preventDefault();
    const name = loginName.trim();
    if (!name) {
      setError(tr("App27"));
      return;
    }
    if (!loginPassword) {
      setError(tr("App28"));
      return;
    }
    if (authMode === "register") {
      if (loginPassword.length < 8) {
        setError(tr("App29"));
        return;
      }
      if (loginPassword !== confirmPassword) {
        setError(tr("App30"));
        return;
      }
      if (inviteRequired && !inviteCode.trim()) {
        setError(tr("App31"));
        return;
      }
      if (inviteRequired && inviteCheck.state === "invalid") {
        setError(inviteCheck.message || tr("App32"));
        return;
      }
      if (pinnedNode?.legal?.require_acceptance && (pinnedNode.legal.version ?? 0) > 0 && !legalAccepted) {
        setError(tr("App33"));
        return;
      }
    }
    setBusy(true);
    setError(null);
    try {
      if (authMode === "register") {
        const savedKey = await saveRecoveryKey('register');
        if (!savedKey) return;
        const user = await invoke<UserDto>("register", {
          savedKey,
          username: name,
          password: loginPassword,
          displayName: displayName.trim() || null,
          inviteCode: inviteCode.trim() || null,
          checks,
          acceptedLegalVersion: legalAccepted
            ? pinnedNode?.legal?.version ?? null
            : null,
        });
        await finishLogin(user);
        return;
      }
      const outcome = await invoke<LoginResult>("login", {
        username: name,
        password: loginPassword,
      });
      if (outcome.status === "two_factor") {
        setTwoFactorChallenge(outcome.challenge_token);
        setTwoFactorCode("");
        setBusy(false);
        return;
      }
      await finishLogin(outcome.user);
    } catch (err) {
      const message = errorMessage(err);
      setError(message);
      if (isNetworkConnectionError(message)) {
        window.dispatchEvent(new CustomEvent(LOCAL_SERVER_RECHECK_EVENT));
      }
    } finally {
      setBusy(false);
    }
  }

  /** Re-arm resume affordances for uploads interrupted by a relaunch/reload. */
  async function rehydrateUploads() {
    try {
      const rows = await invoke<Array<Record<string, unknown>>>("pending_uploads");
      if (!rows.length) return;
      setUploads((current) => {
        const next = { ...current };
        for (const row of rows) {
          const id = String(row.message_id ?? "");
          if (!id || next[id]) continue;
          const total = Number(row.ciphertext_size ?? row.plaintext_size ?? 0);
          const backendState = String(row.state ?? "failed");
          next[id] = {
            stage: backendState === "uploading" ? "uploading" : "failed",
            sent: 0,
            total,
            state: backendState === "uploading" ? "paused" : "failed",
            chunksDone: 0,
            chunksTotal: Number(row.chunk_count ?? row.chunks_total ?? 0),
          };
        }
        return next;
      });
    } catch {
      /* older build without pending_uploads keeps event-driven progress */
    }
  }

  /** Shared tail of every successful authentication path. */
  async function finishLogin(user: UserDto) {
    setMe(user);
    setTwoFactorChallenge(null);
    setTwoFactorCode("");
    setLoginPassword("");
    setConfirmPassword("");
    setInviteCode("");
    setInviteCheck({ state: "idle" });
    setChecks({});
    setLegalBannerDismissed(false);
    await refreshChats();
    await refreshStorage();
    await refreshInvites();
    await rehydrateUploads();
  }

  async function doTwoFactor(event: React.FormEvent) {
    event.preventDefault();
    if (!twoFactorChallenge) return;
    const code = twoFactorCode.trim();
    if (!code) {
      setError(tr("App34"));
      return;
    }
    setBusy(true);
    setError(null);
    try {
      const user = await invoke<UserDto>("login_two_factor", {
        challengeToken: twoFactorChallenge,
        code,
      });
      await finishLogin(user);
    } catch (err) {
      setError(errorMessage(err));
    } finally {
      setBusy(false);
    }
  }

  async function doLogout() {
    await invoke("logout").catch(() => undefined);
    resetSessionUi();
  }

  function resetSessionUi() {
    connectionRequestIdRef.current += 1;
    setForgotOpen(false);
    markFeedDetached(false);
    setForwardTarget(null);
    setEditTarget(null);
    setChatInfoOpen(false);
    setHighlightId(null);
    setCommentsHighlightId(null);
    callHistorySentRef.current.clear();
    setConnectionState("disconnected");
    setStats(null);
    setUploads({});
    setFileDownloads({});
    downloadingRef.current.clear();
    cancelledDownloadsRef.current.clear();
    fileViewsRef.current.clear();
    setSearchHits([]);
    setSearchQuery("");
    setCommentsTarget(null);
    setComments([]);
    setBlockedIds([]);
    setTypingByChat({});
    setTwoFactorChallenge(null);
    setTwoFactorCode("");
    setMe(null);
    setActiveId(null);
    activeRef.current = null;
    switchGuardRef.current?.begin();
    chatReloadDebouncerRef.current?.cancelAll();
    cancelMediaQueue();
    setChats([]);
    setMessages([]);
    mediaLruRef.current?.clear();
    mediaRef.current = {};
    setMedia({});
    setE2eInfo(null);
    setInvites([]);
    setGroupInfoOpen(false);
    setLightbox(null);
    setReplyTo(null);
    setSearchOpen(false);
    setScreen("chats");
    setLoginPassword("");
    setConfirmPassword("");
    setError(null);
  }

  async function skipUpdateVersion() {
    const release = updateRelease;
    setUpdateRelease(null);
    if (!release) return;
    try {
      await invoke("set_setting", {
        key: "skipped_update_version",
        value: release.version,
      });
    } catch {
      /* still closed for this session */
    }
  }

  function openUpdates() {
    setUpdateRelease(null);
    setShowUpdates(true);
    setScreen("settings");
  }

  async function doCreateChat(peer: string) {
    setBusy(true);
    setError(null);
    try {
      let handle = peer.trim();
      if (handle.includes("@")) {
        // Resolve on the home node first: it checks federation mode, peer trust
        // and the remote keys, so a typo or a blocked node fails clearly
        // before any chat row is created.
        const resolved = await invoke<FederatedUserInfo>("resolve_federated_user", {
          handle,
        });
        handle = resolved.local ? resolved.user.username : resolved.canonical_handle;
      }
      const chat = await invoke<Chat>("create_chat", { peerUsername: handle });
      await refreshChats();
      await openChat(chat.id);
    } catch (err) {
      setError(errorMessage(err));
      throw err;
    } finally {
      setBusy(false);
    }
  }

  async function acceptChatRequest(chatId: string) {
    setBusy(true);
    setError(null);
    try {
      const chat = await invoke<Chat>("accept_chat_request", { chatId });
      await refreshChats();
      await openChat(chat.id);
    } catch (err) {
      setError(errorMessage(err));
    } finally {
      setBusy(false);
    }
  }

  async function declineChatRequest(chatId: string, block: boolean) {
    setBusy(true);
    setError(null);
    try {
      await invoke("decline_chat_request", { chatId, blockUser: block });
      closeChat();
      await refreshChats();
    } catch (err) {
      setError(errorMessage(err));
    } finally {
      setBusy(false);
    }
  }

  async function doCreateGroup(
    title: string,
    description: string | null,
    inviteeIds: string[],
    isChannel: boolean,
    commentsEnabled: boolean,
    memberHandles: string[] = [],
  ) {
    setBusy(true);
    try {
      const chat = await invoke<Chat>("create_group_chat", {
        title,
        description,
        inviteeIds,
        memberHandles,
        isChannel,
        commentsEnabled,
      });
      await refreshChats();
      await openChat(chat.id);
    } finally {
      setBusy(false);
    }
  }

  async function acceptInvite(inviteId: string) {
    setBusy(true);
    setError(null);
    try {
      const chat = await invoke<Chat>("accept_group_invite", { inviteId });
      setInvites((current) => current.filter((item) => item.id !== inviteId));
      await refreshChats();
      await openChat(chat.id);
    } catch (err) {
      setError(errorMessage(err));
      throw err;
    } finally {
      setBusy(false);
    }
  }

  async function declineInvite(inviteId: string) {
    setBusy(true);
    setError(null);
    try {
      setInvites(await invoke<GroupInviteDto[]>("decline_group_invite", { inviteId }));
    } catch (err) {
      setError(errorMessage(err));
      throw err;
    } finally {
      setBusy(false);
    }
  }

  async function doCreateSaved() {
    setBusy(true);
    setError(null);
    try {
      const chat = await invoke<Chat>("create_saved_chat");
      await refreshChats();
      await openChat(chat.id);
    } catch (err) {
      setError(errorMessage(err));
    } finally {
      setBusy(false);
    }
  }

  /**
   * One entry point for every row of the sidebar chat context menu.
   *
   * Everything that already had a command is reused (pin/archive/mute/block/
   * leave/mark read); only three rows are new: a local “mark unread” dot, a
   * local “clear history” with a cursor boundary, and a DM “delete chat” that
   * clears locally and hides the row until the next incoming message.
   */
  async function runChatAction(id: ChatMenuActionId, chat: Chat) {
    try {
      switch (id) {
        case "archive":
        case "unarchive":
          await invoke("set_chat_archived", { chatId: chat.id, archived: id === "archive" });
          break;
        case "pin":
        case "unpin":
          await invoke("set_chat_pinned", { chatId: chat.id, pinned: id === "pin" });
          break;
        case "mute":
        case "unmute":
          await invoke("set_chat_muted", { chatId: chat.id, muted: id === "mute" });
          break;
        case "mark-read":
          // Local badge first, then the read receipt for the peer.
          await invoke("set_chat_marked_unread", { chatId: chat.id, unread: false });
          await invoke("mark_chat_read", { chatId: chat.id });
          break;
        case "mark-unread":
          await invoke("set_chat_marked_unread", { chatId: chat.id, unread: true });
          break;
        case "block":
        case "unblock":
          if (chat.peer_id) await toggleBlockUser(chat.peer_id);
          break;
        case "clear-history":
          await invoke("clear_chat_history", { chatId: chat.id });
          break;
        case "delete-chat":
          await invoke("delete_chat", { chatId: chat.id });
          break;
        case "leave-group":
          await invoke("leave_group", { chatId: chat.id });
          if (activeRef.current === chat.id) {
            setActiveId(null);
            activeRef.current = null;
            setMessages([]);
            setE2eInfo(null);
          }
          break;
      }
      await refreshChats();
      await refreshStorage();
    } catch (err) {
      setError(errorMessage(err));
    }
  }

  async function changeReadReceipts(enabled: boolean) {
    try {
      const updated = await invoke<UserDto>("set_read_receipts", { enabled });
      setMe(updated);
    } catch (err) {
      setError(errorMessage(err));
    }
  }

  async function refreshBlocked() {
    try {
      const users = await invoke<BlockedUserDto[]>("list_blocked_users");
      setBlockedIds(users.map((user) => user.user_id));
    } catch {
      /* offline: keep the current list */
    }
  }

  async function toggleBlockUser(userId: string) {
    try {
      if (blockedIds.includes(userId)) {
        await invoke("unblock_user", { userId });
      } else {
        await invoke("block_user", { userId });
      }
      await refreshBlocked();
    } catch (err) {
      setError(errorMessage(err));
    }
  }

  async function changeDisappearTtl(ttlSecs: number) {
    const chatId = activeRef.current;
    if (!chatId) return;
    try {
      await invoke("set_disappear_ttl", { chatId, ttlSecs });
      await refreshChats();
      await reloadChat(chatId);
    } catch (err) {
      setError(errorMessage(err));
    }
  }

  function noteTyping() {
    const chatId = activeRef.current;
    if (!chatId) return;
    const now = Date.now();
    if (now - typingSentRef.current > 2500) {
      typingSentRef.current = now;
      void invoke("send_typing", { chatId, isTyping: true }).catch(() => undefined);
    }
    if (typingResetRef.current) window.clearTimeout(typingResetRef.current);
    typingResetRef.current = window.setTimeout(() => {
      typingSentRef.current = 0;
      const current = activeRef.current;
      if (current) {
        void invoke("send_typing", { chatId: current, isTyping: false }).catch(() => undefined);
      }
    }, 4000);
  }

  function stopTyping() {
    if (typingResetRef.current) {
      window.clearTimeout(typingResetRef.current);
      typingResetRef.current = null;
    }
    typingSentRef.current = 0;
    const chatId = activeRef.current;
    if (chatId) {
      void invoke("send_typing", { chatId, isTyping: false }).catch(() => undefined);
    }
  }

  async function sendText(body: string): Promise<boolean> {
    const chatId = activeRef.current;
    if (!chatId) return false;
    const replyId = replyTo?.id ?? null;
    try {
      await invoke<MessageView>("send_text", {
        chatId,
        body,
        replyToMessageId: replyId,
      });
      setReplyTo(null);
      stopTyping();
      await reloadChat(chatId);
      await refreshChats();
      return true;
    } catch (err) {
      setError(errorMessage(err));
      return false;
    }
  }

  async function sendMedia(items: PendingMedia[], caption: string): Promise<boolean> {
    const chatId = activeRef.current;
    if (!chatId || items.length === 0) return false;
    setBusy(true);
    setError(null);
    try {
      for (const entry of planMedia(items, caption, replyTo?.id)) {
        const { item } = entry;
        // The signed node profile may be stale; photos can also shrink locally.
        const limit = pinnedNode?.policies?.max_upload_mb;
        if (limit && item.kind === "file" && item.file.size >= limit * 1024 ** 2) {
          setWarning(tr("App35", { v0: limit }));
        }
        const data = await fileToBase64(item.file);
        pendingAttachment.current = { chatId, item };
        await invoke<MessageView>("send_media", {
          chatId,
          kind: item.kind,
          filename: item.file.name || "media",
          mime: item.file.type || "application/octet-stream",
          dataB64: data,
          durationMs: item.durationMs ?? null,
          caption: entry.caption,
          albumId: entry.albumId,
          replyTo: entry.replyTo,
        });
        if (pendingAttachment.current?.item === item) item.onQueued?.();
        pendingAttachment.current = null;
      }
      setReplyTo(null);
      stopTyping();
      await reloadChat(chatId);
      await refreshChats();
      await refreshStorage();
      return true;
    } catch (err) {
      // A user-cancelled upload is not an error worth a banner.
      if (!errorMessage(err).includes(tr("App36"))) setError(errorMessage(err));
      return false;
    } finally {
      pendingAttachment.current = null;
      setBusy(false);
    }
  }

  async function reactTo(message: MessageView, emoji: string) {
    try {
      const reactions = await invoke<ReactionDto[]>("toggle_reaction", {
        messageId: message.id,
        emoji,
      });
      setMessages((current) =>
        current.map((item) => (item.id === message.id ? { ...item, reactions } : item)),
      );
      setComments((current) =>
        current.map((item) => (item.id === message.id ? { ...item, reactions } : item)),
      );
      setCommentsTarget((current) =>
        current && current.id === message.id ? { ...current, reactions } : current,
      );
    } catch (err) {
      setError(errorMessage(err));
    }
  }

  async function deleteMessage(message: MessageView, forEveryone: boolean) {
    try {
      await invoke("delete_message", { messageId: message.id, forEveryone });
      setMessages((current) => current.filter((item) => item.id !== message.id));
      setComments((current) => current.filter((item) => item.id !== message.id));
      if (replyTo?.id === message.id) setReplyTo(null);
      await refreshChats();
      await refreshStorage();
    } catch (err) {
      setError(errorMessage(err));
    }
  }

  async function saveEdit(body: string) {
    if (!editTarget) return;
    setBusy(true);
    try {
      await invoke<MessageView>("edit_message", { messageId: editTarget.id, body });
      setEditTarget(null);
      await reloadChat(editTarget.chat_id).catch(() => undefined);
      await refreshChats();
    } catch (err) {
      setError(errorMessage(err));
    } finally {
      setBusy(false);
    }
  }

  async function exportMedia(message: MessageView) {
    // An attachment already follows the card's state machine. “Сохранить” must
    // not run the old cache export (a deferred file has no cache copy) and must
    // never pull the blob twice: reuse the saved copy, or download it once.
    if (message.media_kind === "file") {
      if (message.file_downloaded) {
        handleFileAction(message, platformSecondAction(filePlatform).action);
      } else {
        void downloadFile(message);
      }
      return;
    }
    try {
      const path = await invoke<string>("export_cached_media", {
        messageId: message.id,
        suggestedName: message.media_name ?? "",
      });
      setWarning(tr("App37", { v0: path }));
    } catch (err) {
      setError(errorMessage(err));
    }
  }

  async function toggleProtect(message: MessageView, next: boolean) {
    try {
      setStats(
        await invoke<StorageStats>("set_media_protected", {
          messageId: message.id,
          protected: next,
        }),
      );
      await reloadChat(message.chat_id);
    } catch (err) {
      setError(errorMessage(err));
    }
  }

  async function downloadDeferred(message: MessageView) {
    const id = message.id;
    const status = await runDeferredDownload(
      downloadingRef.current, id, message.media_size ?? 0,
      () => invoke("download_deferred_media", { messageId: id }),
      state => setFileDownloads(current => {
        const next = { ...current };
        if (state) next[id] = state;
        else delete next[id];
        return next;
      }),
    );
    if (!status || message.chat_id !== activeRef.current) return;
    // Keep the current history slice, including edits made during the transfer.
    const update = (list: MessageView[]) => list.map(item =>
      item.id === id ? { ...item, media_state: status } : item);
    setMessages(update);
    setComments(update);
    if (status === "local") loadMediaFor([{ ...message, media_state: status }]);
  }

  /** Stream one attachment to disk. Repeated taps are ignored, not queued. */
  async function downloadFile(message: MessageView) {
    const messageId = message.id;
    if (downloadingRef.current.has(messageId)) return;
    downloadingRef.current.add(messageId);
    cancelledDownloadsRef.current.delete(messageId);
    // Start the bar immediately; the first engine frame arrives a moment later.
    setFileDownloads((current) => ({
      ...current,
      [messageId]: {
        stage: "downloading",
        received: 0,
        total: message.media_size ?? 0,
      },
    }));
    try {
      await invoke("download_file_with_progress", { messageId });
    } catch (err) {
      if (cancelledDownloadsRef.current.delete(messageId)) return;
      // The engine already emitted the honest `failed` frame; keep it so the
      // card can show the reason and offer «Повторить».
      setFileDownloads((current) => ({
        ...current,
        [messageId]: {
          stage: "failed",
          received: current[messageId]?.received ?? 0,
          total: current[messageId]?.total ?? message.media_size ?? 0,
          error: errorMessage(err),
        },
      }));
    } finally {
      downloadingRef.current.delete(messageId);
      cancelledDownloadsRef.current.delete(messageId);
    }
  }

  function cancelFileDownload(message: MessageView) {
    cancelledDownloadsRef.current.add(message.id);
    void invoke("cancel_file_download", { messageId: message.id }).catch(() => undefined);
    setFileDownloads((current) => {
      if (!(message.id in current)) return current;
      const next = { ...current };
      delete next[message.id];
      return next;
    });
  }

  /** Opens the local copy only. A missing file flips the card back to «Скачать». */
  async function openDownloadedFile(message: MessageView) {
    try {
      await invoke("open_downloaded_file", { messageId: message.id });
    } catch (err) {
      setError(errorMessage(err));
      await reloadChat(message.chat_id).catch(() => undefined);
    }
  }

  async function revealDownloadedFile(message: MessageView) {
    try {
      await invoke("reveal_downloaded_file", { messageId: message.id });
    } catch (err) {
      setError(errorMessage(err));
      await reloadChat(message.chat_id).catch(() => undefined);
    }
  }

  async function shareDownloadedFile(message: MessageView) {
    try {
      await invoke("share_downloaded_file", { messageId: message.id });
    } catch (err) {
      setError(errorMessage(err));
      await reloadChat(message.chat_id).catch(() => undefined);
    }
  }

  /** Browser «Сохранить»: the cached blob goes straight to the Downloads folder. */
  async function saveDownloadedFile(message: MessageView) {
    try {
      await invoke("save_downloaded_file", { messageId: message.id });
    } catch (err) {
      setError(errorMessage(err));
      await reloadChat(message.chat_id).catch(() => undefined);
    }
  }

  function handleFileAction(message: MessageView, action: FileAction) {
    switch (action) {
      case "download":
        void downloadFile(message);
        break;
      case "cancel_download":
        cancelFileDownload(message);
        break;
      case "cancel_upload":
        void invoke<boolean>("cancel_upload", { messageId: message.id }).catch(() => false);
        break;
      case "resume_upload":
        setUploads((current) => ({
          ...current,
          [message.id]: {
            ...(current[message.id] ?? { sent: 0, total: 0 }),
            stage: "uploading",
          } as UploadState,
        }));
        void invoke<MessageView>("resume_upload", { messageId: message.id }).catch((err) =>
          setError(errorMessage(err)),
        );
        break;
      case "open":
        void openDownloadedFile(message);
        break;
      case "reveal":
        void revealDownloadedFile(message);
        break;
      case "share":
        void shareDownloadedFile(message);
        break;
      case "save":
        void saveDownloadedFile(message);
        break;
    }
  }

  async function forwardMessage(message: MessageView, targetChatId: string) {
    try {
      await invoke("forward_message", {
        messageId: message.id,
        targetChatId,
      });
      setForwardTarget(null);
      await refreshChats();
      setWarning(tr("App38"));
    } catch (err) {
      setError(errorMessage(err));
    }
  }

  async function pinMessage(message: MessageView) {
    try {
      await invoke("pin_message", { chatId: message.chat_id, messageId: message.id });
      await refreshChats();
    } catch (err) {
      setError(errorMessage(err));
    }
  }

  async function unpinMessage() {
    const chatId = activeRef.current;
    if (!chatId) return;
    try {
      await invoke("unpin_message", { chatId });
      await refreshChats();
    } catch (err) {
      setError(errorMessage(err));
    }
  }

  async function toggleMuteChat() {
    if (!activeChat) return;
    try {
      await invoke("set_chat_muted", { chatId: activeChat.id, muted: !activeChat.muted });
      await refreshChats();
    } catch (err) {
      setError(errorMessage(err));
    }
  }

  function saveDraft(value: string) {
    const chatId = activeRef.current;
    if (!chatId) return;
    const draft = value.trim() ? value : null;
    // Typing does not change the chat list until the debounce lands, and the
    // common case is “same draft again”. Keeping the previous array identity
    // stops a full App render on every keystroke burst.
    setChats((current) => {
      const target = current.find((chat) => chat.id === chatId);
      if (!target || target.draft === draft) return current;
      return current.map((chat) => (chat.id === chatId ? { ...chat, draft } : chat));
    });
    void invoke("save_chat_draft", { chatId, draft }).catch(() => undefined);
  }

  async function uploadMyAvatar(file: File) {
    try {
      const dataB64 = await prepareAvatar(file);
      await invoke<AvatarUploadResponse>("upload_my_avatar", { dataB64 });
      setWarning(tr("App39"));
    } catch (err) {
      setError(errorMessage(err));
    }
  }

  async function removeMyAvatar() {
    try {
      await invoke("delete_my_avatar");
      setWarning(tr("App40"));
    } catch (err) {
      setError(errorMessage(err));
    }
  }

  async function uploadChatAvatar(file: File, chatIdArg?: string): Promise<boolean> {
    const chatId = chatIdArg ?? activeRef.current;
    if (!chatId) return false;
    try {
      const dataB64 = await prepareAvatar(file);
      await invoke<AvatarUploadResponse>("upload_chat_avatar", { chatId, dataB64 });
      await refreshChats();
      setWarning(tr("App41"));
      return true;
    } catch (err) {
      setError(errorMessage(err));
      return false;
    }
  }

  async function removeChatAvatar(chatIdArg?: string): Promise<boolean> {
    const chatId = chatIdArg ?? activeRef.current;
    if (!chatId) return false;
    try {
      await invoke("delete_chat_avatar", { chatId });
      await refreshChats();
      setWarning(tr("App42"));
      return true;
    } catch (err) {
      setError(errorMessage(err));
      return false;
    }
  }

  async function refreshE2e() {
    const chatId = activeRef.current;
    if (!chatId) return;
    try {
      const info = await invoke<ChatE2eInfo>("chat_e2e_info", { chatId });
      if (activeRef.current === chatId) setE2eInfo(info);
    } catch {
      /* keep the previous snapshot */
    }
  }

  async function renameChat(title: string) {
    if (!activeRef.current) return;
    setBusy(true);
    try {
      await invoke<Chat>("rename_chat", { chatId: activeRef.current, title });
      await refreshChats();
      await refreshE2e();
    } catch (err) {
      setError(errorMessage(err));
    } finally {
      setBusy(false);
    }
  }

  async function kickMember(userId: string) {
    if (!activeRef.current) return;
    setBusy(true);
    try {
      await invoke("kick_member", { chatId: activeRef.current, userId });
      await refreshE2e();
      await refreshChats();
    } catch (err) {
      setError(errorMessage(err));
    } finally {
      setBusy(false);
    }
  }

  async function setMemberRole(userId: string, role: ChatMemberRole) {
    if (!activeRef.current) return;
    setBusy(true);
    try {
      await invoke("set_member_role", { chatId: activeRef.current, userId, role });
      await refreshE2e();
      await refreshChats();
    } catch (err) {
      setError(errorMessage(err));
    } finally {
      setBusy(false);
    }
  }

  async function leaveGroup() {
    if (!activeRef.current) return;
    setBusy(true);
    try {
      await invoke("leave_group", { chatId: activeRef.current });
      setGroupInfoOpen(false);
      setActiveId(null);
      setMessages([]);
      setE2eInfo(null);
      await refreshChats();
      await refreshStorage();
    } catch (err) {
      setError(errorMessage(err));
    } finally {
      setBusy(false);
    }
  }

  /** Monotonic token so a slow jump cannot steal the view from a newer one. */

  /**
   * One “jump to message” for every entry point: a search hit (in-chat or
   * global), the pinned bar, a reply quote and the chat-info media tabs.
   *
   * The target may be far older than the newest 500 rows the feed normally
   * shows, so `open_chat_at` reads a window centred on it instead of reusing
   * the current slice. A channel comment never appears in the feed at all, so
   * it is routed to `ChannelComments` for its root post and the thread is
   * scrolled to the comment itself.
   */
  async function jumpToMessage(chatId: string, messageId: string) {
    const token = ++jumpTokenRef.current;
    // A jump is a switch of its own: it must invalidate a debounced reload of
    // the chat that was open before, or that reload would replace the window
    // centred on the target with the compact tail.
    switchGuardRef.current?.begin();
    chatReloadDebouncerRef.current?.cancel("active");
    cancelMediaQueue();
    setScreen("chats");
    setGroupInfoOpen(false);
    setChatInfoOpen(false);
    setLightbox(null);
    setReplyTo(null);
    setEditTarget(null);
    setSearchOpen(false);
    setSearchQuery("");
    setSearchHits([]);
    setHighlightId(null);
    setCommentsHighlightId(null);
    commentsTargetRef.current = null;
    setCommentsTarget(null);
    setComments([]);
    dismissDesktopToastsForChat(chatId);
    markFeedDetached(false);

    let location: MessageLocation | null = null;
    try {
      location = await invoke<MessageLocation | null>("message_location", { messageId });
    } catch {
      location = null;
    }
    if (jumpTokenRef.current !== token) return;
    const targetChatId = location?.chat_id ?? chatId;
    const threadId = location?.thread_root_id ?? null;
    activeRef.current = targetChatId;
    setActiveId(targetChatId);

    /** Remember whether this jump window ends before the chat's tail.
     * `open_chat_at` keeps `JUMP_AFTER` rows below the target, so a window cut
     * at that budget leaves newer messages out; the chat cursor confirms it for
     * chats the list already knows. */
    const markJumpTail = (slice: MessageView[], targetId: string) => {
      const lastSeq =
        chatsRef.current.find((item) => item.id === targetChatId)?.last_seq ?? 0;
      markFeedDetached(
        jumpDetachedFromTail(slice, targetId) &&
          (lastSeq <= 0 || isDetachedFromTail(slice, lastSeq)),
      );
    };

    try {
      if (threadId) {
        // A comment: open the channel at its post, then the thread page that
        // ends with the comment (`before_seq = seq + 1` keeps it inside).
        const feed = await invoke<MessageView[]>("open_chat_at", {
          chatId: targetChatId,
          messageId: threadId,
        });
        if (jumpTokenRef.current !== token) return;
        setMessages(feed);
        markJumpTail(feed, threadId);
        await loadMediaFor(feed);
        if (jumpTokenRef.current !== token) return;
        const post = feed.find((message) => message.id === threadId);
        if (!post || !location) {
          setError(tr("App43"));
          return;
        }
        setCommentsHighlightId(messageId);
        openComments(post, commentBeforeSeq(location.seq));
        await refreshChats();
        return;
      }

      // Set the highlight *before* the list lands: the layout effect then
      // unpins the feed at once, so the “newest 500” render cannot snap to the
      // bottom and flash before the target appears.
      setHighlightId(messageId);
      const list = await invoke<MessageView[]>("open_chat_at", {
        chatId: targetChatId,
        messageId,
      });
      if (jumpTokenRef.current !== token) return;
      setMessages(list);
      markJumpTail(list, messageId);
      await loadMediaFor(list);
      if (jumpTokenRef.current !== token) return;
      if (!list.some((message) => message.id === messageId)) {
        setHighlightId(null);
        setError(tr("App43"));
      }
      try {
        setE2eInfo(await invoke<ChatE2eInfo>("chat_e2e_info", { chatId: targetChatId }));
      } catch {
        setE2eInfo(null);
      }
      await refreshChats();
    } catch (err) {
      setHighlightId(null);
      setError(errorMessage(err));
    }
  }

  function jumpToSearchHit(hit: SearchHit) {
    void jumpToMessage(hit.chat_id, hit.message_id);
  }

  const globalSearch = useCallback(
    async (query: string) =>
      invoke<SearchHit[]>("search_messages", { chatId: null, query, limit: 200 }),
    [],
  );

  function changeTheme(next: Theme) {
    setTheme(next);
    void invoke("set_setting", { key: "theme", value: next }).catch(() => undefined);
  }

  function changeNotifySound(enabled: boolean) {
    setNotifySound(enabled);
    void invoke("set_setting", { key: "notify_sound", value: enabled ? "1" : "0" }).catch(
      () => undefined,
    );
  }

  function changeNotifyShowText(enabled: boolean) {
    setNotifyShowText(enabled);
    // Keep the legacy key in sync so an older build still respects the choice.
    void invoke("set_setting", { key: "notify_show_preview", value: enabled ? "1" : "0" }).catch(
      () => undefined,
    );
    void invoke("set_setting", { key: "notify_show_text", value: enabled ? "1" : "0" }).catch(
      () => undefined,
    );
  }

  function changeDesktopToast(enabled: boolean) {
    setDesktopToastEnabled(enabled);
    void invoke("set_setting", {
      key: "desktop_toast_enabled",
      value: enabled ? "1" : "0",
    }).catch(() => undefined);
  }

  async function openGroupInfo() {
    setGroupInfoOpen(true);
    await refreshE2e();
  }

  async function openChatInfo() {
    setChatInfoOpen(true);
    await refreshE2e();
  }

  // -- channel comments ------------------------------------------------------

  /**
   * Open the comment thread of one post. `beforeSeq` pages the window further
   * back: a jump passes the target comment's `seq + 1`, so a comment older than
   * the newest page still arrives (the relay keeps `seq < before_seq`).
   */
  function openComments(post: MessageView, beforeSeq: number | null = null) {
    commentsTargetRef.current = post;
    setCommentsTarget(post);
    setComments([]);
    setCommentsHasMore(false);
    setCommentsLoading(true);
    if (beforeSeq === null) setCommentsHighlightId(null);
    void (async () => {
      try {
        const list = await invoke<MessageView[]>("get_post_comments", {
          chatId: post.chat_id,
          postId: post.id,
          beforeSeq,
        });
        if (commentsTargetRef.current?.id !== post.id) return;
        setComments(list);
        setCommentsHasMore(list.length >= 200);
        await loadMediaFor([post, ...list]);
      } catch (err) {
        setError(errorMessage(err));
      } finally {
        setCommentsLoading(false);
      }
    })();
  }

  function closeComments() {
    commentsTargetRef.current = null;
    setCommentsTarget(null);
    setComments([]);
    setCommentsHasMore(false);
    setCommentsLoading(false);
    setCommentsLoadingMore(false);
    setCommentsHighlightId(null);
  }

  function loadOlderComments() {
    const post = commentsTargetRef.current;
    if (!post || commentsLoadingMore) return;
    const oldestSeq = comments[0]?.seq;
    if (!oldestSeq) {
      setCommentsHasMore(false);
      return;
    }
    setCommentsLoadingMore(true);
    void (async () => {
      try {
        const list = await invoke<MessageView[]>("get_post_comments", {
          chatId: post.chat_id,
          postId: post.id,
          beforeSeq: oldestSeq,
        });
        if (commentsTargetRef.current?.id !== post.id) return;
        if (list.length === 0) {
          setCommentsHasMore(false);
          return;
        }
        setComments((current) => {
          const seen = new Set(current.map((item) => item.id));
          return [...list.filter((item) => !seen.has(item.id)), ...current];
        });
        setCommentsHasMore(list.length >= 200);
        await loadMediaFor(list);
      } catch (err) {
        setError(errorMessage(err));
      } finally {
        setCommentsLoadingMore(false);
      }
    })();
  }

  async function sendCommentText(body: string): Promise<boolean> {
    const post = commentsTargetRef.current;
    if (!post) return false;
    try {
      const created = await invoke<MessageView>("send_post_comment", {
        chatId: post.chat_id,
        postId: post.id,
        body,
      });
      setComments((current) => mergeComment(current, created));
      if (created.media_state === "local") void loadMediaFor([created]);
      return true;
    } catch (err) {
      setError(errorMessage(err));
      return false;
    }
  }

  async function sendCommentMedia(files: File[], caption: string): Promise<boolean> {
    const post = commentsTargetRef.current;
    if (!post || files.length === 0) return false;
    try {
      const items = files.map(file => {
        const type = file.type || "application/octet-stream";
        const kind = mediaKindForFile(file);
        return { file, type, kind };
      });
      for (const entry of planMedia(items, caption)) {
        const {file, type, kind} = entry.item;
        const data = await fileToBase64(file);
        const created = await invoke<MessageView>("send_post_comment_media", {
          chatId: post.chat_id,
          postId: post.id,
          kind,
          filename: file.name || "media",
          mime: type,
          dataB64: data,
          caption: entry.caption,
          albumId: entry.albumId,
        });
        setComments((current) => mergeComment(current, created));
      }
      return true;
    } catch (err) {
      if (!errorMessage(err).includes(tr("App36"))) setError(errorMessage(err));
      return false;
    }
  }

  async function updateChannelComments(enabled: boolean) {
    const chatId = activeRef.current;
    if (!chatId) return;
    try {
      await invoke<Chat>("update_channel_settings", { chatId, commentsEnabled: enabled });
      await refreshChats();
    } catch (err) {
      setError(errorMessage(err));
      throw err;
    }
  }

  async function saveChatDescription(description: string) {
    const chatId = activeRef.current;
    if (!chatId) return;
    try {
      await invoke<Chat>("update_chat_description", { chatId, description });
      await refreshChats();
      if (chatId === activeRef.current) await reloadChat(chatId);
    } catch (err) {
      setError(errorMessage(err));
      throw err;
    }
  }

  async function saveProfile(displayName: string, bio: string) {
    try {
      const updated = await invoke<UserDto>("set_profile", {
        displayName,
        bio,
      });
      setMe(updated);
      await refreshChats();
    } catch (err) {
      setError(errorMessage(err));
      throw err;
    }
  }

  function startCall(kind: CallKind) {
    if (!activeChat || callCtl.call) return;
    const blocked = callBlockedReason(false, groupCallCtl.state !== "idle");
    if (blocked) {
      setWarning(blocked);
      return;
    }
    if (activeChat.kind === "direct" && activeChat.peer_id) {
      void callCtl.start(activeChat.id, kind, [activeChat.peer_id]);
    } else {
      setCallStartKind(kind);
      setCallStartOpen(true);
    }
  }

  /** Start a group call, or join the room that is already running in it. */
  async function startGroupCall() {
    const chat = activeChat;
    if (!chat || !chatSupportsGroupCall(chat)) return;
    const blocked = callBlockedReason(Boolean(callCtl.call), groupCallCtl.state !== "idle");
    if (blocked) {
      setWarning(blocked);
      return;
    }
    await groupCallCtl.join(chat.id);
  }

  // A node can only live on a desktop build; the same flag hides every entry
  // point on Android and in the PWA (`canRunLocalServer` is the single source).
  const desktopServer = canRunLocalServer();

  if (nodeConnectOpen) {
    return (
      <div className="app-frame">
        <WindowTitleBar />
        <NodeConnectScreen
          key={nodeConnectKey}
          initialLink={setupLink}
          initialUrl={nodeConnectSeed ?? pinnedNode?.url ?? null}
          initialError={nodeConnectNote}
          intro={nodeConnectIntro}
          pinned={pinnedNode}
          onClose={() => {
            if (nodeConnectSeed && nodeConnectSeed !== pinnedNode?.url) setInviteCode("");
            setNodeConnectOpen(false);
            setSetupLink(null);
            setNodeConnectNote(null);
            setNodeConnectIntro(null);
          }}
          onConnected={handleNodeConnected}
          onLocalServerChanged={handleLocalServerChanged}
        />
      </div>
    );
  }

  if (createServerOpen && !me) {
    return (
      <div className="app-frame">
        <WindowTitleBar />
        <CreateServerWizard
          desktop={desktopServer}
          onBack={() => setCreateServerOpen(false)}
          onConnectSetup={(raw, fromSsh) => {
            const link = parseSetupLink(raw);
            if (link) openNodeConnect({ ...link, fromSsh });
            else openNodeConnect(null);
          }}
          onConnectAddress={(url) => openNodeConnect(null, url)}
          onLocalServerChanged={handleLocalServerChanged}
        />
      </div>
    );
  }

  if (setupWizard && !me) {
    return (
      <div className="app-frame">
        <WindowTitleBar />
        <SetupWizard
          setup={{ url: setupWizard.url, nodeId: setupWizard.info.node_id, token: setupWizard.token }}
          nodeName={setupWizard.info.node_name}
          nodeUrl={setupWizard.url}
          fingerprint={setupWizard.info.fingerprint}
          busy={setupBusy}
          error={setupError}
          onSubmit={(values) => void doSetupClaim(values)}
          onBack={() => {
            setSetupError(null);
            openNodeConnect(null);
          }}
        />
      </div>
    );
  }

  // First run in the installed app: nothing is known yet — no session, no pinned
  // node. The PWA is served by its own node, so it keeps the login
  // form: its three cards would only offer it the node it is already on.
  if (nativeShell && !info && !pinnedNode) {
    return <div className="app-frame"><WindowTitleBar />{error && <div className="login-error">{error}</div>}</div>;
  }
  if (
    showStartScreen({
      nativeShell,
      booted: Boolean(info),
      loggedIn: Boolean(me),
      hasPinnedNode: Boolean(pinnedNode),
      hasInvite: Boolean(inviteCode && pinnedNode),
      setupWizardOpen: Boolean(setupWizard),
    })
  ) {
    const pick = (path: StartPath) => {
      if (path === "create") {
        setCreateServerOpen(true);
        return;
      }
      openNodeConnect(
        null,
        null,
        path === "invited"
          ? tr("App44")
          : null,
      );
    };
    return (
      <div className="app-frame">
        <WindowTitleBar />
        <StartScreen desktop={desktopServer} onPick={pick} onSetup={openNodeConnect} />
      </div>
    );
  }

  if (!me) {
    return (
      <div className="app-frame">
        <WindowTitleBar />
        <LoginScreen
        mode={authMode}
        loginName={loginName}
        password={loginPassword}
        confirmPassword={confirmPassword}
        displayName={displayName}
        inviteCode={inviteCode}
        inviteRequired={inviteRequired}
        inviteCheck={inviteCheck}
        nodeName={pinnedNode?.nodeName ?? null}
        nodeId={pinnedNode?.nodeId ?? null}
        nodeFingerprint={pinnedNode?.fingerprint ?? null}
        branding={pinnedNode?.branding}
        nodeUrl={pinnedNode?.url}
        policies={pinnedNode?.policies}
        legal={pinnedNode?.legal}
        checks={checks}
        onLegalAccepted={setChecks}
        registrationClosed={pinnedNode?.policies?.registration_mode === "closed"}
        onChangeNode={() => openNodeConnect(null)}
        onLocalServerChanged={handleLocalServerChanged}
        busy={busy}
        error={error}
        twoFactor={twoFactorChallenge !== null}
        twoFactorCode={twoFactorCode}
        onMode={(next) => {
          setAuthMode(next);
          setError(null);
        }}
        onLoginName={setLoginName}
        onPassword={setLoginPassword}
        onConfirmPassword={setConfirmPassword}
        onDisplayName={setDisplayName}
        onInviteCode={setInviteCode}
        onSubmit={doLogin}
        onTwoFactorCode={setTwoFactorCode}
        onTwoFactorSubmit={doTwoFactor}
        onTwoFactorCancel={() => {
          setTwoFactorChallenge(null);
          setTwoFactorCode("");
          setError(null);
        }}
        onForgotPassword={() => {
          setError(null);
          setForgotOpen(true);
        }}
        />
        <Suspense fallback={null}>
          <ForgotPasswordModal
            open={forgotOpen}
            initialUsername={loginName}
            onClose={() => setForgotOpen(false)}
            onRecovered={async (result: RecoveryResultUi) => {
              await finishLogin(result.user);
            }}
          />
        </Suspense>
        {updateRelease && (
          <UpdateModal release={updateRelease} onSkip={() => void skipUpdateVersion()} />
        )}
      </div>
    );
  }

  return (
    <div
      className={`app-frame ${activeId || screen === "settings" ? "show-main" : ""}`}
    >
      <WindowTitleBar />
      {!legalBannerDismissed && (
        <LegalAcceptanceBanner
          legal={pinnedNode?.legal}
          acceptedVersion={me.legal_accepted_version}
          base={pinnedNode?.url}
          onAccepted={(user) => {
            setMe(user);
            setLegalBannerDismissed(true);
          }}
          onDismiss={() => setLegalBannerDismissed(true)}
        />
      )}
      <div className={`app ${activeId || screen === "settings" ? "show-main" : ""} ${screen === "settings" ? "settings-open" : ""}`}>
        <Sidebar
          me={me}
          online={online}
          connectionState={connectionState}
          home={home && online}
          chats={chats}
          activeId={activeId}
          busy={busy}
          typingByChat={typingByChat}
          invites={invites}
          composeSignal={composeSignal}
          onSelect={(chatId) => void openChat(chatId)}
          onCreateChat={doCreateChat}
          onDirectorySearch={searchDirectory}
          onCreateGroup={() => setGroupOpen(true)}
          onCreateSaved={doCreateSaved}
          onAcceptInvite={acceptInvite}
          onDeclineInvite={declineInvite}
          blockedIds={blockedIds}
          onChatAction={(id, chat) => void runChatAction(id, chat)}
          onSettings={() => { setShowUpdates(false); setScreen(screen === "settings" ? "chats" : "settings"); }}
          onSearch={globalSearch}
          onJumpToHit={(hit) => void jumpToSearchHit(hit)}
        />

        <main className="main">
          {screen === "settings" ? (
            <Suspense fallback={<div className="screen-fallback" />}>
              <SettingsScreen
              showUpdates={showUpdates}
              backRef={settingsBack}
              stats={stats}
              limits={limits}
              me={me}
              node={pinnedNode}
              onChangeNode={() => void changeNode()}
              onSetup={openNodeConnect}
              theme={theme}
              notifySound={notifySound}
              notifyShowText={notifyShowText}
              desktopToastEnabled={desktopToastEnabled}
              onTheme={changeTheme}
              onNotify={changeNotifySound}
              onNotifyShowText={changeNotifyShowText}
              onDesktopToast={changeDesktopToast}
              onAvatarUpload={(file) => void uploadMyAvatar(file)}
              onAvatarDelete={() => void removeMyAvatar()}
              onSaveProfile={saveProfile}
              onPerkUpdate={user => {
                if (meRef.current?.id !== user.id) return;
                setMe(user);
                setE2eInfo(info => info && ({
                  ...info,
                  members: info.members.map(member => member.user_id === user.id ? {
                    ...member, perk_tier: user.perk_tier, perk_expires_at: user.perk_expires_at,
                  } : member),
                }));
              }}
              onReadReceipts={(enabled) => void changeReadReceipts(enabled)}
              onLogout={doLogout}
              onBlockedChanged={() => void refreshBlocked()}
              onBack={() => setScreen("chats")}
              onLimit={async (bytes) => {
                try {
                  setStats(await invoke<StorageStats>("set_cache_limit", { bytes }));
                  if (activeId) await reloadChat(activeId);
                  await refreshChats();
                } catch (err) {
                  setError(errorMessage(err));
                }
              }}
              onClear={async () => {
                try {
                  setStats(await invoke<StorageStats>("clear_cache"));
                  if (activeId) await reloadChat(activeId);
                } catch (err) {
                  setError(errorMessage(err));
                }
              }}
              onClearFiltered={async (chatId, types, includeProtected) => {
                try {
                  setStats(
                    await invoke<StorageStats>("clear_cache_filtered", {
                      chatId,
                      types,
                      includeProtected,
                    }),
                  );
                  if (activeId) await reloadChat(activeId);
                  await refreshChats();
                } catch (err) {
                  setError(errorMessage(err));
                }
              }}
            />
            </Suspense>
          ) : activeChat ? (
            <>
              <ChatView
              chat={activeChat}
              uploadMiB={pinnedNode?.policies?.max_upload_mb}
              migrationNotice={
                migrationNotice?.chatId === activeChat.id
                  ? migrationNotice.newNodeName
                  : null
              }
              detachedFromTail={feedDetached}
              onReloadTail={reloadTail}
              meId={me.id}
              messages={messages}
              media={media}
              e2eInfo={e2eInfo}
              online={online}
              connectionState={connectionState}
              home={home && online}
              busy={busy}
              typingLabel={typingLabel}
              highlightId={highlightId}
              search={{
                open: searchOpen,
                query: searchQuery,
                hits: searchHits,
                allChats: searchAllChats,
                busy: searchBusy,
                onOpen: () => {
                  setSearchOpen(true);
                  setSearchHits([]);
                },
                onClose: () => {
                  setSearchOpen(false);
                  setSearchQuery("");
                  setSearchHits([]);
                },
                onQuery: setSearchQuery,
                onToggleAll: () => setSearchAllChats((value) => !value),
                onJump: (hit) => void jumpToSearchHit(hit),
              }}
              replyTo={replyTo}
              onBack={closeChat}
              onOpenGroupInfo={() => void openGroupInfo()}
              onOpenInfo={() => void openChatInfo()}
              onSendText={sendText}
              onSendMedia={sendMedia}
              onTyping={noteTyping}
              onOpenPhoto={(item) => {
                if (item.url) setLightbox(item);
              }}
              onError={(message) => setError(message)}
              onCallAudio={() => startCall("audio")}
              onCallVideo={() => startCall("video")}
              inCall={Boolean(callCtl.call) || groupCallCtl.state !== "idle"}
              groupCallCount={groupCallCtl.activeCalls[activeChat.id]?.length ?? 0}
              groupCallJoined={
                groupCallCtl.state !== "idle" && groupCallCtl.chatId === activeChat.id
              }
              groupCallState={groupCallCtl.state}
              onStartGroupCall={() => void startGroupCall()}
              onJoinGroupCall={() => void startGroupCall()}
              onAcceptRequest={() => acceptChatRequest(activeChat.id)}
              onDeclineRequest={(block) => declineChatRequest(activeChat.id, block)}
              onReply={(message) => setReplyTo(message)}
              onCancelReply={() => setReplyTo(null)}
              onEdit={(message) => setEditTarget(message)}
              onDelete={(message, forEveryone) => void deleteMessage(message, forEveryone)}
              onReact={(message, emoji) => void reactTo(message, emoji)}
              onExport={(message) => void exportMedia(message)}
              onToggleProtect={(message, next) => void toggleProtect(message, next)}
              onDownloadDeferred={(message) => void downloadDeferred(message)}
              onRequestUpdate={openUpdates}
              onPin={(message) => void pinMessage(message)}
              onUnpin={() => void unpinMessage()}
              onForward={(message) => setForwardTarget(message)}
              onToggleMute={() => void toggleMuteChat()}
              onSaveDraft={saveDraft}
              draft={activeChat.draft ?? ""}
              onOpenComments={openComments}
              onLoadOlder={loadOlderMessages}
              onMarkViews={markChannelViews}
              onUploadChatAvatar={(file) => void uploadChatAvatar(file)}
              onDeleteChatAvatar={() => void removeChatAvatar()}
              onJumpTo={(id) => void jumpToMessage(activeChat.id, id)}
              uploads={uploads}
              fileTransfers={fileTransfers}
              filePlatform={filePlatform}
              onFileAction={handleFileAction}
              onCancelUpload={(message) =>
                void invoke<boolean>("cancel_upload", { messageId: message.id }).catch(() => false)
              }
              onResumeUpload={(message) => {
                setUploads((current) => ({
                  ...current,
                  [message.id]: {
                    ...(current[message.id] ?? { sent: 0, total: 0 }),
                    stage: "uploading",
                  } as UploadState,
                }));
                void invoke<MessageView>("resume_upload", { messageId: message.id }).catch((err) =>
                  setError(errorMessage(err)),
                );
              }}
            />
            {commentsPost && (
              <ChannelComments
                chat={activeChat}
                post={commentsPost}
                media={media[commentsPost.id]}
                album={postAlbum}
                albumMedia={media}
                albumUploads={uploads}
                onDownloadDeferred={(message) => void downloadDeferred(message)}
                onExport={(message) => void exportMedia(message)}
                onForward={setForwardTarget}
                comments={comments}
                highlightId={commentsHighlightId}
                meId={me.id}
                names={commentAuthors}
                loading={commentsLoading}
                loadingMore={commentsLoadingMore}
                hasMore={commentsHasMore}
                fileTransfers={fileTransfers}
                onClose={closeComments}
                onLoadOlder={loadOlderComments}
                onSendText={sendCommentText}
                onSendMedia={sendCommentMedia}
                onReact={(message, emoji) => void reactTo(message, emoji)}
                onDelete={(message, forEveryone) => void deleteMessage(message, forEveryone)}
                onOpenPhoto={(item) => {
                  if (item.url) setLightbox(item);
                }}
                onFileAction={(message, action) => void handleFileAction(message, action)}
              />
            )}
            </>
          ) : (
            <div className="placeholder">
              <div className="placeholder-card">
                <BrandLogo size={56} className="placeholder-logo" />
                <h2 className="placeholder-title">{tr("App45")}</h2>
                <p className="placeholder-sub">
                  {tr("App46")}
                </p>
                <span className="placeholder-secure">
                  <Icon name="lock" size={13} /> {tr("App47")}
                </span>
                <button
                  type="button"
                  className="placeholder-action"
                  onClick={() => setComposeSignal((value) => value + 1)}
                >
                  {tr("App48")}
                </button>
              </div>
            </div>
          )}

          {warning && !error && (
            <div className="toast notice" onClick={() => setWarning(null)}>
              {errorMessage(warning)}
            </div>
          )}

          <ErrorBanner message={error} revision={errorRevision} onClose={() => setError(null)} />
        </main>
      </div>

      <Suspense fallback={null}>
        <CreateGroupModal
          open={groupOpen}
          busy={busy}
          onClose={() => setGroupOpen(false)}
          onCreate={doCreateGroup}
        />
        <ChatInfoModal
          open={chatInfoOpen}
        chat={activeChat}
        info={e2eInfo}
        canEditDescription={
          Boolean(activeChat) &&
          (activeChat?.kind === "direct" || activeChat?.role === "admin")
        }
        inviteRevision={inviteRevision}
        busy={busy}
        onClose={() => setChatInfoOpen(false)}
        onSaveDescription={saveChatDescription}
        onJump={(id) => {
          if (!activeId) return;
          void jumpToMessage(activeId, id);
        }}
        blockedIds={blockedIds}
          onDisappearTtl={(ttl) => void changeDisappearTtl(ttl)}
          onToggleBlock={(userId) => void toggleBlockUser(userId)}
          onUploadChatAvatar={uploadChatAvatar}
          onDeleteChatAvatar={removeChatAvatar}
        />
      </Suspense>
      <GroupInfoModal
        open={groupInfoOpen}
        chat={activeChat}
        info={e2eInfo}
        meId={me.id}
        inviteRevision={inviteRevision}
        busy={busy}
        onClose={() => setGroupInfoOpen(false)}
        onRename={renameChat}
        onKick={kickMember}
        onSetRole={setMemberRole}
        onLeave={leaveGroup}
        onUpdateChannelSettings={updateChannelComments}
      />
      <EditMessageModal
        target={editTarget}
        busy={busy}
        onClose={() => setEditTarget(null)}
        onSave={saveEdit}
      />
      <Lightbox
        item={lightbox}
        onClose={() => setLightbox(null)}
        onExport={(message) => void exportMedia(message)}
        onToggleProtect={(message, next) => void toggleProtect(message, next)}
      />

      <ForwardModal
        message={forwardTarget}
        chats={chats}
        onClose={() => setForwardTarget(null)}
        onPick={(chatId) => {
          if (forwardTarget) void forwardMessage(forwardTarget, chatId);
        }}
      />

      <CallStartModal
        open={callStartOpen}
        busy={busy}
        chatTitle={activeChat?.title ?? tr("App49")}
        members={groupCallMembers}
        initialKind={callStartKind}
        onClose={() => setCallStartOpen(false)}
        onStart={async (kind, inviteeIds) => {
          setCallStartOpen(false);
          if (activeChat) await callCtl.start(activeChat.id, kind, inviteeIds);
        }}
      />

      {callCtl.call && callCtl.role === "incoming" && me && (
        <IncomingCallModal
          call={callCtl.call}
          meId={me.id}
          groupTitle={callIsGroup ? callChat?.title ?? null : null}
          onAccept={() => void callCtl.accept()}
          onDecline={() => void callCtl.decline()}
        />
      )}

      {callCtl.call && callCtl.role === "active" && me && (
        <CallOverlay
          call={callCtl.call}
          meId={me.id}
          title={callTitle}
          isGroup={Boolean(callIsGroup)}
          snapshot={callCtl.snapshot}
          minimized={callCtl.minimized}
          transport={callCtl.transport}
          serverUrl={info?.server_url ?? pinnedNode?.url}
          nativeSessionId={callCtl.nativeSessionId}
          onExpand={callCtl.expand}
          onMinimize={callCtl.minimize}
          onHangup={() => void callCtl.hangup()}
          onEndCall={() => void callCtl.endCall()}
          onToggleMic={callCtl.toggleMic}
          onToggleCamera={callCtl.toggleCamera}
          onSwitchCamera={() => void callCtl.switchCamera()}
          onToggleScreen={() => void callCtl.toggleScreenShare()}
          audioDeviceId={callCtl.audioDeviceId}
          videoDeviceId={callCtl.videoDeviceId}
          speakerDeviceId={callCtl.speakerDeviceId}
          onSelectAudioDevice={(id) => void callCtl.setAudioDevice(id)}
          onSelectVideoDevice={(id) => void callCtl.setVideoDevice(id)}
          onSelectSpeakerDevice={callCtl.setSpeakerDevice}
          onGetStats={callCtl.getStats}
          onRestartIce={() => void callCtl.restartIce()}
        />
      )}

      {groupCallCtl.state !== "idle" && (
        <GroupCallOverlay
          security={groupCallCtl.security}
          roomId={pinnedNode?.policies?.guest_calls_enabled === false ? null : groupCallCtl.chatId}
          serverUrl={info?.server_url}
          title={
            (groupCallCtl.chatId && chats.find((c) => c.id === groupCallCtl.chatId)?.title) ||
            activeChat?.title ||
            tr("App25")
          }
          meId={me.id}
          participants={groupCallCtl.participants}
          streams={groupCallCtl.streams}
          localStream={groupCallCtl.localStream}
          micOn={groupCallCtl.micOn}
          cameraOn={groupCallCtl.cameraOn}
          minimized={groupCallCtl.minimized}
          joining={groupCallCtl.state === "joining"}
          transport={groupCallCtl.transport}
          nativeSessionId={groupCallCtl.nativeSessionId}
          ownDeviceId={groupCallCtl.ownDeviceId}
          ownerNodeName={groupCallCtl.ownerNodeName}
          onToggleMic={groupCallCtl.toggleMic}
          onToggleCamera={() => void groupCallCtl.toggleCamera()}
          onToggleMinimize={groupCallCtl.toggleMinimize}
          onLeave={() => void groupCallCtl.leave()}
        />
      )}

      {groupCallCtl.error && (
        <div className="toast notice" onClick={groupCallCtl.clearError}>
          {groupCallCtl.error}
        </div>
      )}

      {callCtl.error && (
        <div className="toast notice" onClick={callCtl.clearError}>
          {callCtl.error}
        </div>
      )}

      {updateRelease && (
        <UpdateModal release={updateRelease} onSkip={() => void skipUpdateVersion()} />
      )}

      {me && !updateRelease && !pinLocked && !callCtl.call && groupCallCtl.state === "idle" && <FirstRunPermissions />}

      {pinLocked && <PinLockOverlay onUnlock={() => setPinLocked(false)} />}
    </div>
  );
}
