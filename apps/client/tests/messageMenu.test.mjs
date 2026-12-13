// Message action menu — geometry and item rules.
//
// The menu itself lives in React, but everything that decides "does it fit?"
// and "which rows exist?" is pure math in `src/messageMenu.ts`. These tests pin
// down the guarantees the UI relies on: a card opened in any corner stays on
// screen, a very tall message shrinks its preview instead of pushing the
// actions away, a finger that moves 9 px is a scroll (not a long-press), and a
// channel post never offers "Ответить".

import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";

import {
  LONG_PRESS_MOVE_PX,
  MENU_GAP,
  MENU_MARGIN,
  QUICK_REACTIONS,
  desktopMenuLayout,
  longPressCancelled,
  menuCapabilities,
  menuMetaLabel,
  menuSurface,
  messageMenuItems,
  reactionCapacity,
  reactionStrip,
  spotlightLayout,
} from "../src/messageMenu.ts";

const DESKTOP = { width: 1280, height: 720 };
const PHONE = { width: 390, height: 844 };
const PHONE_INSETS = { insetTop: 47, insetBottom: 34 };
const MENU = { width: 220, height: 300 };
const REACTIONS = { width: 260, height: 48 };

function ids(context) {
  return messageMenuItems(menuCapabilities(context)).map((item) => item.id);
}

/** A message in a group chat, as the feed would describe it. */
function groupContext(overrides = {}) {
  return {
    isMine: false,
    isGroup: true,
    isAdmin: false,
    isChannelPost: false,
    isComment: false,
    isOfficial: false,
    canPin: false,
    pinned: false,
    hasBody: true,
    hasLocalMedia: false,
    mediaProtected: false,
    hasSelection: false,
    ...overrides,
  };
}

function assertInside(box, viewport, margin, insetTop = 0, insetBottom = 0) {
  assert.ok(box.left >= margin, `left ${box.left} < ${margin}`);
  assert.ok(
    box.left + box.width <= viewport.width - margin,
    `right ${box.left + box.width} > ${viewport.width - margin}`,
  );
  assert.ok(box.top >= insetTop + margin, `top ${box.top} < ${insetTop + margin}`);
  assert.ok(
    box.top + box.height <= viewport.height - insetBottom - margin,
    `bottom ${box.top + box.height} > ${viewport.height - insetBottom - margin}`,
  );
}

test("desktop card and reactions stay on screen in all four corners and the centre", () => {
  const points = [
    { x: 4, y: 4 },
    { x: DESKTOP.width - 4, y: 4 },
    { x: 4, y: DESKTOP.height - 4 },
    { x: DESKTOP.width - 4, y: DESKTOP.height - 4 },
    { x: DESKTOP.width / 2, y: DESKTOP.height / 2 },
  ];
  for (const point of points) {
    const layout = desktopMenuLayout({
      point,
      menu: MENU,
      reactions: REACTIONS,
      viewport: DESKTOP,
    });
    assertInside(layout.menu, DESKTOP, MENU_MARGIN);
    assertInside(layout.reactions, DESKTOP, MENU_MARGIN);
    // The capsule always sits above the card, separated by the gap.
    assert.ok(
      layout.reactions.top + layout.reactions.height + MENU_GAP <= layout.menu.top + 0.5,
      `capsule overlaps the card at ${point.x},${point.y}`,
    );
  }
});

test("desktop menu flips above the cursor near the bottom edge", () => {
  const low = desktopMenuLayout({
    point: { x: 640, y: DESKTOP.height - 6 },
    menu: MENU,
    reactions: REACTIONS,
    viewport: DESKTOP,
  });
  assert.ok(low.menu.top < DESKTOP.height - 6, "card should be raised above the cursor");

  const high = desktopMenuLayout({
    point: { x: 640, y: 40 },
    menu: MENU,
    reactions: REACTIONS,
    viewport: DESKTOP,
  });
  assert.ok(high.menu.top > 40, "card should open below the cursor");
});

test("desktop layout respects phone safe-area insets and clamps an oversized card", () => {
  const layout = desktopMenuLayout({
    point: { x: 20, y: 20 },
    menu: { width: 400, height: 4000 },
    reactions: REACTIONS,
    viewport: PHONE,
    ...PHONE_INSETS,
  });
  assertInside(layout.menu, PHONE, MENU_MARGIN, PHONE_INSETS.insetTop, PHONE_INSETS.insetBottom);
  assertInside(
    layout.reactions,
    PHONE,
    MENU_MARGIN,
    PHONE_INSETS.insetTop,
    PHONE_INSETS.insetBottom,
  );
  assert.ok(layout.menu.height <= layout.menu.maxHeight);
  assert.ok(layout.menu.width <= PHONE.width - MENU_MARGIN * 2);
});

test("spotlight keeps a short message between capsule and actions", () => {
  const layout = spotlightLayout({
    viewport: PHONE,
    bubble: { top: 400, left: 10, width: 260, height: 44 },
    preview: { width: 260, height: 44 },
    actions: { width: 220, height: 300 },
    reactions: { width: 250, height: 48 },
    ...PHONE_INSETS,
  });
  assert.equal(layout.side, "left");
  for (const box of [layout.reactions, layout.preview, layout.actions]) {
    assertInside(box, PHONE, MENU_MARGIN, PHONE_INSETS.insetTop, PHONE_INSETS.insetBottom);
  }
  const ordered = [layout.reactions, layout.preview, layout.actions];
  for (let i = 1; i < ordered.length; i += 1) {
    assert.ok(
      ordered[i].top >= ordered[i - 1].top + ordered[i - 1].height,
      "capsule → preview → actions must not overlap",
    );
  }
});

test("spotlight shrinks a very tall preview so the actions still fit", () => {
  const layout = spotlightLayout({
    viewport: PHONE,
    bubble: { top: 100, left: 10, width: 300, height: 600 },
    preview: { width: 300, height: 600 },
    actions: { width: 220, height: 380 },
    reactions: { width: 250, height: 48 },
    ...PHONE_INSETS,
  });
  for (const box of [layout.reactions, layout.preview, layout.actions]) {
    assertInside(box, PHONE, MENU_MARGIN, PHONE_INSETS.insetTop, PHONE_INSETS.insetBottom);
  }
  assert.ok(layout.preview.height < 600, "the preview is capped and scrolls inside");
  assert.equal(layout.actions.height, 380, "actions keep their full height");
});

test("spotlight aligns a sent message to the right and stays inside the screen", () => {
  const layout = spotlightLayout({
    viewport: PHONE,
    bubble: { top: 500, left: 120, width: 250, height: 60 },
    preview: { width: 250, height: 60 },
    actions: { width: 240, height: 330 },
    reactions: { width: 250, height: 48 },
    ...PHONE_INSETS,
  });
  assert.equal(layout.side, "right");
  assert.equal(layout.actions.left + layout.actions.width, 370);
  assert.equal(layout.preview.left + layout.preview.width, 370);
  assertInside(layout.actions, PHONE, MENU_MARGIN, PHONE_INSETS.insetTop, PHONE_INSETS.insetBottom);
});

test("a 9 px finger move cancels the long-press, 8 px does not", () => {
  assert.equal(LONG_PRESS_MOVE_PX, 8);
  assert.equal(longPressCancelled(0, 0), false);
  assert.equal(longPressCancelled(8, 0), false);
  assert.equal(longPressCancelled(0, -8), false);
  assert.equal(longPressCancelled(9, 0), true);
  assert.equal(longPressCancelled(0, 9), true);
  assert.equal(longPressCancelled(-4, 12), true);
  assert.equal(longPressCancelled(3, 3, 2), true);
});

test("own text message offers edit, pin and delete-for-everyone", () => {
  assert.deepEqual(
    ids(groupContext({ isMine: true, canPin: true })),
    ["copy", "reply", "edit", "pin", "forward", "delete", "delete-all"],
  );
});

test("foreign message from a member cannot edit, pin or wipe for everyone", () => {
  assert.deepEqual(
    ids(groupContext()),
    ["copy", "reply", "forward", "delete"],
  );
});

test("a selected fragment replaces the plain copy row", () => {
  assert.deepEqual(
    ids(groupContext({ hasSelection: true })),
    ["copy-selection", "reply", "forward", "delete"],
  );
});

test("local media adds save and protect rows", () => {
  const rows = messageMenuItems(
    menuCapabilities(
      groupContext({ isMine: true, hasBody: false, hasLocalMedia: true }),
    ),
  );
  assert.deepEqual(
    rows.map((item) => item.id),
    ["reply", "forward", "save", "protect", "delete", "delete-all"],
  );
  // The copy row disappears without text or a caption.
  assert.ok(!rows.some((item) => item.id === "copy" || item.id === "copy-selection"));
  // Save/protect are ordinary rows; the destructive ones are red.
  const danger = rows.filter((item) => item.danger).map((item) => item.id);
  assert.deepEqual(danger, ["delete", "delete-all"]);
});

test("a downloaded file's save row matches the platform action", () => {
  const rows = messageMenuItems(
    menuCapabilities(
      groupContext({
        hasBody: false,
        hasLocalMedia: true,
        fileAction: { label: "Открыть папку", icon: "folder" },
      }),
    ),
  );
  const save = rows.find((item) => item.id === "save");
  assert.equal(save.label, "Открыть папку");
  assert.equal(save.icon, "folder");
  // Without a platform hint the row keeps the honest default.
  const fallback = messageMenuItems(
    menuCapabilities(groupContext({ hasBody: false, hasLocalMedia: true })),
  ).find((item) => item.id === "save");
  assert.equal(fallback.label, "Сохранить");
  assert.equal(fallback.icon, "download");
});

test("a channel post is not answerable with a reply", () => {
  const rows = ids(
    groupContext({ isMine: true, isAdmin: true, isChannelPost: true, canPin: false }),
  );
  assert.ok(!rows.includes("reply"));
  assert.ok(rows.includes("copy"));
  assert.ok(rows.includes("delete-all"));
});

test("comments cannot be pinned and its author edits it", () => {
  const rows = ids(
    groupContext({ isMine: true, isComment: true, canPin: true, allowReply: false }),
  );
  assert.ok(!rows.includes("pin"), "pin is not a comment action");
  assert.ok(!rows.includes("reply"), "the comment thread has no reply editor");
  assert.ok(rows.includes("edit"));
});

test("the official news channel: members only react, admins edit and moderate", () => {
  // A member looking at a post authored by someone else: read-only.
  const memberRows = ids(
    groupContext({
      isMine: false,
      isOfficial: true,
      isChannelPost: true,
      canPin: false,
    }),
  );
  assert.ok(!memberRows.includes("edit"));
  assert.ok(!memberRows.includes("delete-all"));
  assert.ok(!memberRows.includes("reply"));

  // A channel admin may edit, pin and delete any post, even one authored by
  // another account (e.g. a system/news account).
  const adminRows = ids(
    groupContext({
      isMine: false,
      isAdmin: true,
      isOfficial: true,
      isChannelPost: true,
      canPin: true,
    }),
  );
  assert.ok(adminRows.includes("edit"));
  assert.ok(adminRows.includes("delete-all"));
  assert.ok(adminRows.includes("pin"));
  assert.ok(!adminRows.includes("reply"));
});

test("surface: coarse pointer always means the spotlight", () => {
  assert.equal(menuSurface(1280, true), "mobile");
  assert.equal(menuSurface(720, false), "mobile");
  assert.equal(menuSurface(768, false), "mobile");
  assert.equal(menuSurface(1024, false), "desktop");
});

test("reaction capsule shrinks to a row plus an expander on narrow screens", () => {
  assert.equal(reactionStrip(QUICK_REACTIONS, 366).overflow.length, 0);
  const narrow = reactionStrip(QUICK_REACTIONS, 240);
  assert.ok(narrow.visible.length >= 1);
  assert.ok(narrow.overflow.length > 0);
  assert.equal(
    narrow.visible.length + narrow.overflow.length,
    QUICK_REACTIONS.length,
  );
  assert.equal(reactionCapacity(0), 1);
});

test("the meta line shows the edit mark next to the send time", () => {
  assert.equal(menuMetaLabel("23:18", false), "23:18");
  assert.equal(menuMetaLabel("23:18", true), "изм. 23:18");
  assert.equal(menuMetaLabel("", true), "изм.");
  assert.equal(menuMetaLabel("", false), "");
});

test("the old per-bubble menu button is gone and the overlay is mounted once", () => {
  const dir = new URL("../src/components/", import.meta.url);
  const read = (name) => readFileSync(new URL(name, dir), "utf8");

  for (const name of ["MessageBubble.tsx", "ChatView.tsx", "ChannelComments.tsx"]) {
    const source = read(name);
    assert.ok(!source.includes("bubble-menu"), `${name} still references the old popover`);
    assert.ok(!source.includes("⋮"), `${name} still renders the old three-dot button`);
  }

  assert.ok(
    !read("MessageBubble.tsx").includes("MessageActionMenu"),
    "a bubble must not own a menu",
  );
  assert.equal(read("ChatView.tsx").split("<MessageActionMenu").length - 1, 1);
  assert.equal(read("ChannelComments.tsx").split("<MessageActionMenu").length - 1, 1);
});

// Windows P0-1: the menu layer was `inset: 0`, so an open menu covered the
// 28 px native window bar and the window could not be dragged or closed until
// the menu was dismissed. The layer and its dim backdrop now start under it.
test("menus never cover the Windows title bar", () => {
  const src = (rel) => readFileSync(new URL(rel, import.meta.url), "utf8");
  const css = src("../src/styles.css");
  const rules = [
    [".msg-menu-layer", /\.msg-menu-layer\s*\{[^}]*top: var\(--titlebar-height\);/],
    [".msg-menu-dim", /\.msg-menu-dim\s*\{[^}]*top: var\(--titlebar-height\);/],
  ];
  for (const [selector, pattern] of rules) {
    assert.match(css, pattern, `${selector} starts below the native title bar`);
  }
  const insets = src("../src/chromeInsets.ts");
  assert.match(insets, /--titlebar-height/, "the JS clamp reads the same variable");
  assert.match(insets, /padding-top:env\(safe-area-inset-top\)/, "safe-area still applies");
});
