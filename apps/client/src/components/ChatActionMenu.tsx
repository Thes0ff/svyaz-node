/**
 * The one chat context menu of the sidebar.
 *
 * There is exactly one instance per sidebar, rendered through a portal — never
 * one per chat row. On a PC a right-click puts a compact card at the cursor;
 * on a phone a long-press raises a dimmed spotlight with a preview of the row
 * above the actions. Geometry is shared with the message menu (`messageMenu.ts`)
 * so the card can never leave the viewport.
 */
import { useEffect, useLayoutEffect, useMemo, useRef, useState, type PointerEvent } from "react";
import { createPortal } from "react-dom";
import { readSafeInsets } from "../chromeInsets";
import { formatTime } from "../format";
import { clearTextSelectionDeferred } from "../selection";
import {
  MENU_MARGIN,
  desktopMenuLayout,
  menuSurface,
  spotlightLayout,
  type BoxLayout,
  type DesktopMenuLayout,
  type Rect,
  type SpotlightLayout,
} from "../messageMenu";
import {
  CHAT_MENU_CONFIRM,
  chatMenuItems,
  chatMenuPreview,
  type ChatMenuActionId,
  type ChatMenuSurface,
} from "../chatMenu";
import type { ChatView } from "../types";
import { chatPresenceStatus } from "../presence";
import Avatar from "./Avatar";
import Icon, { type IconName } from "./Icon";

export interface ChatMenuTarget {
  chat: ChatView;
  surface: ChatMenuSurface;
  /** Cursor position for the desktop card (null after a long-press). */
  point: { x: number; y: number } | null;
  /** Real chat-row rectangle for the phone spotlight. */
  rect: Rect | null;
  /** The direct-chat peer is in the local blacklist mirror. */
  blocked: boolean;
}

export interface ChatMenuHandlers {
  onAction: (id: ChatMenuActionId, chat: ChatView) => void;
}

/** CSS `env(safe-area-inset-*)` values as numbers of CSS pixels. */

export default function ChatActionMenu({
  target,
  onClose,
  onAction,
}: {
  target: ChatMenuTarget;
  onClose: () => void;
} & ChatMenuHandlers) {
  const cardRef = useRef<HTMLDivElement | null>(null);
  const layerRef = useRef<HTMLDivElement | null>(null);
  const [desktopLayout, setDesktopLayout] = useState<DesktopMenuLayout | null>(null);
  const [mobileLayout, setMobileLayout] = useState<SpotlightLayout | null>(null);
  const desktop = target.surface === "desktop";

  const items = useMemo(
    () => chatMenuItems(target.chat, { blocked: target.blocked }),
    [target.chat, target.blocked],
  );
  const preview = useMemo(() => chatMenuPreview(target.chat), [target.chat]);

  // Measure the real portal card and map it onto the viewport. The card is
  // rendered hidden until this runs, so there is no flash at 0,0.
  useLayoutEffect(() => {
    const card = cardRef.current;
    if (!card) return;
    const viewport = { width: window.innerWidth, height: window.innerHeight };
    const insets = readSafeInsets();
    const size = { width: card.offsetWidth, height: card.offsetHeight };
    if (desktop) {
      setDesktopLayout(
        desktopMenuLayout({
          point: target.point ?? { x: viewport.width / 2, y: viewport.height / 2 },
          menu: size,
          reactions: { width: 0, height: 0 },
          viewport,
          insetTop: insets.top,
          insetBottom: insets.bottom,
        }),
      );
      return;
    }
    const rect = target.rect ?? {
      top: viewport.height / 2,
      left: MENU_MARGIN,
      width: Math.min(360, viewport.width - MENU_MARGIN * 2),
      height: 72,
    };
    setMobileLayout(
      spotlightLayout({
        viewport,
        bubble: rect,
        // The preview is a clean copy of the row: avatar, title, last message.
        preview: { width: rect.width, height: 76 },
        actions: size,
        reactions: { width: 0, height: 0 },
        insetTop: insets.top,
        insetBottom: insets.bottom,
      }),
    );
  }, [desktop, target]);

  // A long-press opens the menu with no cursor point. That path may leave a
  // native range behind, so drop it and keep the browser from starting one
  // inside the overlay (a right-click keeps the text the user selected).
  const openedByTouch = target.point === null;

  useEffect(() => {
    if (openedByTouch) clearTextSelectionDeferred();
    const node = layerRef.current;
    if (!node) return;
    const blockSelection = (event: Event) => event.preventDefault();
    node.addEventListener("selectstart", blockSelection);
    return () => node.removeEventListener("selectstart", blockSelection);
  }, [openedByTouch]);

  useEffect(() => {
    const onPointerDown = (event: globalThis.PointerEvent) => {
      const node = event.target as HTMLElement | null;
      if (node?.closest?.("[data-chat-menu]")) return;
      onClose();
    };
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape") {
        event.stopPropagation();
        onClose();
      }
    };
    const close = (event?: Event) => {
      // Scrolling inside the card must not dismiss it; the chat list does.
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

  function pick(id: ChatMenuActionId) {
    const message = CHAT_MENU_CONFIRM[id];
    if (message === undefined) {
      onClose();
      onAction(id, target.chat);
      return;
    }
    const confirmed = window.confirm(message);
    onClose();
    if (confirmed) onAction(id, target.chat);
  }

  const cardStyle: BoxLayout | undefined = desktop ? desktopLayout?.menu : mobileLayout?.actions;
  const previewStyle = desktop ? null : mobileLayout?.preview;
  const ready = Boolean(cardStyle && (!desktop ? previewStyle : true));

  return createPortal(
    <div
      ref={layerRef}
      className={`msg-menu-layer ${desktop ? "desktop" : "mobile"} chat-menu-layer`}
      data-chat-menu-layer
      onContextMenu={(event) => event.preventDefault()}
      onPointerDown={(event: PointerEvent<HTMLDivElement>) => event.stopPropagation()}
    >
      {!desktop && <div className="msg-menu-dim" aria-hidden="true" />}

      {!desktop && previewStyle && (
        <div
          className={`chat-menu-preview${target.chat.muted ? " muted" : ""}`}
          data-chat-menu
          style={{
            left: previewStyle.left,
            top: previewStyle.top,
            width: previewStyle.width,
            height: previewStyle.height,
            maxHeight: previewStyle.maxHeight,
          }}
        >
          <div className={`chat-menu-preview-avatar ${target.chat.kind === "group" ? "group" : ""}`}>
            {target.chat.kind === "saved" ? (
              <Icon name="bookmark" size={22} />
            ) : (
              <Avatar
                avatarId={target.chat.avatar_id}
                hash={target.chat.avatar_hash}
                name={target.chat.title}
              />
            )}
            {target.chat.kind === "direct" &&
              chatPresenceStatus(target.chat) !== "offline" && (
                <span
                  className={`online-dot ${
                    chatPresenceStatus(target.chat) === "away" ? "away" : ""
                  }`}
                />
              )}
          </div>
          <div className="chat-menu-preview-body">
            <div className="chat-menu-preview-head">
              <span className="chat-menu-preview-title">{target.chat.title}</span>
              <span className="chat-menu-preview-time">
                {formatTime(target.chat.last_message_at)}
              </span>
            </div>
            <div className="chat-menu-preview-text">
              {preview.icon && (
                <span className="chat-menu-preview-icon">
                  <Icon name={preview.icon} size={14} />
                </span>
              )}
              <span>{preview.text}</span>
            </div>
          </div>
        </div>
      )}

      <div
        ref={cardRef}
        className="msg-menu-card chat-menu-card"
        data-chat-menu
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
          <div key={item.id} className="chat-menu-row">
            {item.separatorBefore && <div className="chat-menu-separator" role="separator" />}
            <button
              type="button"
              role="menuitem"
              className={`msg-menu-item${item.danger ? " danger" : ""}`}
              onClick={() => pick(item.id)}
            >
              <span className="msg-menu-item-icon">
                <Icon name={item.icon as IconName} size={18} />
              </span>
              <span className="msg-menu-item-label">{item.label}</span>
            </button>
          </div>
        ))}
      </div>
    </div>,
    document.body,
  );
}

/** Which layout the shared menu uses, straight from the pointer surface. */
export function chatMenuSurface(): ChatMenuSurface {
  if (typeof window === "undefined") return "desktop";
  const coarse = window.matchMedia?.("(pointer: coarse)").matches ?? false;
  return menuSurface(window.innerWidth, coarse);
}
