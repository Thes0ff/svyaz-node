import { t as tr } from "../i18n.ts";
import {
  memo,
  useEffect,
  useRef,
} from "react";
import { claimPlayback, releasePlayback } from "../audio";
import { commentsFooterLabel, commentsFooterVisible } from "../channels";
import { resolveFileTransfer, type FileAction, type FileTransferView } from "../fileTransferState";
import { formatBytes, formatTime, senderColor as colorFor, systemText } from "../format";
import type { E2eMemberInfo, LoadedMedia, MessageView, UploadState } from "../types";
import PerkBadge from "./PerkBadge";
import { uploadHint, uploadLabel, uploadPercent } from "../uploadProgress";
import Avatar from "./Avatar";
import AudioFilePlayer from "./AudioFilePlayer";
import Icon, { type IconName } from "./Icon";
import type { LightboxItem } from "./Lightbox";
import RichText from "./RichText";
import { useMessageMenuGesture } from "./useMessageMenuGesture";
import VideoNotePlayer from "./VideoNotePlayer";
import VoicePlayer from "./VoicePlayer";

export interface ReplyPreview {
  author: string;
  text: string;
  mediaKind?: string | null;
}

function fileIcon(mime?: string | null): IconName {
  const m = (mime ?? "").toLowerCase();
  if (m.startsWith("image/")) return "image";
  if (m.startsWith("video/")) return "video";
  if (m.startsWith("audio/")) return "music";
  if (m.includes("zip") || m.includes("rar") || m.includes("7z")) return "archive";
  return "file";
}

function formatCallDuration(seconds: number): string {
  const total = Math.max(0, Math.round(seconds));
  const mm = Math.floor(total / 60);
  const ss = total % 60;
  return `${mm}:${String(ss).padStart(2, "0")}`;
}

function CallCard({ body }: { body: string | null }) {
  let kind = "audio";
  let outcome = "completed";
  let duration = 0;
  try {
    const parsed = JSON.parse(body ?? "{}") as {
      call_kind?: string;
      outcome?: string;
      duration_secs?: number;
    };
    kind = parsed.call_kind === "video" ? "video" : "audio";
    outcome = parsed.outcome ?? "completed";
    duration = Number(parsed.duration_secs ?? 0);
  } catch {
    /* fall through to the generic label */
  }
  const label =
    outcome === "missed"
      ? tr("MessageBubble780")
      : outcome === "declined"
        ? tr("MessageBubble781")
        : outcome === "cancelled"
          ? tr("MessageBubble782")
          : tr("GuestCall549");
  return (
    <div className={`call-card ${outcome === "missed" ? "missed" : ""}`}>
      <span className="call-card-icon">
        <Icon name={kind === "video" ? "video-cam" : "phone"} size={16} />
      </span>
      <span className="call-card-body">
        <span className="call-card-title">{label}</span>
        {duration > 0 && (
          <span className="call-card-duration">{formatCallDuration(duration)}</span>
        )}
      </span>
    </div>
  );
}

function MessageBubble({
  m,
  media,
  isGroup,
  senderName,
  senderAvatar,
  meId,
  peerReadSeq,
  highlight,
  replyPreview,
  onOpenPhoto,
  onReact,
  onJumpTo,
  onDownloadDeferred,
  onRequestUpdate,
  upload,
  fileTransfer,
  onFileAction,
  onCancelUpload,
  onResumeUpload,
  joined,
  isChannel,
  channelTitle,
  commentsEnabled,
  onOpenComments,
  onRequestMenu,
}: {
  joined?: boolean;
  m: MessageView;
  media?: LoadedMedia;
  isGroup: boolean;
  /** Render as a Telegram-style channel post (left aligned, views, comments). */
  isChannel?: boolean;
  channelTitle?: string;
  commentsEnabled?: boolean;
  onOpenComments?: (m: MessageView) => void;
  senderName?: string;
  senderAvatar?: E2eMemberInfo;
  meId: string;
  peerReadSeq?: number;
  highlight?: boolean;
  replyPreview?: ReplyPreview | null;
  onOpenPhoto: (item: LightboxItem) => void;
  onReact: (m: MessageView, emoji: string) => void;
  onJumpTo: (id: string) => void;
  onDownloadDeferred: (m: MessageView) => void;
  /** Open the shared chat-level menu (right-click / long-press). */
  onRequestMenu: (m: MessageView, element: HTMLElement, point: { x: number; y: number } | null) => void;
  onRequestUpdate: () => void;
  upload?: UploadState;
  /** Resolved attachment state machine for `media_kind === "file"`. */
  fileTransfer?: FileTransferView;
  onFileAction?: (m: MessageView, action: FileAction) => void;
  onCancelUpload?: (m: MessageView) => void;
  onResumeUpload?: (m: MessageView) => void;
}) {
  useSyncExternalStore(observeLanguage, currentLanguage, currentLanguage);
  const mine = m.is_mine;
  const channel = Boolean(isChannel);
  const layoutMine = mine && !channel;
  const gesture = useMessageMenuGesture(m, onRequestMenu);

  if (m.kind === "system") {
    return (
      <div className="system-msg" id={`msg-${m.id}`}>
        <span>{systemText(m.body)}</span>
      </div>
    );
  }

  const reactions = m.reactions ?? [];
  const isMedia = m.kind === "media";
  const directMedia =
    media?.status === "local" &&
    (m.media_kind === "photo" || m.media_kind === "video");
  const noteMedia = media?.status === "local" && m.media_kind === "video_note";
  const bubbleMods = `${directMedia ? " bubble-visual" : ""}${noteMedia ? " bubble-note" : ""}`;

  const foot = (
    <div className="bubble-foot">
      {channel && (
        <span className="channel-views" title={tr("MessageBubble783")}>
          <Icon name="eye" size={13} />
          <span>{m.views_count > 0 ? m.views_count : "—"}</span>
        </span>
      )}
      {m.edited_at && <span className="edited-mark" title={tr("MessageBubble784")}>{tr("MessageBubble785")}</span>}
      <span>{formatTime(m.created_at)}</span>
      {m.status === "ble_pending" && (
        <span title={tr("MessageBubble786")}>{tr("MessageBubble787")}</span>
      )}
      {mine && !channel && m.status !== "ble_pending" && (
        <span
          className={`status ${peerReadSeq && m.seq > 0 && peerReadSeq >= m.seq ? "read" : ""}`}
          title={peerReadSeq && m.seq > 0 && peerReadSeq >= m.seq ? tr("MessageBubble788") : tr("MessageBubble789")}
        >
          {m.status === "sending" ? (
            <Icon name="clock" size={12} />
          ) : m.status === "failed" ? (
            <Icon name="alert" size={12} />
          ) : peerReadSeq && m.seq > 0 && peerReadSeq >= m.seq ? (
            <Icon name="check-check" size={14} />
          ) : (
            <Icon name="check" size={13} />
          )}
        </span>
      )}
    </div>
  );

  return (
    <div
      className={`bubble-row ${layoutMine ? "mine" : "theirs"} ${highlight ? "highlight" : ""}${joined ? " joined" : ""}${channel ? " channel" : ""}`}
      id={`msg-${m.id}`}
      data-message-id={m.id}
    >
      <div className="bubble-stack">
        {channel && channelTitle && (
          <div className="sender-line channel-title-line">
            <Icon name="megaphone" size={14} />
            <span className="sender-name channel-name">
              {channelTitle}
            </span>
          </div>
        )}
        {!channel && isGroup && !mine && senderName && !joined && (
          <div className="sender-line">
            <Avatar
              className="bubble-avatar"
              user={senderAvatar}
              avatarId={senderAvatar?.avatar_id}
              hash={senderAvatar?.avatar_hash}
              name={senderName}
            />
            <span className="sender-name" style={{ color: colorFor(m.sender_id) }}>
              {senderName}<PerkBadge user={senderAvatar} />
            </span>
          </div>
        )}
        <div
          className={`bubble ${layoutMine ? "mine" : "theirs"}${bubbleMods}${channel ? " channel-post" : ""}`}
          onContextMenu={gesture.onContextMenu}
          onPointerDown={gesture.onPointerDown}
          onPointerMove={gesture.onPointerMove}
          onPointerUp={gesture.onPointerUp}
          onPointerCancel={gesture.onPointerCancel}
          onClickCapture={gesture.onClickCapture}
        >
          {replyPreview && (
            <button
              type="button"
              className="reply-quote"
              onClick={() => m.reply_to_message_id && onJumpTo(m.reply_to_message_id)}
              title={tr("ChatInfoModal302")}
            >
              <span className="reply-author">{replyPreview.author}</span>
              <span className="reply-text">{replyPreview.text}</span>
            </button>
          )}

          {m.forwarded_from && (
            <div className="forwarded-mark">
              <Icon name="forward" size={12} /> {m.forwarded_from === tr("App26")
                ? (mine ? tr("MessageBubble790") : tr("MessageBubble791"))
                : tr("MessageBubble792", { v0: m.forwarded_from })}
            </div>
          )}

          {m.requires_update ? (
            <div className="update-required">
              <div className="update-required-text">
                <Icon name="alert" size={14} /> {tr("MessageBubble793")}
              </div>
              <button type="button" className="ghost small-btn" onClick={onRequestUpdate}>
                {tr("MessageBubble794")}
              </button>
            </div>
          ) : m.decrypt_error ? (
            <div className="integrity-error">
              <Icon name="alert" size={14} /> {tr("MessageBubble795")}
              <div className="muted small">{m.decrypt_error}</div>
            </div>
          ) : isMedia ? (
            directMedia ? (
              <div className="bubble-visual-media">
                <MediaContent
                  m={m}
                  media={media}
                  fileTransfer={fileTransfer}
                  onOpenPhoto={onOpenPhoto}
                  onDownloadDeferred={onDownloadDeferred}
                  onFileAction={onFileAction}
                />
                {foot}
              </div>
            ) : (
              <MediaContent
                m={m}
                media={media}
                fileTransfer={fileTransfer}
                onOpenPhoto={onOpenPhoto}
                onDownloadDeferred={onDownloadDeferred}
                onFileAction={onFileAction}
              />
            )
          ) : m.kind === "call" ? (
            <CallCard body={m.body} />
          ) : (
            <div className="text">
              <RichText text={m.body ?? ""} />
            </div>
          )}

          {upload && mine && m.media_kind !== "file" && (
            <div className="upload-progress" aria-live="polite">
              <div className="upload-progress-row">
                <span className="upload-progress-text">{uploadLabel(upload)}</span>
                {upload.state === "failed" && onResumeUpload ? (
                  <button
                    type="button"
                    className="upload-resume"
                    onClick={() => onResumeUpload(m)}
                  >
                    {tr("MessageBubble796")}
                  </button>
                ) : onCancelUpload ? (
                  <button
                    type="button"
                    className="upload-cancel"
                    title={tr("MessageBubble797")}
                    aria-label={tr("MessageBubble797")}
                    onClick={() => onCancelUpload(m)}
                  >
                    <Icon name="x" size={12} />
                  </button>
                ) : null}
              </div>
              <div className={`upload-bar${upload.stage === "encrypting" ? " indeterminate" : ""}`}>
                <div className="upload-bar-fill" style={{ width: `${uploadPercent(upload)}%` }} />
              </div>
              {uploadHint(upload) && (
                <span className="upload-hint">{uploadHint(upload)}</span>
              )}
            </div>
          )}

          {isMedia && m.body && m.body.trim() !== "" && (
            <div className="text media-caption">
              <RichText text={m.body} />
            </div>
          )}

          {reactions.length > 0 && (
            <div className="reaction-row">
              {reactions.map((reaction) => {
                const own = reaction.user_ids.includes(meId);
                return (
                  <button
                    key={reaction.emoji}
                    type="button"
                    className={`reaction-pill ${own ? "own" : ""}`}
                    title={own ? tr("MessageBubble798") : tr("MessageActionMenu777")}
                    onClick={() => onReact(m, reaction.emoji)}
                  >
                    <span>{reaction.emoji}</span>
                    <span className="reaction-count">{reaction.user_ids.length}</span>
                  </button>
                );
              })}
            </div>
          )}

          {!directMedia && foot}
        </div>
        {channel &&
          commentsEnabled !== undefined &&
          commentsFooterVisible(
            { is_channel: true, comments_enabled: commentsEnabled },
            m,
          ) &&
          onOpenComments && (
            <button
              type="button"
              className="channel-comments-footer"
              onClick={() => onOpenComments(m)}
              aria-label={commentsFooterLabel(m.comments_count)}
            >
              <span className="channel-comments-left">
                <Icon name="comment" size={17} />
                <span>{commentsFooterLabel(m.comments_count)}</span>
              </span>
              <Icon name="chevron-right" size={18} />
            </button>
          )}
      </div>
    </div>
  );
}

export const FILE_ACTION_ICON: Record<FileAction, IconName> = {
  download: "download",
  cancel_download: "x",
  cancel_upload: "x",
  resume_upload: "refresh",
  open: "external",
  reveal: "folder",
  share: "share",
  save: "download",
};

/**
 * One attachment, one truthful state. The card owns its own buttons so a file
 * never shows “Открыть” before the plaintext is on disk, and never keeps a dead
 * button once the relay dropped the blob.
 */
export function FileCard({
  m,
  view,
  onAction,
}: {
  m: MessageView;
  view?: FileTransferView;
  onAction?: (m: MessageView, action: FileAction) => void;
}) {
  const transfer =
    view ??
    resolveFileTransfer(
      {
        mediaState: m.media_state,
        fileDownloaded: m.file_downloaded,
        fileSavedName: m.file_saved_name,
        mediaSize: m.media_size,
      },
      "web",
    );
  const busy = transfer.phase === "downloading" || transfer.phase === "uploading";
  const indeterminate = transfer.phase === "uploading" && transfer.progress === null;
  const actions = [transfer.primary, transfer.secondary].filter(
    (button): button is NonNullable<typeof button> => button !== null,
  );
  return (
    <div className={`file-card phase-${transfer.phase}`}>
      {m.media_protected && (
        <span className="media-shield" title={tr("ChatInfoModal301")}>
          <Icon name="shield" size={13} />
        </span>
      )}
      <div className="file-row">
        <div className="file-icon">
          <Icon name={fileIcon(m.media_mime)} size={20} />
        </div>
        <div className="file-meta">
          <div className="file-name" title={m.media_name ?? tr("MessageBubble799")}>
            {m.media_name ?? tr("MessageBubble799")}
          </div>
          <div className="file-sub">
            <span>{transfer.status}</span>
            {m.media_size && transfer.phase !== "uploading" && transfer.phase !== "upload_failed" ? (
              <span className="file-size"> · {formatBytes(m.media_size)}</span>
            ) : null}
          </div>
        </div>
      </div>
      {busy && (
        <div className={`file-bar${indeterminate ? " indeterminate" : ""}`}>
          <div className="file-bar-fill" style={{ width: `${transfer.percent}%` }} />
        </div>
      )}
      {busy && transfer.progress && (
        <div className="file-progress" aria-live="polite">
          {transfer.progress}
        </div>
      )}
      {transfer.error && (
        <div className="file-error">
          <Icon name="alert" size={13} />
          <span>{transfer.error}</span>
        </div>
      )}
      {actions.length > 0 && (
        <div className="file-actions">
          {actions.map((button, index) => (
            <button
              key={button.action}
              type="button"
              className={`file-btn${index === 0 ? " primary" : ""}`}
              title={button.hint}
              onClick={() => onAction?.(m, button.action)}
            >
              <Icon name={FILE_ACTION_ICON[button.action]} size={15} />
              <span>{button.label}</span>
            </button>
          ))}
        </div>
      )}
    </div>
  );
}

function MediaContent({
  m,
  media,
  fileTransfer,
  onOpenPhoto,
  onDownloadDeferred,
  onFileAction,
}: {
  m: MessageView;
  media?: LoadedMedia;
  fileTransfer?: FileTransferView;
  onOpenPhoto: (item: LightboxItem) => void;
  onDownloadDeferred: (m: MessageView) => void;
  onFileAction?: (m: MessageView, action: FileAction) => void;
}) {
  // Files never play inline: their card is the whole state machine, so it must
  // render before the “deferred / evicted / no media yet” branches above the
  // playback switch that only make sense for photos and clips.
  if (m.media_kind === "file") {
    return (
      <FileCard m={m} view={fileTransfer} onAction={onFileAction} />
    );
  }
  if (fileTransfer && m.media_state !== "expired" && m.media_state !== "local") {
    const { error, progress, status, total, received, percent } = fileTransfer;
    return (
      <div className="media-deferred" role="status">
        {error ? <>
          <span>{error}</span>
          <button type="button" className="ghost small-btn" onClick={() => onDownloadDeferred(m)}>
            <Icon name="download" size={14} /> {tr("MessageBubble796")}
          </button>
        </> : <>
          <span>{status}</span>
          {progress && <span className="small">{total ? progress : formatBytes(received)}</span>}
          <progress aria-label={status} max={100} value={progress && total ? percent : undefined} />
        </>}
      </div>
    );
  }
  // Stage 2D: a thumbnail survives LRU eviction, a cleared cache and even the
  // original's removal on the node, so the bubble shows the picture (with an
  // honest status line) instead of a bare placeholder.
  if (media?.preview && media.url) {
    const note =
      m.media_state === "expired"
        ? tr("MessageBubble800")
        : m.media_state === "evicted"
          ? tr("MessageBubble801")
          : m.media_state === "deferred"
            ? tr("MessageBubble802")
            : tr("MessageBubble803");
    const canFetch =
      m.media_state !== "expired" && m.media_state !== "local";
    return (
      <div className="media-preview">
        <button
          type="button"
          className="photo-button"
          onClick={() => {
            if (media.url) {
              onOpenPhoto({
                url: media.url,
                mime: media.mime ?? "image/jpeg",
                size: media.size ?? null,
                message: m,
              });
            }
          }}
          title={tr("MessageBubble804")}
        >
          <img
            className="media-photo media-photo-preview"
            src={media.url}
            alt={tr("MessageBubble805")}
            loading="lazy"
            decoding="async"
          />
        </button>
        <div className="media-preview-note">
          <span>{note}</span>
          {canFetch && (
            <button
              type="button"
              className="ghost small-btn"
              onClick={() => onDownloadDeferred(m)}
            >
              <Icon name="download" size={14} /> {tr("MessageBubble806")}
            </button>
          )}
        </div>
      </div>
    );
  }
  if (m.media_state === "deferred" || media?.status === "deferred") {
    return (
      <div className="media-deferred">
        <span className="evicted-icon">
          <Icon name="cloud" size={16} />
        </span>
        <span>
          {m.media_kind === "file" ? tr("App7") : tr("chatMenu117")} {tr("MessageBubble807")}
        </span>
        {m.media_size ? <span className="muted small">{formatBytes(m.media_size)}</span> : null}
        <button type="button" className="ghost small-btn" onClick={() => onDownloadDeferred(m)}>
          <Icon name="download" size={14} /> {tr("MessageBubble806")}
        </button>
      </div>
    );
  }
  if (m.media_state === "expired" || media?.status === "expired") {
    return (
      <div className="media-evicted">
        <span className="evicted-icon">
          <Icon name="clock" size={16} />
        </span>
        <span>{tr("MessageBubble800")}</span>
      </div>
    );
  }
  if (m.media_state === "evicted" || media?.status === "evicted") {
    return (
      <div className="media-evicted">
        <span className="evicted-icon">
          <Icon name="trash" size={16} />
        </span>
        <span>
          {m.media_kind === "file"
            ? tr("MessageBubble808")
            : tr("MessageBubble809")}
        </span>
        {m.media_size ? <span className="muted small">{formatBytes(m.media_size)}</span> : null}
      </div>
    );
  }
  if (m.media_state === "pending") {
    return (
      <div className="media-loading">
        <Icon name="lock" size={14} /> {tr("MessageBubble810")}
      </div>
    );
  }
  if (!media || media.status === "loading") {
    return <div className="media-loading">{tr("MessageBubble811")}</div>;
  }
  if (media.status !== "local" || !media.url) {
    return <div className="media-loading">{tr("MessageBubble812")}</div>;
  }
  switch (m.media_kind) {
    case "photo":
      return (
        <>
          {m.media_protected && (
            <span className="media-shield" title={tr("ChatInfoModal301")}>
              <Icon name="shield" size={13} />
            </span>
          )}
          <button
          type="button"
          className="photo-button"
          onClick={() => {
            if (media.url) {
              onOpenPhoto({
                url: media.url,
                mime: m.media_mime ?? media.mime ?? null,
                size: m.media_size ?? media.size ?? null,
                message: m,
              });
            }
          }}
          title={tr("ChatInfoModal266")}
        >
          <img
            className="media-photo"
            src={media.url}
            alt={tr("Lightbox631")}
            loading="lazy"
            decoding="async"
          />
          <span className="photo-zoom" aria-hidden="true">
            <Icon name="expand" size={14} />
          </span>
        </button>
        </>
      );
    case "video_note":
      return (
        <VideoNotePlayer
          id={m.id}
          url={media.url}
          durationMs={m.media_duration_ms ?? 0}
          mime={media.mime ?? m.media_mime ?? null}
        />
      );
    case "video":
      return <ClipVideo id={m.id} url={media.url} />;
    case "voice":
      return (
        <VoicePlayer
          id={m.id}
          url={media.url}
          durationMs={m.media_duration_ms ?? 0}
          mime={media.mime ?? m.media_mime ?? null}
          mine={m.is_mine}
        />
      );
    case "audio":
      return (
        <AudioFilePlayer
          id={m.id}
          url={media.url}
          fileName={m.media_name}
          mime={m.media_mime}
          sizeBytes={m.media_size}
        />
      );
    default:
      return (
        <a className="media-file" href={media.url} download={m.id}>
          <Icon name="paperclip" size={14} /> {tr("MessageBubble813")}{" "}
          {media.size ? `(${formatBytes(media.size)})` : ""}
        </a>
      );
  }
}

function ClipVideo({ id, url }: { id: string; url: string }) {
  const ref = useRef<HTMLVideoElement | null>(null);
  // A clip that scrolled out of view must not keep decoding frames: on a phone
  // that is the difference between a smooth feed and a stuttering one.
  useEffect(() => {
    const video = ref.current;
    if (!video || typeof IntersectionObserver === "undefined") return;
    const observer = new IntersectionObserver(
      (entries) => {
        for (const entry of entries) {
          if (!entry.isIntersecting && !video.paused) video.pause();
        }
      },
      { threshold: 0.15 },
    );
    observer.observe(video);
    return () => observer.disconnect();
  }, [url]);
  return (
    <video
      ref={ref}
      className="media-video"
      src={url}
      controls
      playsInline
      preload="metadata"
      {...{ "webkit-playsinline": "true" }}
      onPlay={() => claimPlayback(id, () => ref.current?.pause())}
      onPause={() => releasePlayback(id)}
    />
  );
}

// Rows keep their props between unrelated App renders (typing, drafts, presence),
// so the memo turns a 300-bubble list into a no-op.
export default memo(MessageBubble);
import { useSyncExternalStore } from 'react';
import { locale as currentLanguage, subscribeLanguage as observeLanguage } from '../i18n.ts';
