// Zoom / pan math and gesture rules for the photo lightbox.
//
// The viewer keeps the DOM out of the math: `point` values are pixels relative
// to the image centre, `transform` maps image-local coordinates to the stage as
// `viewport = (tx, ty) + scale * u`. That contract is what these tests pin
// down, together with the "don't dismiss after a drag or pinch" rule.

import assert from "node:assert/strict";
import test from "node:test";

import {
  DOUBLE_TAP_SCALE,
  DRAG_THRESHOLD_PX,
  IDENTITY_STATE,
  MAX_SCALE,
  MIN_SCALE,
  SNAP_TO_ONE_BELOW,
  clampPan,
  clampScale,
  closesOnBackground,
  isTap,
  panBy,
  toggledZoom,
  zoomAtPoint,
} from "../src/lightboxZoom.ts";

const IMAGE = { width: 400, height: 300 };
const VIEWPORT = { width: 600, height: 400 };

/** Where a point of the untransformed image lands on screen. */
function project(state, u) {
  return { x: state.tx + state.scale * u.x, y: state.ty + state.scale * u.y };
}

/** Inverse of `project`, used to check focal-point invariance. */
function unproject(state, p) {
  return { x: (p.x - state.tx) / state.scale, y: (p.y - state.ty) / state.scale };
}

function close(actual, expected, epsilon = 1e-9) {
  assert.ok(Math.abs(actual - expected) <= epsilon, `${actual} ≉ ${expected}`);
}

test("zooming at a focal point keeps the image point under the cursor", () => {
  const point = { x: 40, y: 30 };
  const before = { ...IDENTITY_STATE };
  const under = unproject(before, point);
  const after = zoomAtPoint(before, 2, point, IMAGE, VIEWPORT);

  close(after.scale, 2);
  const landed = project(after, under);
  close(landed.x, point.x);
  close(landed.y, point.y);
});

test("focal-point invariance also holds for a fractional zoom step", () => {
  const point = { x: -25, y: 44 };
  const before = { scale: 1.6, tx: 12, ty: -9 };
  const under = unproject(before, point);
  const after = zoomAtPoint(before, before.scale * 1.35, point, IMAGE, VIEWPORT);
  const landed = project(after, under);
  close(landed.x, point.x, 1e-6);
  close(landed.y, point.y, 1e-6);
});

test("scale is clamped to the 1..5 range", () => {
  assert.equal(clampScale(0.2), MIN_SCALE);
  assert.equal(clampScale(9), MAX_SCALE);
  assert.equal(clampScale(1), 1);
  assert.equal(clampScale(Number.NaN), MIN_SCALE);
  assert.equal(zoomAtPoint(IDENTITY_STATE, 99, { x: 0, y: 0 }, IMAGE, VIEWPORT).scale, MAX_SCALE);
});

test("zooming out below the snap threshold lands exactly on 1x with no offset", () => {
  const zoomed = { scale: 2.5, tx: -60, ty: -45 };
  const snapped = zoomAtPoint(zoomed, SNAP_TO_ONE_BELOW - 0.001, { x: 20, y: 20 }, IMAGE, VIEWPORT);
  assert.deepEqual(snapped, { scale: 1, tx: 0, ty: 0 });

  const stillZoomed = zoomAtPoint(zoomed, SNAP_TO_ONE_BELOW + 0.1, { x: 20, y: 20 }, IMAGE, VIEWPORT);
  assert.ok(stillZoomed.scale > 1.02);
});

test("pan is pinned to zero while the photo fits the stage", () => {
  assert.deepEqual(clampPan({ scale: 1, tx: 120, ty: -80 }, IMAGE, VIEWPORT), {
    scale: 1,
    tx: 0,
    ty: 0,
  });
  // A small image enlarged, but still narrower than the stage, cannot move on X.
  const narrow = clampPan({ scale: 1.4, tx: 999, ty: 999 }, { width: 300, height: 600 }, VIEWPORT);
  assert.equal(narrow.tx, 0);
  assert.equal(narrow.ty, 220);
});

test("panning cannot push the enlarged photo past the stage edges", () => {
  const room = { x: (IMAGE.width * 2 - VIEWPORT.width) / 2, y: (IMAGE.height * 2 - VIEWPORT.height) / 2 };
  assert.deepEqual(room, { x: 100, y: 100 });

  const pushed = panBy({ scale: 2, tx: 0, ty: 0 }, 5000, -5000, IMAGE, VIEWPORT);
  assert.equal(pushed.tx, room.x);
  assert.equal(pushed.ty, -room.y);

  const back = panBy(pushed, -5000, 5000, IMAGE, VIEWPORT);
  assert.equal(back.tx, -room.x);
  assert.equal(back.ty, room.y);
});

test("a drag keeps the current scale and accumulates offsets", () => {
  const once = panBy({ scale: 2.2, tx: 0, ty: 0 }, 10, -6, IMAGE, VIEWPORT);
  assert.equal(once.scale, 2.2);
  assert.equal(once.tx, 10);
  assert.equal(once.ty, -6);
  const twice = panBy(once, 15, 3, IMAGE, VIEWPORT);
  assert.equal(twice.tx, 25);
  assert.equal(twice.ty, -3);
});

test("tap slop separates a clean click from a drag at 6 px", () => {
  assert.equal(DRAG_THRESHOLD_PX, 6);
  assert.equal(isTap(100, 100, 100, 100), true);
  assert.equal(isTap(100, 100, 103, 104), true, "5 px is still a tap");
  assert.equal(isTap(100, 100, 105.9, 100), true, "just under the threshold");
  assert.equal(isTap(100, 100, 106, 100), false, "exactly the threshold is a drag");
  assert.equal(isTap(100, 100, 100, 130), false);
});

test("a tap on the backdrop closes the viewer", () => {
  assert.equal(
    closesOnBackground({
      downOnBackground: true,
      start: { x: 10, y: 10 },
      end: { x: 12, y: 11 },
      multiTouch: false,
      moved: false,
    }),
    true,
  );
});

test("a drag, a pinch, a cancel or a photo press never close the viewer", () => {
  const base = {
    downOnBackground: true,
    start: { x: 10, y: 10 },
    end: { x: 12, y: 11 },
    multiTouch: false,
    moved: false,
  };
  assert.equal(closesOnBackground({ ...base, moved: true }), false);
  assert.equal(closesOnBackground({ ...base, multiTouch: true }), false);
  assert.equal(closesOnBackground({ ...base, cancelled: true }), false);
  assert.equal(closesOnBackground({ ...base, downOnBackground: false }), false);
  // Releasing a panned photo over the backdrop: pointer travelled far.
  assert.equal(
    closesOnBackground({
      downOnBackground: false,
      start: { x: 20, y: 400 },
      end: { x: 500, y: 30 },
      multiTouch: false,
      moved: true,
    }),
    false,
  );
  // Even if `moved` was not flagged, a long travel is not a tap.
  assert.equal(
    closesOnBackground({
      downOnBackground: true,
      start: { x: 20, y: 400 },
      end: { x: 500, y: 30 },
      multiTouch: false,
      moved: false,
    }),
    false,
  );
});

test("click / double tap toggles between fit and 2.5x", () => {
  assert.equal(DOUBLE_TAP_SCALE, 2.5);
  const point = { x: 40, y: 30 };
  const zoomed = toggledZoom(IDENTITY_STATE, point, IMAGE, VIEWPORT);
  assert.equal(zoomed.scale, 2.5);
  const under = unproject(zoomed, point);
  const landed = project(zoomed, under);
  close(landed.x, point.x);
  close(landed.y, point.y);

  assert.deepEqual(toggledZoom(zoomed, point, IMAGE, VIEWPORT), { scale: 1, tx: 0, ty: 0 });
});

test("extreme inputs are ignored instead of producing NaN transforms", () => {
  const state = panBy({ scale: 2, tx: 0, ty: 0 }, Number.NaN, Number.POSITIVE_INFINITY, IMAGE, VIEWPORT);
  assert.equal(Number.isFinite(state.tx), true);
  assert.equal(Number.isFinite(state.ty), true);
  assert.deepEqual(clampPan({ scale: Number.POSITIVE_INFINITY, tx: 0, ty: 0 }, IMAGE, VIEWPORT), {
    scale: MAX_SCALE,
    tx: 0,
    ty: 0,
  });
});
