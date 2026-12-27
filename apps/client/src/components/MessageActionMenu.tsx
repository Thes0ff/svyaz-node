import { t as tr } from "../i18n.ts";
/**
 * The single message action menu of a chat.
 *
 * There is exactly one instance per open chat/comment thread, rendered through
 * a portal — never one per bubble. A right-click puts a compact card next to
 * the cursor; a long-press on a phone raises a spotlight with the selected
 * message. Geometry lives in `messageMenu.ts`, so both layouts stay testable
 * and can never leave the viewport.
 */
import { useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { createPortal } from "react-dom";
import { readSafeInsets } from "../chromeInsets";
import { formatTime } from "../format";
import { copyToClipboard } from "../logExport";
import { clearTextSelectionDeferred } from "../selection";
import {
  MENU_MARGIN,
  QUICK_REACTIONS,
  desktopMenuLayout,
  menuMetaLabel,
  messageMenuItems,
  reactionStrip,
  spotlightLayout,
  type DesktopMenuLayout,
  type MenuCapabilities,
  type MenuItemDescriptor,
  type MenuItemId,
  type MenuSurface,
  type Rect,
  type SpotlightLayout,
} from "../messageMenu";
import type { LoadedMedia, MessageView } from "../types";
import Icon, { type IconName } from "./Icon";
import RichText from "./RichText";

export interface ActionMenuTarget {
  message: MessageView;
  surface: MenuSurface;
  /** Cursor position for the desktop card. */
  point: { x: number; y: number } | null;
  /** Real bubble rectangle for the phone spotlight. */
  rect: Rect | null;
  capabilities: MenuCapabilities;
  /** Current user, used to highlight reactions already left by us. */
  meId: string;
  author?: string | null;
  media?: LoadedMedia;
  /** Text selected with the mouse when the menu was opened (desktop). */
  selectionText?: string | null;
}

export interface MessageMenuHandlers {
  onReact: (m: MessageView, emoji: string) => void;
  onReply?: (m: MessageView) => void;
  onEdit?: (m: MessageView) => void;
  onDelete?: (m: MessageView, forEveryone: boolean) => void;
  onPin?: (m: MessageView) => void;
  onUnpin?: () => void;
  onForward?: (m: MessageView) => void;
  onExport?: (m: MessageView) => void;
  onToggleProtect?: (m: MessageView, next: boolean) => void;
}

const REACTION_ICON: Record<string, IconName> = {
  photo: "image",
  video: "video",
  video_note: "video-note",
  voice: "mic",
  audio: "music",
  file: "file",
};

function mediaTitle(message: MessageView): string {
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

/** Sets the menu card below the native title bar (see `chromeInsets`). */

function PreviewBody({ message, media }: { message: MessageView; media?: LoadedMedia }) {
  const caption =
    message.body && message.body.trim() ? (
      <div className="msg-menu-preview-text">
        <RichText text={message.body} />
      </div>
    ) : null;
  if (message.kind === "media") {
    if (message.media_kind === "photo" && media?.status === "local" && media.url) {
      return (
        <>
          <img className="msg-menu-preview-photo" src={media.url} alt={tr("MessageActionMenu775")} />
          {caption}
        </>
      );
    }
    return (
      <>
        <div className="msg-menu-preview-media">
          <Icon name={REACTION_ICON[message.media_kind ?? ""] ?? "paperclip"} size={18} />
          <span>{mediaTitle(message)}</span>
        </div>
        {caption}
      </>
    );
  }
  if (message.kind === "call") {
    return (
      <div className="msg-menu-preview-media">
        <Icon name="phone" size={18} />
        <span>{tr("App1")}</span>
      </div>
    );
  }
  return (
    <div className="msg-menu-preview-text">
      <RichText text={message.body ?? ""} />
    </div>
  );
}

export default function MessageActionMenu({
  target,
  onClose,
  onReact,
  onReply,
  onEdit,
  onDelete,
  onPin,
  onUnpin,
  onForward,
  onExport,
  onToggleProtect,
}: {
  target: ActionMenuTarget;
  onClose: () => void;
} & MessageMenuHandlers) {
  const cardRef = useRef<HTMLDivElement | null>(null);
  const layerRef = useRef<HTMLDivElement | null>(null);
  const reactionsRef = useRef<HTMLDivElement | null>(null);
  const previewRef = useRef<HTMLDivElement | null>(null);
  const [expanded, setExpanded] = useState(false);
  const [desktopLayout, setDesktopLayout] = useState<DesktopMenuLayout | null>(null);
  const [mobileLayout, setMobileLayout] = useState<SpotlightLayout | null>(null);
  const desktop = target.surface === "desktop";

  const items = useMemo(
    () => messageMenuItems(target.capabilities).filter((item) => isAvailable(item, {
      onReply,
      onEdit,
      onDelete,
      onPin,
      onUnpin,
      onForward,
      onExport,
      onToggleProtect,
    })),
    [target.capabilities, onReply, onEdit, onDelete, onPin, onUnpin, onForward, onExport, onToggleProtect],
  );

  const reactions = useMemo(() => {
    const width = Math.max(0, window.innerWidth - MENU_MARGIN * 2);
    if (expanded) return { visible: [...QUICK_REACTIONS], overflow: [] as string[] };
    return reactionStrip(QUICK_REACTIONS, width);
  }, [expanded]);

  // Measure the real portal nodes and map them onto the viewport. The card and
  // the preview are rendered hidden until this runs, so there is no flash at 0,0.
  useLayoutEffect(() => {
    const card = cardRef.current;
    if (!card) return;
    const viewport = { width: window.innerWidth, height: window.innerHeight };
    const insets = readSafeInsets();
    const reactionsBox = reactionsRef.current;
    // `offsetWidth`/`offsetHeight` are the layout size and ignore the opening
    // animation's `scale(0.985)`; `getBoundingClientRect` would measure it mid-
    // animation and undershoot the capsule by a few pixels (and the border).
    const reactionsSize = reactionsBox
      ? { width: reactionsBox.offsetWidth, height: reactionsBox.offsetHeight }
      : { width: 0, height: 0 };
    if (desktop) {
      setDesktopLayout(
        desktopMenuLayout({
          point: target.point ?? { x: viewport.width / 2, y: viewport.height / 2 },
          menu: { width: card.offsetWidth, height: card.offsetHeight },
          reactions: reactionsSize,
          viewport,
          insetTop: insets.top,
          insetBottom: insets.bottom,
        }),
      );
      return;
    }
    const rect = target.rect ?? {
      top: viewport.height / 2,
      left: 12,
      width: Math.min(360, viewport.width - 24),
      height: 80,
    };
    setMobileLayout(
      spotlightLayout({
        viewport,
        bubble: rect,
        // The preview mirrors the selected bubble: a one-liner still gets room
        // for the author line, a photo keeps the bubble's height (the image
        // itself is capped in CSS), and a very tall post scrolls inside.
        preview: { width: rect.width, height: Math.max(rect.height, 56) },
        actions: { width: card.offsetWidth, height: card.offsetHeight },
        reactions: reactionsSize,
        insetTop: insets.top,
        insetBottom: insets.bottom,
      }),
    );
  }, [desktop, target, expanded]);

  // A long-press opens the menu with no cursor point; a right-click carries the
  // mouse selection the user just made. Only the touch path may drop the range,
  // otherwise “Копировать выделенное” would lose its visual highlight.
  const openedByTouch = target.point === null;

  useEffect(() => {
    // The menu is a pointer surface, never a text document: holding a finger on
    // “Переслать” after a long-press used to raise the native selection with
    // its iOS action bar. Clear anything the press left behind and keep the
    // browser from starting a range inside the overlay.
    if (openedByTouch) clearTextSelectionDeferred();
    const node = layerRef.current;
    if (!node) return;
    const blockSelection = (event: Event) => event.preventDefault();
    node.addEventListener("selectstart", blockSelection);
    return () => node.removeEventListener("selectstart", blockSelection);
  }, [openedByTouch]);

  useEffect(() => {
    const onPointerDown = (event: PointerEvent) => {
      const node = event.target as HTMLElement | null;
      if (node?.closest?.("[data-msg-menu]")) return;
      onClose();
    };
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape") {
        event.stopPropagation();
        onClose();
      }
    };
    const close = (event?: Event) => {
      // Scrolling inside the preview/card must not dismiss the overlay; only
      // the feed (or another scroll container under it) does.
      const node = event?.target as Node | null;
      if (node && layerRef.current?.contains(node)) return;
      onClose();
    };
    window.addEventListener("pointerdown", onPointerDown, true);
    window.addEventListener("keydown", onKeyDown, true);
    window.addEventListener("resize", close);
    window.addEventListener("scroll", close, true);
    return () => {
      window.removeEventListener("pointerdown", onPointerDown, true);
      window.removeEventListener("keydown", onKeyDown, true);
      window.removeEventListener("resize", close);
      window.removeEventListener("scroll", close, true);
    };
  }, [onClose]);

  const message = target.message;

  function copy(text: string) {
    const value = text.trim();
    if (!value) {
      onClose();
      return;
    }
    void copyToClipboard(value).finally(onClose);
  }

  function act(id: MenuItemId) {
    switch (id) {
      case "copy":
        copy(message.body ?? "");
        return;
      case "copy-selection":
        copy(target.selectionText ?? "");
        return;
      case "reply":
        onClose();
        onReply?.(message);
        return;
      case "edit":
        onClose();
        onEdit?.(message);
        return;
      case "pin":
        onClose();
        onPin?.(message);
        return;
      case "unpin":
        onClose();
        onUnpin?.();
        return;
      case "forward":
        onClose();
        onForward?.(message);
        return;
      case "save":
        onClose();
        onExport?.(message);
        return;
      case "protect":
        onClose();
        onToggleProtect?.(message, true);
        return;
      case "unprotect":
        onClose();
        onToggleProtect?.(message, false);
        return;
      case "delete":
        onClose();
        onDelete?.(message, false);
        return;
      case "delete-all":
        onClose();
        onDelete?.(message, true);
        return;
      default:
        onClose();
    }
  }

  function toggleReaction(emoji: string) {
    onClose();
    onReact(message, emoji);
  }

  const cardStyle = desktop ? desktopLayout?.menu : mobileLayout?.actions;
  const reactionsStyle = desktop ? desktopLayout?.reactions : mobileLayout?.reactions;
  const previewStyle = desktop ? null : mobileLayout?.preview;
  const ready = Boolean(cardStyle && reactionsStyle && (!desktop ? previewStyle : true));

  return createPortal(
    <div
      ref={layerRef}
      className={`msg-menu-layer ${desktop ? "desktop" : "mobile"}`}
      data-msg-menu-layer
      onContextMenu={(event) => event.preventDefault()}
    >
      {!desktop && <div className="msg-menu-dim" aria-hidden="true" />}

      {!desktop && previewStyle && (
        <div
          ref={previewRef}
          className={`msg-menu-preview ${message.is_mine ? "mine" : "theirs"}`}
          data-msg-menu
          style={{
            left: previewStyle.left,
            top: previewStyle.top,
            width: previewStyle.width,
            height: previewStyle.height,
            maxHeight: previewStyle.maxHeight,
          }}
        >
          {target.author && <div className="msg-menu-preview-author">{target.author}</div>}
          <div className="msg-menu-preview-inner">
            <PreviewBody message={message} media={target.media} />
          </div>
        </div>
      )}

      <div
        ref={reactionsRef}
        className={`msg-menu-reactions${expanded ? " expanded" : ""}`}
        data-msg-menu
        role="group"
        aria-label={tr("MessageActionMenu776")}
        style={
          reactionsStyle
            ? {
                left: reactionsStyle.left,
                top: reactionsStyle.top,
                visibility: ready ? "visible" : "hidden",
              }
            : { position: "fixed", left: 0, top: 0, visibility: "hidden" }
        }
      >
        {reactions.visible.map((emoji) => {
          const own = (message.reactions ?? []).some(
            (reaction) => reaction.emoji === emoji && reaction.user_ids.includes(target.meId),
          );
          return (
            <button
              key={emoji}
              type="button"
              className={`msg-menu-reaction${own ? " own" : ""}`}
              title={tr("MessageActionMenu777")}
              onClick={() => toggleReaction(emoji)}
            >
              {emoji}
            </button>
          );
        })}
        {reactions.overflow.length > 0 || expanded ? (
          <button
            type="button"
            className={`msg-menu-reaction expand${expanded ? " open" : ""}`}
            title={expanded ? tr("MessageActionMenu778") : tr("MessageActionMenu779")}
            aria-label={expanded ? tr("MessageActionMenu778") : tr("MessageActionMenu779")}
            onClick={() => setExpanded((value) => !value)}
          >
            <Icon name="chevron-down" size={18} />
          </button>
        ) : null}
      </div>

      <div
        ref={cardRef}
        className="msg-menu-card"
        data-msg-menu
        role="menu"
        style={
          cardStyle
            ? {
                left: cardStyle.left,
                top: cardStyle.top,
                width: cardStyle.width,
                maxHeight: cardStyle.maxHeight,
                visibility: ready ? "visible" : "hidden",
              }
            : { position: "fixed", left: 0, top: 0, visibility: "hidden" }
        }
      >
        {items.map((item) => (
          <button
            key={item.id}
            type="button"
            role="menuitem"
            className={`msg-menu-item${item.danger ? " danger" : ""}`}
            onClick={() => act(item.id)}
          >
            <span className="msg-menu-item-icon">
              <Icon name={item.icon as IconName} size={18} />
            </span>
            <span className="msg-menu-item-label">{item.label}</span>
          </button>
        ))}
        <div className="msg-menu-meta">
          {menuMetaLabel(formatTime(message.created_at), Boolean(message.edited_at))}
        </div>
      </div>
    </div>,
    document.body,
  );
}

function isAvailable(
  item: MenuItemDescriptor,
  handlers: Omit<MessageMenuHandlers, "onReact">,
): boolean {
  switch (item.id) {
    case "copy":
    case "copy-selection":
      return true;
    case "reply":
      return Boolean(handlers.onReply);
    case "edit":
      return Boolean(handlers.onEdit);
    case "pin":
    case "unpin":
      return item.id === "unpin" ? Boolean(handlers.onUnpin) : Boolean(handlers.onPin);
    case "forward":
      return Boolean(handlers.onForward);
    case "save":
      return Boolean(handlers.onExport);
    case "protect":
    case "unprotect":
      return Boolean(handlers.onToggleProtect);
    case "delete":
    case "delete-all":
      return Boolean(handlers.onDelete);
    default:
      return false;
  }
}
