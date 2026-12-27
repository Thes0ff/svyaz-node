import { t as tr } from "./i18n.ts";
/**
 * Message action menu — geometry and item rules, free of DOM and React.
 *
 * The menu is rendered once per chat (never per bubble): a right-click puts a
 * compact card next to the cursor, a long-press on a phone raises the selected
 * bubble on a dimmed spotlight with the reactions above it and the actions
 * below. Both layouts are computed here so the rules can be unit-tested in
 * Node, including the “never leave the screen” guarantees.
 */

export const QUICK_REACTIONS = ["👍", "❤️", "🔥", "😂", "😮", "😢"] as const;

/** Gap between the menu and the viewport edges. */
export const MENU_MARGIN = 12;
/** Space between the reactions capsule, the card and the preview bubble. */
export const MENU_GAP = 8;

/** How long a finger has to rest before the spotlight opens. */
export const LONG_PRESS_MS = 420;
/** Any finger travel above this cancels the pending long-press (a scroll). */
export const LONG_PRESS_MOVE_PX = 8;

/** Reaction button metrics used to decide whether the capsule needs a second row. */
export const REACTION_BUTTON_PX = 38;
export const REACTION_GAP_PX = 4;
export const REACTION_PADDING_PX = 8;

export type MenuSurface = "desktop" | "mobile";

export type MenuItemId =
  | "copy-selection"
  | "copy"
  | "reply"
  | "edit"
  | "pin"
  | "unpin"
  | "forward"
  | "save"
  | "protect"
  | "unprotect"
  | "delete"
  | "delete-all";

export interface MenuItemDescriptor {
  id: MenuItemId;
  label: string;
  icon: string;
  danger?: boolean;
}

export interface MenuContext {
  isMine: boolean;
  isGroup: boolean;
  isAdmin: boolean;
  /** A feed post of a news channel (`thread_root_id` is empty). */
  isChannelPost: boolean;
  /** A comment under a channel post. */
  isComment: boolean;
  /** Built-in «Объявления узла» channel. */
  isOfficial: boolean;
  canPin: boolean;
  pinned: boolean;
  /** The message has text or a caption worth copying. */
  hasBody: boolean;
  /** The media is downloaded locally (save / protect make sense). */
  hasLocalMedia: boolean;
  mediaProtected: boolean;
  /** Mouse-selected fragment on desktop (copy only that). */
  hasSelection: boolean;
  /**
   * What the save row means once a file is already on this device: «Открыть
   * папку» on Windows, «Поделиться» on Android, «В Файлы» on iPhone, or the
   * default «Сохранить». The label must match what the click actually does.
   */
  fileAction?: { label: string; icon: string } | null;
  allowReply?: boolean;
  allowEdit?: boolean;
}

export interface MenuCapabilities {
  copy: boolean;
  selection: boolean;
  reply: boolean;
  edit: boolean;
  pin: boolean;
  pinned: boolean;
  forward: boolean;
  save: boolean;
  saveLabel?: string;
  saveIcon?: string;
  protect: boolean;
  mediaProtected: boolean;
  deleteSelf: boolean;
  deleteAll: boolean;
}

/**
 * Which actions exist for a message. Permissions repeat the server rules:
 * a channel feed post can only be answered by commenting, comments can be
 * replied to, and “delete for everyone” is the author or a group admin.
 */
export function menuCapabilities(ctx: MenuContext): MenuCapabilities {
  const selection = Boolean(ctx.hasSelection);
  return {
    copy: Boolean(ctx.hasBody),
    selection,
    reply: ctx.allowReply !== false && !ctx.isChannelPost,
    // In a channel only an admin may edit (the official feed has no author
    // edits at all); elsewhere the author edits their own message.
    edit:
      ctx.allowEdit !== false &&
      ctx.hasBody &&
      (ctx.isOfficial ? ctx.isAdmin : ctx.isMine),
    pin: ctx.canPin && !ctx.isComment,
    pinned: ctx.pinned,
    forward: Boolean(ctx.hasBody || ctx.hasLocalMedia),
    save: Boolean(ctx.hasLocalMedia),
    saveLabel: ctx.hasLocalMedia ? ctx.fileAction?.label : undefined,
    saveIcon: ctx.hasLocalMedia ? ctx.fileAction?.icon : undefined,
    protect: Boolean(ctx.hasLocalMedia),
    mediaProtected: Boolean(ctx.mediaProtected),
    deleteSelf: true,
    deleteAll: Boolean(ctx.isMine || (ctx.isGroup && ctx.isAdmin)),
  };
}

/** Ordered menu rows for a capability set. */
export function messageMenuItems(caps: MenuCapabilities): MenuItemDescriptor[] {
  const items: MenuItemDescriptor[] = [];
  if (caps.selection) {
    items.push({ id: "copy-selection", label: tr("messageMenu1650"), icon: "copy" });
  } else if (caps.copy) {
    items.push({ id: "copy", label: tr("messageMenu1651"), icon: "copy" });
  }
  if (caps.reply) items.push({ id: "reply", label: tr("IncomingCallModal587"), icon: "reply" });
  if (caps.edit) items.push({ id: "edit", label: tr("ChatInfoModal286"), icon: "edit" });
  if (caps.pin) {
    items.push({
      id: caps.pinned ? "unpin" : "pin",
      label: caps.pinned ? tr("chatMenu99") : tr("chatMenu100"),
      icon: "pin",
    });
  }
  if (caps.forward) items.push({ id: "forward", label: tr("messageMenu1652"), icon: "forward" });
  if (caps.save) {
    items.push({
      id: "save",
      label: caps.saveLabel ?? tr("ChatInfoModal290"),
      icon: caps.saveIcon ?? "download",
    });
  }
  if (caps.protect) {
    items.push({
      id: caps.mediaProtected ? "unprotect" : "protect",
      label: caps.mediaProtected ? tr("Lightbox628") : tr("messageMenu1653"),
      icon: "shield",
    });
  }
  items.push({ id: "delete", label: tr("messageMenu1654"), icon: "trash", danger: true });
  if (caps.deleteAll) {
    items.push({ id: "delete-all", label: tr("messageMenu1655"), icon: "trash", danger: true });
  }
  return items;
}

/** Time line of the card: `изм. 23:18` for edited messages, otherwise the send time. */
export function menuMetaLabel(time: string, edited: boolean): string {
  const clean = time.trim();
  if (!clean) return edited ? tr("MessageBubble785") : "";
  return edited ? tr("messageMenu1656", { v0: clean }) : clean;
}

/** Phones get the spotlight; wide screens with a mouse get the floating card. */
export function menuSurface(viewportWidth: number, coarsePointer: boolean): MenuSurface {
  if (coarsePointer) return "mobile";
  return viewportWidth <= 768 ? "mobile" : "desktop";
}

/** Finger travel that must cancel a pending long-press. */
export function longPressCancelled(dx: number, dy: number, threshold = LONG_PRESS_MOVE_PX): boolean {
  return Math.abs(dx) > threshold || Math.abs(dy) > threshold;
}

/** How many reaction buttons fit in one row of a capsule of `width` px. */
export function reactionCapacity(width: number): number {
  const usable = width - REACTION_PADDING_PX * 2;
  if (!Number.isFinite(usable) || usable <= 0) return 1;
  return Math.max(1, Math.floor((usable + REACTION_GAP_PX) / (REACTION_BUTTON_PX + REACTION_GAP_PX)));
}

/**
 * Split the quick reactions into a single row plus a hidden tail. The caller
 * renders a “expand” button in the capsule when `overflow` is non-empty.
 */
export function reactionStrip<T>(reactions: readonly T[], width: number): { visible: T[]; overflow: T[] } {
  const capacity = reactionCapacity(width);
  if (reactions.length <= capacity) return { visible: [...reactions], overflow: [] };
  const keep = Math.max(1, capacity - 1);
  return { visible: reactions.slice(0, keep), overflow: reactions.slice(keep) };
}

export interface Size {
  width: number;
  height: number;
}

export interface Point {
  x: number;
  y: number;
}

export interface Rect {
  top: number;
  left: number;
  width: number;
  height: number;
}

export interface Viewport {
  width: number;
  height: number;
}

export interface BoxLayout {
  left: number;
  top: number;
  width: number;
  height: number;
  maxHeight: number;
}

export interface DesktopMenuLayout {
  menu: BoxLayout;
  reactions: BoxLayout;
}

export interface DesktopMenuInput {
  point: Point;
  menu: Size;
  reactions: Size;
  viewport: Viewport;
  insetTop?: number;
  insetBottom?: number;
  margin?: number;
  gap?: number;
}

export interface SpotlightLayout {
  side: "left" | "right";
  preview: BoxLayout;
  reactions: BoxLayout;
  actions: BoxLayout;
}

export interface SpotlightInput {
  viewport: Viewport;
  bubble: Rect;
  /** Natural height of the preview content (before the cap). */
  preview: Size;
  actions: Size;
  reactions: Size;
  insetTop?: number;
  insetBottom?: number;
  margin?: number;
  gap?: number;
}

function finite(value: number | undefined, fallback = 0): number {
  return typeof value === "number" && Number.isFinite(value) ? value : fallback;
}

function clamp(value: number, min: number, max: number): number {
  if (max < min) return min;
  return Math.min(Math.max(value, min), max);
}

function round(value: number): number {
  return Math.round(finite(value));
}

/**
 * Desktop card next to the cursor, with the reaction capsule above it.
 *
 * The whole block is flipped above the cursor when it does not fit below and
 * then clamped to all four edges (12 px by default, plus phone safe-area
 * insets). The card gets `maxHeight` so a landscape phone scrolls the rows
 * instead of pushing the capsule off-screen.
 */
export function desktopMenuLayout(input: DesktopMenuInput): DesktopMenuLayout {
  const margin = input.margin ?? MENU_MARGIN;
  const gap = input.gap ?? MENU_GAP;
  const viewportWidth = Math.max(0, finite(input.viewport.width));
  const topLimit = Math.max(0, finite(input.insetTop)) + margin;
  const bottomLimit = finite(input.viewport.height) - Math.max(0, finite(input.insetBottom)) - margin;
  const available = Math.max(120, bottomLimit - topLimit);

  const reactionsWidth = Math.max(0, finite(input.reactions.width));
  const reactionsHeight = Math.max(0, finite(input.reactions.height));
  const menuWidth = Math.min(Math.max(0, finite(input.menu.width)), Math.max(0, viewportWidth - margin * 2));
  const menuMaxHeight = Math.max(96, available - reactionsHeight - gap);
  const menuHeight = Math.min(Math.max(0, finite(input.menu.height)), menuMaxHeight);
  const blockHeight = reactionsHeight + gap + menuHeight;

  const pointX = finite(input.point.x);
  const pointY = finite(input.point.y);
  const menuLeft = clamp(pointX, margin, viewportWidth - margin - menuWidth);
  const reactionsLeft = clamp(
    menuLeft + menuWidth / 2 - reactionsWidth / 2,
    margin,
    viewportWidth - margin - reactionsWidth,
  );

  let top = pointY + 4;
  if (top + blockHeight > bottomLimit) top = pointY - 4 - blockHeight;
  top = clamp(top, topLimit, bottomLimit - blockHeight);

  return {
    reactions: {
      left: round(reactionsLeft),
      top: round(top),
      width: round(reactionsWidth),
      height: round(reactionsHeight),
      maxHeight: round(reactionsHeight),
    },
    menu: {
      left: round(menuLeft),
      top: round(top + reactionsHeight + gap),
      width: round(menuWidth),
      height: round(menuHeight),
      maxHeight: round(menuMaxHeight),
    },
  };
}

/**
 * Phone spotlight: the selected bubble is re-drawn as a clean preview between
 * the reactions capsule (above) and the actions card (below). Long messages
 * shrink the preview (it scrolls inside) so both controls always fit; the card
 * is aligned to the bubble side but clamped to the screen.
 */
export function spotlightLayout(input: SpotlightInput): SpotlightLayout {
  const margin = input.margin ?? MENU_MARGIN;
  const gap = input.gap ?? 10;
  const viewportWidth = Math.max(0, finite(input.viewport.width));
  const viewportHeight = Math.max(0, finite(input.viewport.height));
  const topLimit = Math.max(0, finite(input.insetTop)) + margin;
  const bottomLimit = viewportHeight - Math.max(0, finite(input.insetBottom)) - margin;
  const available = Math.max(160, bottomLimit - topLimit);

  const reactionsWidth = Math.max(0, finite(input.reactions.width));
  const reactionsHeight = Math.max(0, finite(input.reactions.height));
  const actionsWidth = Math.min(
    Math.max(0, finite(input.actions.width)),
    Math.max(0, viewportWidth - margin * 2),
  );
  const actionsMaxLimit = Math.max(120, available - reactionsHeight - gap * 2 - 56);
  const actionsHeight = Math.min(Math.max(0, finite(input.actions.height)), actionsMaxLimit);
  const previewLimit = Math.max(48, available - reactionsHeight - gap * 2 - actionsHeight);
  const previewHeight = Math.min(Math.max(0, finite(input.preview.height)), previewLimit);
  const blockHeight = reactionsHeight + gap + previewHeight + gap + actionsHeight;

  const bubbleTop = finite(input.bubble.top);
  const bubbleLeft = finite(input.bubble.left);
  const bubbleWidth = Math.max(0, finite(input.bubble.width));
  const blockTop = clamp(
    bubbleTop - reactionsHeight - gap,
    topLimit,
    bottomLimit - blockHeight,
  );

  const side: "left" | "right" =
    bubbleLeft + bubbleWidth / 2 >= viewportWidth / 2 ? "right" : "left";
  const previewWidth = Math.min(
    Math.max(200, bubbleWidth),
    Math.max(0, viewportWidth - margin * 2),
  );
  const previewLeft =
    side === "right"
      ? clamp(bubbleLeft + bubbleWidth - previewWidth, margin, viewportWidth - margin - previewWidth)
      : clamp(bubbleLeft, margin, viewportWidth - margin - previewWidth);
  const reactionsLeft = clamp(
    previewLeft + previewWidth / 2 - reactionsWidth / 2,
    margin,
    viewportWidth - margin - reactionsWidth,
  );
  const actionsLeft =
    side === "right"
      ? clamp(bubbleLeft + bubbleWidth - actionsWidth, margin, viewportWidth - margin - actionsWidth)
      : clamp(bubbleLeft, margin, viewportWidth - margin - actionsWidth);

  return {
    side,
    reactions: {
      left: round(reactionsLeft),
      top: round(blockTop),
      width: round(reactionsWidth),
      height: round(reactionsHeight),
      maxHeight: round(reactionsHeight),
    },
    preview: {
      left: round(previewLeft),
      top: round(blockTop + reactionsHeight + gap),
      width: round(previewWidth),
      height: round(previewHeight),
      maxHeight: round(previewHeight),
    },
    actions: {
      left: round(actionsLeft),
      top: round(blockTop + reactionsHeight + gap + previewHeight + gap),
      width: round(actionsWidth),
      height: round(actionsHeight),
      maxHeight: round(actionsHeight),
    },
  };
}
