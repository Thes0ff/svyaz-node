import { t as tr } from "../i18n.ts";
import {
  memo,
  useEffect,
  useRef,
  useState,
} from "react";
import { claimPlayback, releasePlayback } from "../audio";
import { commentsFooterLabel, commentsFooterVisible } from "../channels";
import { resolveFileTransfer, type FileAction, type FileTransferView } from "../fileTransferState";
import { formatBytes, formatDuration, formatTime, senderColor as colorFor, systemText } from "../format";
import type { E2eMemberInfo, LoadedMedia, MessageView, UploadState } from "../types";
import PerkBadge from "./PerkBadge";
import { uploadHint, uploadLabel, uploadPercent } from "../uploadProgress";
import Avatar from "./Avatar";
import AudioFilePlayer from "./AudioFilePlayer";
import Icon, { type IconName } from "./Icon";
import type { LightboxItem } from "./Lightbox";
import { albumLayout } from "../mediaAlbum";
import { deliveryState, type DeliveryMap } from '../federationDelivery';
import "./mediaAlbum.css";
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
  delivery,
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
  album,
  albumMedia,
  albumUploads,
  albumTransfers,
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
  delivery?: DeliveryMap;
  highlight?: boolean;
  replyPreview?: ReplyPreview | null;
  onOpenPhoto: (item: LightboxItem) => void;
  onReact: (m: MessageView, emoji: string) => void;
  onJumpTo: (id: string) => void;
  onDownloadDeferred: (m: MessageView) => void;
  /** Open the shared chat-level menu (right-click / long-press). */
  onRequestMenu: (m: MessageView, element: HTMLElement, point: { x: number; y: number } | null) => void;
  /** Ordered media album including `m`; each tile retains its own state/actions. */
  album?: MessageView[];
  albumMedia?: Record<string, LoadedMedia>;
  albumUploads?: Record<string, UploadState>;
  albumTransfers?: Record<string, FileTransferView>;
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
  const albumItems = album && album.length > 1 ? album : null;

  if (m.kind === "system") {
    return (
      <div className="system-msg" id={`msg-${m.id}`}>
        <span>{systemText(m.body)}</span>
      </div>
    );
  }

  const reactions = m.reactions ?? [];
  const isMedia = m.kind === "media";
  const directMedia = !!albumItems ||
    media?.status === "local" &&
    (m.media_kind === "photo" || m.media_kind === "video");
  const noteMedia = media?.status === "local" && m.media_kind === "video_note";
  const bubbleMods = `${directMedia ? " bubble-visual" : ""}${noteMedia ? " bubble-note" : ""}`;

  const status = albumItems?.some(item => item.status === "failed") ? "failed"
    : albumItems?.some(item => item.status === "sending") ? "sending" : m.status;
  const remote = deliveryState(albumItems ?? [m], delivery);
  const read = (!remote || remote === 'delivered') && peerReadSeq && (albumItems ?? [m]).every(item => item.seq > 0 && peerReadSeq >= item.seq);
  const label = status === 'failed' || remote === 'dead' ? tr('deliveryFailed')
    : status === 'sending' || remote === 'pending' ? tr('deliveryPending')
    : remote === 'retry' ? tr('deliveryRetry')
    : remote === 'unknown' ? tr('deliveryUnknown')
    : read ? tr('MessageBubble788') : remote ? tr(isGroup ? 'groupDeliveryConfirmed' : 'deliveryConfirmed') : tr('MessageBubble789');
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
          className={`status ${read ? "read" : ""}`}
          title={label}
          aria-label={label}
        >
          {remote && (remote !== 'delivered' || status === 'sending' || status === 'failed') ? (
            label
          ) : status === "sending" ? (
            <Icon name="clock" size={12} />
          ) : status === "failed" ? (
            <Icon name="alert" size={12} />
          ) : read ? (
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
      data-message-id={albumItems ? undefined : m.id}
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
          ) : albumItems ? (
            <div className="bubble-visual-media album-wrap">
              <AlbumMosaic
                items={albumItems}
                mediaById={albumMedia ?? {}}
                uploadsById={albumUploads ?? {}}
                transfersById={albumTransfers ?? {}}
                onOpenPhoto={onOpenPhoto}
                onDownloadDeferred={onDownloadDeferred}
                onRequestMenu={onRequestMenu}
                onCancelUpload={onCancelUpload}
                onResumeUpload={onResumeUpload}
              />
              {!m.body?.trim() && foot}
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

          {!albumItems && upload && mine && m.media_kind !== "file" && (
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
              {albumItems && foot}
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

export function AlbumMosaic({
  items,
  mediaById,
  uploadsById,
  transfersById,
  onOpenPhoto,
  onDownloadDeferred,
  onRequestMenu,
  onCancelUpload,
  onResumeUpload,
  mirror,
}: {
  items: MessageView[];
  mediaById: Record<string, LoadedMedia>;
  uploadsById: Record<string, UploadState>;
  transfersById: Record<string, FileTransferView>;
  onOpenPhoto: (item: LightboxItem) => void;
  onDownloadDeferred: (m: MessageView) => void;
  onRequestMenu: (m: MessageView, element: HTMLElement, point: { x: number; y: number } | null) => void;
  onCancelUpload?: (m: MessageView) => void;
  onResumeUpload?: (m: MessageView) => void;
  mirror?: boolean;
}) {
  const layout = albumLayout(items);
  const lightboxItems = items.flatMap((message) => {
    const media = mediaById[message.id];
    if (!media?.url || media.status !== "local" || message.media_state !== "local") return [];
    return [{ url: media.url, mime: message.media_mime ?? media.mime ?? null, size: message.media_size ?? media.size ?? null, message }];
  });
  return (
    <div
      className="media-album"
      style={{ gridTemplateColumns: layout.columns, gridTemplateRows: layout.rows, aspectRatio: String(layout.aspectRatio) }}
    >
      {items.map((message, index) => (
        <AlbumTile
          key={message.id}
          message={message}
          media={mediaById[message.id]}
          upload={uploadsById[message.id]}
          fileTransfer={transfersById[message.id]}
          cell={layout.cells[index]}
          isFirst={mirror || index === 0}
          onOpenPhoto={(item) => onOpenPhoto({ ...item, album: lightboxItems })}
          onDownloadDeferred={onDownloadDeferred}
          onRequestMenu={onRequestMenu}
          onCancelUpload={onCancelUpload}
          onResumeUpload={onResumeUpload}
        />
      ))}
    </div>
  );
}

function AlbumTile({
  message,
  media,
  upload,
  fileTransfer,
  cell,
  isFirst,
  onOpenPhoto,
  onDownloadDeferred,
  onRequestMenu,
  onCancelUpload,
  onResumeUpload,
}: {
  message: MessageView;
  media?: LoadedMedia;
  upload?: UploadState;
  fileTransfer?: FileTransferView;
  cell?: { gridColumn: string; gridRow: string };
  isFirst: boolean;
  onOpenPhoto: (item: LightboxItem) => void;
  onDownloadDeferred: (m: MessageView) => void;
  onRequestMenu: (m: MessageView, element: HTMLElement, point: { x: number; y: number } | null) => void;
  onCancelUpload?: (m: MessageView) => void;
  onResumeUpload?: (m: MessageView) => void;
}) {
  const gesture = useMessageMenuGesture(message, onRequestMenu);
  const video = message.media_kind === "video";
  const url = media?.status === "local" && message.media_state === "local" ? media.url : null;
  const expired = message.media_state === "expired";
  const failed = fileTransfer?.error;
  const downloadable = message.media_state === "deferred" || message.media_state === "evicted" || failed;
  const [seconds, setSeconds] = useState(0);
  const duration = message.media_duration_ms || seconds * 1000;
  return (
    <div
      className="media-album-tile"
      id={isFirst ? undefined : `msg-${message.id}`}
      data-message-id={message.id}
      style={cell}
      onContextMenu={(event) => { event.stopPropagation(); gesture.onContextMenu(event); }}
      onPointerDown={(event) => { event.stopPropagation(); gesture.onPointerDown(event); }}
      onPointerMove={(event) => { event.stopPropagation(); gesture.onPointerMove(event); }}
      onPointerUp={(event) => { event.stopPropagation(); gesture.onPointerUp(); }}
      onPointerCancel={(event) => { event.stopPropagation(); gesture.onPointerCancel(); }}
      onClickCapture={gesture.onClickCapture}
    >
      {media?.preview && media.url && <img className="album-cover" src={media.url} alt="" />}
      {url ? (
        <button type="button" className="album-open" aria-label={video ? tr("albumVideo") : tr("Lightbox631")}
          onClick={() => onOpenPhoto({url, message, mime: message.media_mime, size: message.media_size})}>
          {video ? <video className="album-cover" muted playsInline preload="metadata" src={url}
            onLoadedMetadata={event => setSeconds(event.currentTarget.duration)} />
            : <img className="album-cover" loading="lazy" src={url} alt="" />}
          {video && <span className="album-play"><Icon name="play" size={20} /></span>}
        </button>
      ) : fileTransfer && !failed && !expired ? (
        <div className="album-state" role="status">
          <span>{fileTransfer.status}</span>
          {fileTransfer.progress && <span>{fileTransfer.total ? fileTransfer.progress : formatBytes(fileTransfer.received)}</span>}
          <progress aria-label={fileTransfer.status} max={100} value={fileTransfer.progress && fileTransfer.total ? fileTransfer.percent : undefined} />
        </div>
      ) : downloadable && !expired ? (
        <button type="button" className="album-state" title={failed || tr("MessageBubble806")} onClick={() => onDownloadDeferred(message)}>
          <Icon name="download" size={16} />
          <span>{failed ? tr("MessageBubble796") : tr("MessageBubble806")}</span>
          {!!message.media_size && <span>{formatBytes(message.media_size)}</span>}
        </button>
      ) : <div className="album-state">{expired ? tr("MessageBubble800") : media?.status === "missing" ? tr("MessageBubble812") : tr("MessageBubble811")}</div>}
      {video && (duration > 0 || !url) && <span className="album-duration"><Icon name="play" size={11} />
        {duration > 0 && Number.isFinite(duration) && formatDuration(duration)}</span>}
      {upload && <>
        <div className="media-album-upload" aria-label={uploadLabel(upload)}><div style={{ width: `${uploadPercent(upload)}%` }} /></div>
        {upload.state === "failed" && onResumeUpload ? (
          <button type="button" className="album-upload-action" onClick={() => onResumeUpload(message)}>{tr("MessageBubble796")}</button>
        ) : onCancelUpload && <button type="button" className="album-upload-action" aria-label={tr("MessageBubble797")} onClick={() => onCancelUpload(message)}><Icon name="x" size={14} /></button>}
      </>}
    </div>
  );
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
