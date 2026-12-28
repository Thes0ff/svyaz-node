import { t as tr } from "../i18n.ts";
import { useCallback, useEffect, useLayoutEffect, useRef, useState } from "react";
import { commentsCountLabel } from "../channels";
import { formatTime } from "../format";
import { groupAlbums } from "../mediaAlbum";
import { menuCapabilities, menuSurface } from "../messageMenu";
import { centerScrollTop } from "../messageJump";
import { clearTextSelectionDeferred } from "../selection";
import type { ChatView, LoadedMedia, MessageView, UploadState } from "../types";
import type { FileAction, FileTransferView } from "../fileTransferState";
import Avatar from "./Avatar";
import Icon from "./Icon";
import type { LightboxItem } from "./Lightbox";
import { AlbumMosaic, FileCard } from "./MessageBubble";
import MessageActionMenu, { type ActionMenuTarget } from "./MessageActionMenu";
import RichText from "./RichText";
import { useMessageMenuGesture } from "./useMessageMenuGesture";

type RequestMenu = (
  m: MessageView,
  element: HTMLElement,
  point: { x: number; y: number } | null,
) => void;

/** Human label for the media attached to a post or comment. */
export function mediaLabel(message: MessageView): string {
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
      return message.media_name || tr("App7");
    default:
      return tr("ChannelComments223");
  }
}

function MediaLine({ message }: { message: MessageView }) {
  if (message.kind !== "media") return null;
  return (
    <div className="comments-media-line">
      <Icon name={message.media_kind === "photo" ? "image" : "paperclip"} size={15} />
      <span>{mediaLabel(message)}</span>
    </div>
  );
}

function PostCard({
  chat,
  post,
  media,
  fileTransfer,
  album,
  albumMedia,
  albumUploads,
  albumTransfers,
  onDownloadDeferred,
  onOpenPhoto,
  onRequestMenu,
  onFileAction,
}: {
  chat: ChatView;
  post: MessageView;
  media?: LoadedMedia;
  album?: MessageView[];
  albumMedia?: Record<string, LoadedMedia>;
  albumUploads?: Record<string, UploadState>;
  albumTransfers?: Record<string, FileTransferView>;
  fileTransfer?: FileTransferView;
  onDownloadDeferred?: (m: MessageView) => void;
  onOpenPhoto: (item: LightboxItem) => void;
  onRequestMenu: RequestMenu;
  onFileAction?: (m: MessageView, action: FileAction) => void;
}) {
  const gesture = useMessageMenuGesture(post, onRequestMenu);
  return (
    <article
      className="comments-post"
      onContextMenu={gesture.onContextMenu}
      onPointerDown={gesture.onPointerDown}
      onPointerMove={gesture.onPointerMove}
      onPointerUp={gesture.onPointerUp}
      onPointerCancel={gesture.onPointerCancel}
      onClickCapture={gesture.onClickCapture}
    >
      <div className="comments-post-author">
        <Avatar avatarId={chat.avatar_id} hash={chat.avatar_hash} name={chat.title} />
        <span className="comments-post-channel">{chat.title}</span>
      </div>
      {album && album.length > 1 ? (
        <AlbumMosaic
          items={album}
          mirror
          mediaById={albumMedia ?? (media ? { [post.id]: media } : {})}
          uploadsById={albumUploads ?? {}}
          transfersById={albumTransfers ?? {}}
          onOpenPhoto={onOpenPhoto}
          onDownloadDeferred={onDownloadDeferred ?? (() => undefined)}
          onRequestMenu={onRequestMenu}
        />
      ) : post.kind === "media" && media?.status === "local" && post.media_kind === "photo" && (
        <img className="comments-post-photo" src={media.url} alt={tr("ChannelComments224")} />
      )}
      {album?.length ? (album[0].body && <div className="comment-body"><RichText text={album[0].body} /></div>) : post.kind === "media" && post.media_kind === "file" ? (
        <FileCard m={post} view={fileTransfer} onAction={onFileAction} />
      ) : post.kind === "media" ? (
        <MediaLine message={post} />
      ) : post.body ? (
        <div className="comments-post-text">
          <RichText text={post.body} />
        </div>
      ) : null}
      <div className="comments-post-meta">
        <span className="channel-views">
          <Icon name="eye" size={14} />
          {post.views_count > 0 ? post.views_count : "—"}
        </span>
        {post.edited_at && <span className="edited-mark">{tr("ChannelComments225")}</span>}
        <span>{formatTime(post.created_at)}</span>
      </div>
    </article>
  );
}

function CommentRow({
  comment,
  album,
  albumMedia,
  albumUploads,
  albumTransfers,
  author,
  highlight,
  fileTransfer,
  onRequestMenu,
  onFileAction,
  onOpenPhoto,
  onDownloadDeferred,
}: {
  comment: MessageView;
  album?: MessageView[];
  albumMedia?: Record<string, LoadedMedia>;
  albumUploads?: Record<string, UploadState>;
  albumTransfers?: Record<string, FileTransferView>;
  author: string;
  highlight?: boolean;
  fileTransfer?: FileTransferView;
  onRequestMenu: RequestMenu;
  onFileAction?: (m: MessageView, action: FileAction) => void;
  onOpenPhoto: (item: LightboxItem) => void;
  onDownloadDeferred?: (m: MessageView) => void;
}) {
  const gesture = useMessageMenuGesture(comment, onRequestMenu);
  return (
    <div
      id={`msg-${comment.id}`}
      data-message-id={comment.id}
      className={`comment-row${comment.is_mine ? " mine" : ""}${highlight ? " highlight" : ""}`}
      onContextMenu={gesture.onContextMenu}
      onPointerDown={gesture.onPointerDown}
      onPointerMove={gesture.onPointerMove}
      onPointerUp={gesture.onPointerUp}
      onPointerCancel={gesture.onPointerCancel}
      onClickCapture={gesture.onClickCapture}
    >
      <div className="comment-head">
        <span className="comment-author">{author}</span>
        <span className="comment-time">
          {comment.edited_at ? tr("ChannelComments226") : ""}
          {formatTime(comment.created_at)}
        </span>
      </div>
      {album && album.length > 1 ? (
        <AlbumMosaic
          items={album}
          mediaById={albumMedia ?? {}}
          uploadsById={albumUploads ?? {}}
          transfersById={albumTransfers ?? {}}
          onOpenPhoto={onOpenPhoto}
          onDownloadDeferred={onDownloadDeferred ?? (() => undefined)}
          onRequestMenu={onRequestMenu}
        />
      ) : comment.kind === "media" && comment.media_kind === "file" ? (
        <FileCard m={comment} view={fileTransfer} onAction={onFileAction} />
      ) : (
        <MediaLine message={comment} />
      )}
      {comment.body && <div className="comment-body"><RichText text={comment.body} /></div>}
      {comment.status === "sending" && <span className="comment-pending">{tr("ChannelComments227")}</span>}
      {comment.status === "failed" && <span className="comment-pending failed">{tr("ChannelComments228")}</span>}
    </div>
  );
}

export default function ChannelComments({
  chat,
  post,
  media,
  album,
  albumMedia,
  albumUploads,
  onForward,
  onExport,
  comments,
  highlightId,
  meId,
  names,
  loading,
  loadingMore,
  hasMore,
  fileTransfers,
  onClose,
  onLoadOlder,
  onSendText,
  onSendMedia,
  onOpenPhoto,
  onDownloadDeferred,
  onFileAction,
  onReact,
  onDelete,
}: {
  chat: ChatView;
  post: MessageView;
  media?: LoadedMedia;
  album?: MessageView[];
  albumMedia?: Record<string, LoadedMedia>;
  albumUploads?: Record<string, UploadState>;
  onForward: (message: MessageView) => void;
  onExport: (message: MessageView) => void;
  comments: MessageView[];
  highlightId?: string | null;
  meId: string;
  names: Map<string, string>;
  loading: boolean;
  loadingMore: boolean;
  hasMore: boolean;
  fileTransfers?: Record<string, FileTransferView>;
  onClose: () => void;
  onLoadOlder: () => void;
  onSendText: (body: string) => Promise<boolean>;
  onSendMedia: (files: File[], caption: string) => Promise<boolean>;
  onOpenPhoto: (item: LightboxItem) => void;
  onDownloadDeferred?: (m: MessageView) => void;
  onFileAction?: (m: MessageView, action: FileAction) => void;
  onReact: (m: MessageView, emoji: string) => void;
  onDelete: (m: MessageView, forEveryone: boolean) => void;
}) {
  const [text, setText] = useState("");
  const [sending, setSending] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [actionTarget, setActionTarget] = useState<ActionMenuTarget | null>(null);
  const closeActionMenu = useCallback(() => setActionTarget(null), []);
  const listRef = useRef<HTMLDivElement | null>(null);
  // The jump target lives in a ref too: the retry loop must not be restarted by
  // a render, while the scroll effect needs the current value.
  const highlightRef = useRef<string | null>(null);
  highlightRef.current = highlightId ?? null;
  const fileRef = useRef<HTMLInputElement | null>(null);
  const count = Math.max(post.comments_count, comments.length);
  const disabled = !chat.comments_enabled;

  const requestMenu = useCallback<RequestMenu>(
    (m, element, point) => {
      const rect = element.getBoundingClientRect();
      let selectionText: string | null = null;
      if (point) {
        const selection = window.getSelection();
        const text = selection?.toString() ?? "";
        const anchor = selection?.anchorNode ?? null;
        if (text.trim() && anchor && element.contains(anchor)) selectionText = text;
      } else {
        clearTextSelectionDeferred();
      }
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
          isGroup: chat.kind === "group",
          isAdmin: chat.role === "admin",
          isChannelPost: !m.thread_root_id,
          isComment: Boolean(m.thread_root_id),
          isOfficial: Boolean(chat.is_official),
          canPin: false,
          pinned: false,
          hasBody:
            (m.kind === "text" && Boolean(m.body?.trim())) ||
            (m.kind === "media" && Boolean(m.body?.trim())),
          hasLocalMedia: m.kind === "media" && m.media_state === "local",
          mediaProtected: Boolean(m.media_protected),
          hasSelection: Boolean(selectionText),
          allowReply: false,
          allowEdit: false,
        }),
        meId,
        media: albumMedia?.[m.id],
        author: m.is_mine ? tr("App26") : names.get(m.sender_id) ?? tr("CallOverlay173"),
        selectionText,
      });
    },
    [chat.is_official, chat.kind, chat.role, meId, names, albumMedia],
  );

  useEffect(() => {
    setText("");
    setError(null);
    setSending(false);
  }, [post.id]);

  /** Centre one comment in the thread. `false` while the page is still loading. */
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

  // A jump to a comment (search hit) waits for the thread page: the comment is
  // not in the DOM until `get_post_comments` answers, so retry instead of a
  // single timer. Without a target the thread opens at its newest comment.
  useLayoutEffect(() => {
    if (!highlightId) return;
    let tries = 0;
    let timer: number | null = null;
    const attempt = () => {
      timer = null;
      if (highlightRef.current !== highlightId) return;
      if (centerOn(highlightId)) return;
      // The thread page may still be on the wire; keep retrying long enough for
      // a slow relay round-trip instead of giving up after one timer.
      if (tries++ < 100) timer = window.setTimeout(attempt, 100);
    };
    attempt();
    return () => {
      if (timer !== null) window.clearTimeout(timer);
    };
  }, [highlightId, comments.length, centerOn]);

  useEffect(() => {
    if (highlightRef.current) return;
    const el = listRef.current;
    if (el) el.scrollTop = el.scrollHeight;
  }, [comments.length]);

  useEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      if (event.key === "Escape") onClose();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [onClose]);

  async function submit() {
    const body = text.trim();
    if (!body || sending || disabled) return;
    setSending(true);
    setError(null);
    try {
      const ok = await onSendText(body);
      if (ok) setText("");
      else setError(tr("ChannelComments229"));
    } catch (err) {
      setError(String(err));
    } finally {
      setSending(false);
    }
  }

  async function attach(files: File[]) {
    if (files.length === 0 || sending || disabled) return;
    setSending(true);
    setError(null);
    try {
      const ok = await onSendMedia(files, text.trim());
      if (ok) setText("");
      else setError(tr("ChannelComments230"));
    } catch (err) {
      setError(String(err));
    } finally {
      setSending(false);
    }
  }

  return (
    <div className="comments-screen" role="dialog" aria-modal="true" aria-label={tr("ChannelComments231")}>
      <header className="comments-head">
        <button
          type="button"
          className="icon comments-back"
          onClick={onClose}
          aria-label={tr("ChannelComments232")}
        >
          <Icon name="chevron-left" size={22} />
        </button>
        <div className="comments-head-text">
          <span className="comments-title">{tr("ChannelComments231")}</span>
          <span className="comments-subtitle">{commentsCountLabel(count)}</span>
        </div>
        <button
          type="button"
          className="icon comments-close"
          onClick={onClose}
          aria-label={tr("ChannelComments233")}
        >
          <Icon name="x" size={20} />
        </button>
      </header>

      <div className="comments-scroll" ref={listRef}>
        <PostCard
          chat={chat}
          post={post}
          media={media}
          album={album}
          albumMedia={albumMedia}
          albumUploads={albumUploads}
          albumTransfers={fileTransfers}
          onDownloadDeferred={onDownloadDeferred}
          onOpenPhoto={onOpenPhoto}
          fileTransfer={fileTransfers?.[post.id]}
          onRequestMenu={requestMenu}
          onFileAction={onFileAction}
        />
        <div className="comments-divider" />
        {hasMore && (
          <button
            type="button"
            className="comments-more"
            onClick={onLoadOlder}
            disabled={loadingMore}
          >
            {loadingMore ? tr("ChannelComments234") : tr("ChannelComments235")}
          </button>
        )}
        {loading && comments.length === 0 ? (
          <div className="comments-empty muted">{tr("ChannelComments236")}</div>
        ) : comments.length === 0 ? (
          <div className="comments-empty muted">
            {disabled ? tr("ChannelComments237") : tr("ChannelComments238")}
          </div>
        ) : (
          groupAlbums(comments).map(({message: comment, album: commentAlbum}) => (
            <CommentRow
              key={comment.id}
              comment={comment}
              album={commentAlbum}
              albumMedia={albumMedia}
              albumUploads={albumUploads}
              albumTransfers={fileTransfers}
              author={
                comment.sender_id === meId
                  ? tr("App26")
                  : names.get(comment.sender_id) ?? tr("CallOverlay173")
              }
              fileTransfer={fileTransfers?.[comment.id]}
              highlight={highlightId === comment.id || commentAlbum?.some(m => m.id === highlightId)}
              onRequestMenu={requestMenu}
              onFileAction={onFileAction}
              onOpenPhoto={onOpenPhoto}
              onDownloadDeferred={onDownloadDeferred}
            />
          ))
        )}
        {(!album || album.length < 2) && post.kind === "media" && media?.status === "local" && (
          <button
            type="button"
            className="comments-post-open"
            onClick={() => {
              if (!media.url) return;
              onOpenPhoto({
                url: media.url,
                mime: post.media_mime ?? media.mime ?? null,
                size: post.media_size ?? media.size ?? null,
                message: post,
              });
            }}
          >
            {tr("ChannelComments239")}
          </button>
        )}
      </div>

      {disabled ? (
        <div className="comments-disabled">
          <Icon name="comment" size={16} /> {tr("ChannelComments237")}
        </div>
      ) : (
        <div className="comments-composer">
          <input
            ref={fileRef}
            type="file"
            multiple
            hidden
            onChange={(event) => {
              const files = Array.from(event.target.files ?? []);
              event.target.value = "";
              void attach(files);
            }}
          />
          <button
            type="button"
            className="icon comments-attach"
            title={tr("ChannelComments240")}
            aria-label={tr("ChannelComments240")}
            onClick={() => fileRef.current?.click()}
            disabled={sending}
          >
            <Icon name="paperclip" size={19} />
          </button>
          <textarea
            name="comment"
            rows={1}
            value={text}
            maxLength={4000}
            placeholder={tr("ChannelComments241")}
            onChange={(event) => setText(event.target.value)}
            onKeyDown={(event) => {
              if (event.key === "Enter" && !event.shiftKey) {
                event.preventDefault();
                void submit();
              }
            }}
          />
          <button
            type="button"
            className="comments-send"
            title={tr("ChannelComments242")}
            aria-label={tr("ChannelComments243")}
            onClick={() => void submit()}
            disabled={sending || !text.trim()}
          >
            <Icon name="send" size={19} />
          </button>
        </div>
      )}
      {error && <div className="comments-error">{error}</div>}

      {actionTarget && (
        <MessageActionMenu
          target={actionTarget}
          onClose={closeActionMenu}
          onReact={onReact}
          onForward={onForward}
          onExport={onExport}
          onDelete={onDelete}
        />
      )}
    </div>
  );
}
