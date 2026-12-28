import { t as tr } from "../i18n.ts";
import { useCallback, useEffect, useRef, useState } from "react";
import { formatBytes, formatTime } from "../format";
import {
  DRAG_THRESHOLD_PX,
  IDENTITY_STATE,
  MIN_SCALE,
  clampScale,
  closesOnBackground,
  panBy,
  toggledZoom,
  zoomAtPoint,
  type Point,
  type Size,
  type ZoomState,
} from "../lightboxZoom";
import type { MessageView } from "../types";
import Icon from "./Icon";

export interface LightboxItem {
  url: string;
  mime: string | null;
  size: number | null;
  message: MessageView;
  /** Available locally loaded album items, in message order. */
  album?: LightboxItem[];
}

type TargetKind = "bar" | "image" | "background" | "other";

type Gesture = {
  startX: number;
  startY: number;
  lastX: number;
  lastY: number;
  scale: number;
  tx: number;
  ty: number;
  moved: boolean;
  multi: boolean;
  cancelled: boolean;
  onImage: boolean;
  onBackground: boolean;
  pinchDistance: number;
  pinchMidX: number;
  pinchMidY: number;
  pinchScale: number;
  pinchTx: number;
  pinchTy: number;
};

type Geometry = { image: Size; viewport: Size; center: Point };

/** How long two taps still count as a double tap on a touch screen. */
const DOUBLE_TAP_MS = 320;
/** Two taps must also land close together to form a double tap. */
const DOUBLE_TAP_SLOP_PX = 32;
/** Zoom step for the keyboard `+` / `-` shortcuts. */
const KEY_ZOOM_STEP = 1.4;
/** Wheel sensitivity: one notch (~100 px) changes the scale by ~20 %. */
const WHEEL_SENSITIVITY = 0.0018;

function classifyTarget(target: EventTarget | null, root: HTMLElement, image: HTMLImageElement | null): TargetKind {
  if (!(target instanceof Element)) return "other";
  if (target.closest(".lightbox-bar, .lightbox-nav, video")) return "bar";
  if (image && (target === image || target.closest("img") === image)) return "image";
  if (target.closest(".lightbox-stage")) return "background";
  if (target === root || target.closest(".lightbox-hint")) return "background";
  return "other";
}

export default function Lightbox({
  item,
  onClose,
  onExport,
  onToggleProtect,
}: {
  item: LightboxItem | null;
  onClose: () => void;
  onExport?: (m: MessageView) => void;
  onToggleProtect?: (m: MessageView, protectedNext: boolean) => void;
}) {
  const rootRef = useRef<HTMLDivElement | null>(null);
  const stageRef = useRef<HTMLDivElement | null>(null);
  const imageRef = useRef<HTMLImageElement | null>(null);
  const pointersRef = useRef<Map<number, Point>>(new Map());
  const gestureRef = useRef<Gesture | null>(null);
  const zoomRef = useRef<ZoomState>(IDENTITY_STATE);
  const animationRef = useRef<number | null>(null);
  const lastTapRef = useRef<{ at: number; x: number; y: number } | null>(null);
  const [zoom, setZoomState] = useState<ZoomState>(IDENTITY_STATE);
  const [animated, setAnimated] = useState(false);
  const [grabbing, setGrabbing] = useState(false);
  const [selectedId, setSelectedId] = useState<string | null>(null);
  const album = item?.album?.length ? item.album : item ? [item] : [];
  const albumIndex = album.findIndex(entry => entry.message.id === (selectedId ?? item?.message.id));
  const currentItem = album[albumIndex] ?? item;

  const applyZoom = useCallback((next: ZoomState, animate = false) => {
    zoomRef.current = next;
    setZoomState(next);
    if (animationRef.current !== null) {
      window.clearTimeout(animationRef.current);
      animationRef.current = null;
    }
    setAnimated(animate);
    if (animate) {
      animationRef.current = window.setTimeout(() => {
        animationRef.current = null;
        setAnimated(false);
      }, 220);
    }
  }, []);

  /** Base (untransformed) image box plus the stage content box it is centred in. */
  const geometry = useCallback((): Geometry | null => {
    const image = imageRef.current;
    const stage = stageRef.current;
    if (!image || !stage) return null;
    const styles = window.getComputedStyle(stage);
    const padX = (Number.parseFloat(styles.paddingLeft) || 0) + (Number.parseFloat(styles.paddingRight) || 0);
    const padY = (Number.parseFloat(styles.paddingTop) || 0) + (Number.parseFloat(styles.paddingBottom) || 0);
    const rect = stage.getBoundingClientRect();
    const viewport: Size = {
      width: Math.max(1, stage.clientWidth - padX),
      height: Math.max(1, stage.clientHeight - padY),
    };
    const size: Size = {
      width: Math.max(1, image.offsetWidth || viewport.width),
      height: Math.max(1, image.offsetHeight || viewport.height),
    };
    const center: Point = { x: rect.left + rect.width / 2, y: rect.top + rect.height / 2 };
    return { image: size, viewport, center };
  }, []);

  const resetZoom = useCallback(() => {
    pointersRef.current.clear();
    gestureRef.current = null;
    lastTapRef.current = null;
    setGrabbing(false);
    applyZoom(IDENTITY_STATE);
  }, [applyZoom]);

  const moveAlbum = useCallback((direction: number) => {
    if (album.length < 2) return;
    resetZoom();
    setSelectedId(album[(albumIndex + direction + album.length) % album.length].message.id);
  }, [album, albumIndex, resetZoom]);

  // Every newly opened photo starts at a clean 1× fit.
  useEffect(() => {
    setSelectedId(null);
    if (!item) return;
    resetZoom();
  }, [item?.url, item?.message.id, resetZoom]);

  useEffect(
    () => () => {
      if (animationRef.current !== null) window.clearTimeout(animationRef.current);
    },
    [],
  );

  useEffect(() => {
    if (!item) return;
    const onKey = (event: KeyboardEvent) => {
      if (event.key === "Escape") {
        event.preventDefault();
        onClose();
        return;
      }
      if (event.key === "ArrowLeft" || event.key === "ArrowRight") {
        if (album.length < 2) return;
        event.preventDefault();
        moveAlbum(event.key === "ArrowRight" ? 1 : -1);
        return;
      }
      if (event.key === "0") {
        event.preventDefault();
        applyZoom(IDENTITY_STATE, true);
        return;
      }
      const isZoomIn = event.key === "+" || event.key === "=";
      const isZoomOut = event.key === "-" || event.key === "_";
      if (!isZoomIn && !isZoomOut) return;
      const geo = geometry();
      if (!geo) return;
      event.preventDefault();
      const next = isZoomIn ? zoomRef.current.scale * KEY_ZOOM_STEP : zoomRef.current.scale / KEY_ZOOM_STEP;
      applyZoom(zoomAtPoint(zoomRef.current, next, { x: 0, y: 0 }, geo.image, geo.viewport), true);
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [item, album.length, onClose, applyZoom, geometry, moveAlbum]);

  // Native non-passive wheel listener: React registers wheel handlers as
  // passive at the root, where `preventDefault()` is ignored.
  useEffect(() => {
    const stage = stageRef.current;
    if (!item || !stage) return;
    const onWheel = (event: WheelEvent) => {
      const geo = geometry();
      if (!geo) return;
      event.preventDefault();
      const direction = event.deltaY > 0 ? -1 : 1;
      const factor = Math.exp(-event.deltaY * WHEEL_SENSITIVITY);
      const current = zoomRef.current;
      if (direction < 0 && current.scale <= MIN_SCALE) return;
      const anchor = { x: event.clientX - geo.center.x, y: event.clientY - geo.center.y };
      const next = zoomAtPoint(current, current.scale * factor, anchor, geo.image, geo.viewport);
      if (next.scale === current.scale && next.tx === current.tx && next.ty === current.ty) return;
      applyZoom(next);
    };
    stage.addEventListener("wheel", onWheel, { passive: false });
    return () => stage.removeEventListener("wheel", onWheel);
  }, [item, applyZoom, geometry]);

  const handlePointerDown = (event: React.PointerEvent<HTMLDivElement>) => {
    if (event.pointerType === "mouse" && event.button !== 0) return;
    const root = event.currentTarget;
    const kind = classifyTarget(event.target, root, imageRef.current);
    if (kind === "bar" || kind === "other") return;

    const point = { x: event.clientX, y: event.clientY };
    pointersRef.current.set(event.pointerId, point);
    // Pointer capture keeps move/up coming even after the pointer leaves the
    // overlay, so a drag released over the backdrop never looks like a tap.
    try {
      root.setPointerCapture(event.pointerId);
    } catch {
      /* capture is a nicety; the gesture still works without it */
    }

    if (pointersRef.current.size === 1) {
      gestureRef.current = {
        startX: point.x,
        startY: point.y,
        lastX: point.x,
        lastY: point.y,
        scale: zoomRef.current.scale,
        tx: zoomRef.current.tx,
        ty: zoomRef.current.ty,
        moved: false,
        multi: false,
        cancelled: false,
        onImage: kind === "image",
        onBackground: kind === "background",
        pinchDistance: 0,
        pinchMidX: 0,
        pinchMidY: 0,
        pinchScale: 0,
        pinchTx: 0,
        pinchTy: 0,
      };
      if (zoomRef.current.scale > MIN_SCALE) setGrabbing(true);
      return;
    }

    const gesture = gestureRef.current;
    if (!gesture) return;
    if (pointersRef.current.size === 2) {
      const [a, b] = Array.from(pointersRef.current.values());
      if (!a || !b) return;
      gesture.multi = true;
      gesture.pinchDistance = Math.hypot(b.x - a.x, b.y - a.y) || 1;
      gesture.pinchMidX = (a.x + b.x) / 2;
      gesture.pinchMidY = (a.y + b.y) / 2;
      gesture.pinchScale = zoomRef.current.scale;
      gesture.pinchTx = zoomRef.current.tx;
      gesture.pinchTy = zoomRef.current.ty;
    }
  };

  const handlePointerMove = (event: React.PointerEvent<HTMLDivElement>) => {
    const pointers = pointersRef.current;
    if (!pointers.has(event.pointerId)) return;
    pointers.set(event.pointerId, { x: event.clientX, y: event.clientY });
    const gesture = gestureRef.current;
    if (!gesture) return;

    if (pointers.size >= 2) {
      if (gesture.pinchDistance <= 0) return;
      const geo = geometry();
      if (!geo) return;
      const [a, b] = Array.from(pointers.values());
      if (!a || !b) return;
      const distance = Math.hypot(b.x - a.x, b.y - a.y) || 1;
      const midX = (a.x + b.x) / 2;
      const midY = (a.y + b.y) / 2;
      const anchor = { x: gesture.pinchMidX - geo.center.x, y: gesture.pinchMidY - geo.center.y };
      const nextScale = clampScale(gesture.pinchScale * (distance / gesture.pinchDistance));
      const zoomed = zoomAtPoint(
        { scale: gesture.pinchScale, tx: gesture.pinchTx, ty: gesture.pinchTy },
        nextScale,
        anchor,
        geo.image,
        geo.viewport,
      );
      const panned = panBy(zoomed, midX - gesture.pinchMidX, midY - gesture.pinchMidY, geo.image, geo.viewport);
      gesture.moved = true;
      gesture.multi = true;
      applyZoom(panned);
      return;
    }

    const dx = event.clientX - gesture.lastX;
    const dy = event.clientY - gesture.lastY;
    gesture.lastX = event.clientX;
    gesture.lastY = event.clientY;
    if (Math.hypot(event.clientX - gesture.startX, event.clientY - gesture.startY) >= DRAG_THRESHOLD_PX) {
      gesture.moved = true;
    }
    if (zoomRef.current.scale > MIN_SCALE && (dx !== 0 || dy !== 0)) {
      const geo = geometry();
      if (!geo) return;
      applyZoom(panBy(zoomRef.current, dx, dy, geo.image, geo.viewport));
    }
  };

  const finishGesture = (event: React.PointerEvent<HTMLDivElement>, cancelled: boolean) => {
    const pointers = pointersRef.current;
    if (!pointers.has(event.pointerId)) return;
    pointers.delete(event.pointerId);
    const gesture = gestureRef.current;
    if (!gesture) return;
    if (cancelled) gesture.cancelled = true;

    if (pointers.size > 0) {
      // Pinch → one-finger pan: keep the zoom and never treat it as a tap.
      const [remaining] = Array.from(pointers.values());
      if (remaining) {
        gesture.startX = remaining.x;
        gesture.startY = remaining.y;
        gesture.lastX = remaining.x;
        gesture.lastY = remaining.y;
        gesture.scale = zoomRef.current.scale;
        gesture.tx = zoomRef.current.tx;
        gesture.ty = zoomRef.current.ty;
      }
      gesture.moved = true;
      gesture.multi = true;
      return;
    }

    gestureRef.current = null;
    setGrabbing(false);
    if (gesture.cancelled) return;

    const start = { x: gesture.startX, y: gesture.startY };
    const end = { x: event.clientX, y: event.clientY };

    if (
      closesOnBackground({
        downOnBackground: gesture.onBackground,
        start,
        end,
        multiTouch: gesture.multi,
        moved: gesture.moved,
        cancelled: gesture.cancelled,
      })
    ) {
      onClose();
      return;
    }

    if (!gesture.onImage || gesture.multi || gesture.moved) return;

    const geo = geometry();
    if (!geo) return;
    const point = { x: end.x - geo.center.x, y: end.y - geo.center.y };

    const now = Date.now();
    const previous = lastTapRef.current;
    if (previous && now - previous.at <= DOUBLE_TAP_MS && Math.hypot(point.x - previous.x, point.y - previous.y) <= DOUBLE_TAP_SLOP_PX) {
      lastTapRef.current = null;
      applyZoom(toggledZoom(zoomRef.current, point, geo.image, geo.viewport), true);
      return;
    }
    lastTapRef.current = { at: now, ...point };
  };

  if (!item || !currentItem) return null;

  const cursor = grabbing ? "grabbing" : zoom.scale > MIN_SCALE ? "grab" : "zoom-in";

  return (
    <div
      ref={rootRef}
      className="lightbox"
      role="dialog"
      aria-modal="true"
      aria-label={tr("Lightbox626")}
      onPointerDown={handlePointerDown}
      onPointerMove={handlePointerMove}
      onPointerUp={(event) => finishGesture(event, false)}
      onPointerCancel={(event) => finishGesture(event, true)}
    >
      <div className="lightbox-bar">
        <div className="lightbox-meta">
          <span className="lightbox-type">{currentItem.mime ?? "image"}</span>
          {currentItem.size ? <span className="muted">{formatBytes(currentItem.size)}</span> : null}
          <span className="muted">{formatTime(currentItem.message.created_at)}</span>
          {album.length > 1 && <span className="muted">{albumIndex + 1} / {album.length}</span>}
        </div>
        <div className="lightbox-actions">
          {onExport && currentItem.message.media_state === "local" && (
            <button
              type="button"
              className="lightbox-save"
              onClick={() => onExport(currentItem.message)}
            >
              <Icon name="download" size={14} /> {tr("ChatInfoModal290")}
            </button>
          )}
          {onToggleProtect && currentItem.message.media_state === "local" && (
            <button
              type="button"
              className="lightbox-save"
              title={tr("Lightbox627")}
              onClick={() => onToggleProtect(currentItem.message, !currentItem.message.media_protected)}
            >
              {currentItem.message.media_protected ? (
                <>
                  <Icon name="shield" size={14} /> {tr("Lightbox628")}
                </>
              ) : (
                <>
                  <Icon name="shield" size={14} /> {tr("Lightbox629")}
                </>
              )}
            </button>
          )}
          <button className="lightbox-close" onClick={onClose} aria-label={tr("Lightbox630")}>
            <Icon name="x" size={18} />
          </button>
        </div>
      </div>
      {album.length > 1 && <>
        <button type="button" className="lightbox-nav previous" aria-label={tr("albumPrevious")} onClick={() => moveAlbum(-1)}><Icon name="chevron-left" size={22} /></button>
        <button type="button" className="lightbox-nav next" aria-label={tr("albumNext")} onClick={() => moveAlbum(1)}><Icon name="chevron-right" size={22} /></button>
      </>}
      <div className="lightbox-stage" ref={stageRef}>
        {currentItem.message.media_kind === "video" ? <video
          key={currentItem.url}
          className="lightbox-image lightbox-video"
          src={currentItem.url}
          controls
          playsInline
          preload="metadata"
        /> : <img
          ref={imageRef}
          src={currentItem.url}
          alt={tr("Lightbox631")}
          className="lightbox-image"
          draggable={false}
          onLoad={resetZoom}
          style={{
            transform: `translate3d(${zoom.tx}px, ${zoom.ty}px, 0) scale(${zoom.scale})`,
            transition: animated ? "transform 0.2s cubic-bezier(0.2, 0.8, 0.2, 1)" : "none",
            cursor,
          }}
        />}
      </div>
      {currentItem.message.media_kind !== "video" && <div className="lightbox-hint muted small">
        {window.matchMedia("(pointer: coarse)").matches
          ? tr("Lightbox632")
          : tr("Lightbox633")}
      </div>}
    </div>
  );
}
