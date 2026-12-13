// Pure zoom / pan math for the photo lightbox.
//
// The image is laid out at its "fit" size inside the stage (`width: auto;
// height: auto; max-width/height: 100%`) and then transformed with
// `translate3d(tx, ty, 0) scale(scale)` around its centre. `point` values are
// pixels relative to that untransformed centre, which lets the component keep
// the DOM out of the math and makes the rules testable in Node.
//
// Visual mapping for a point `u` in image-local coordinates (origin = centre):
//   viewport = translate + scale * u
// Keeping the point under the cursor fixed while scaling therefore gives:
//   tx' = p - (p - tx) * (scale' / scale)

export const MIN_SCALE = 1;
export const MAX_SCALE = 5;
/** Movement below this many pixels is a tap/click, not a drag. */
export const DRAG_THRESHOLD_PX = 6;
/** Scale used by a double click / double tap on the photo. */
export const DOUBLE_TAP_SCALE = 2.5;
/** Zooming out past this while pinching snaps back to a clean 1×. */
export const SNAP_TO_ONE_BELOW = 1.02;

export interface Size {
  width: number;
  height: number;
}

export interface Point {
  x: number;
  y: number;
}

export interface ZoomState {
  scale: number;
  tx: number;
  ty: number;
}

/** Neutral state: fit-to-screen, no pan. */
export const IDENTITY_STATE: ZoomState = { scale: 1, tx: 0, ty: 0 };

function finite(value: number): number {
  return Number.isFinite(value) ? value : 0;
}

export function clampScale(scale: number): number {
  if (Number.isNaN(scale)) return MIN_SCALE;
  return Math.min(MAX_SCALE, Math.max(MIN_SCALE, scale));
}

/**
 * Keeps the enlarged photo inside the stage. Each axis can travel only by the
 * amount the scaled image overflows the viewport; axes that still fit are
 * pinned to 0, so the photo never leaves a gap on that side.
 */
export function clampPan(
  state: ZoomState,
  image: Size,
  viewport: Size,
): ZoomState {
  const scale = clampScale(state.scale);
  if (scale === MIN_SCALE) return { scale: MIN_SCALE, tx: 0, ty: 0 };
  const roomX = Math.max(0, (finite(image.width) * scale - finite(viewport.width)) / 2);
  const roomY = Math.max(0, (finite(image.height) * scale - finite(viewport.height)) / 2);
  const tx = Math.min(roomX, Math.max(-roomX, finite(state.tx)));
  const ty = Math.min(roomY, Math.max(-roomY, finite(state.ty)));
  return { scale, tx, ty };
}

/**
 * Zooms to `nextScale` while keeping the image point under `point` fixed.
 * Zooming out below `SNAP_TO_ONE_BELOW` lands exactly on 1× with no offset.
 */
export function zoomAtPoint(
  state: ZoomState,
  nextScale: number,
  point: Point,
  image: Size,
  viewport: Size,
): ZoomState {
  const current = clampScale(state.scale);
  const target = clampScale(nextScale);
  if (target < SNAP_TO_ONE_BELOW) return { ...IDENTITY_STATE };
  const ratio = target / current;
  const tx = point.x - (point.x - finite(state.tx)) * ratio;
  const ty = point.y - (point.y - finite(state.ty)) * ratio;
  return clampPan({ scale: target, tx, ty }, image, viewport);
}

/** Moves the already-enlarged photo by `(dx, dy)` with clamping. */
export function panBy(
  state: ZoomState,
  dx: number,
  dy: number,
  image: Size,
  viewport: Size,
): ZoomState {
  return clampPan(
    { scale: state.scale, tx: state.tx + finite(dx), ty: state.ty + finite(dy) },
    image,
    viewport,
  );
}

/**
 * Click / double-tap behaviour: 1× zooms to `DOUBLE_TAP_SCALE` at `point`,
 * anything above 1× returns to the clean fit state.
 */
export function toggledZoom(
  state: ZoomState,
  point: Point,
  image: Size,
  viewport: Size,
): ZoomState {
  if (state.scale > MIN_SCALE + 0.001) return { ...IDENTITY_STATE };
  return zoomAtPoint(state, DOUBLE_TAP_SCALE, point, image, viewport);
}

/** True while the pointer stayed inside the click slop radius. */
export function isTap(
  startX: number,
  startY: number,
  endX: number,
  endY: number,
  threshold: number = DRAG_THRESHOLD_PX,
): boolean {
  return Math.hypot(endX - startX, endY - startY) < threshold;
}

export interface BackgroundTapInput {
  /** The pointer went down on the dark stage/backdrop, not on the photo. */
  downOnBackground: boolean;
  start: Point;
  end: Point;
  /** A second finger touched the screen at any point of the gesture. */
  multiTouch: boolean;
  /** The gesture actually moved past the slop radius before release. */
  moved: boolean;
  /** The browser cancelled the pointer (system gesture, app switch, …). */
  cancelled?: boolean;
}

/**
 * Closing is deliberately strict: the gesture must have started on the
 * backdrop, stayed a single-pointer tap and never turned into a drag or pinch.
 * This is what prevents releasing a panned/pinched photo over the backdrop
 * from dismissing the viewer by accident.
 */
export function closesOnBackground(input: BackgroundTapInput): boolean {
  if (!input.downOnBackground) return false;
  if (input.multiTouch) return false;
  if (input.moved) return false;
  if (input.cancelled) return false;
  return isTap(input.start.x, input.start.y, input.end.x, input.end.y);
}
