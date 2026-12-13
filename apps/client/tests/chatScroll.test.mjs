// Message-feed scroll pinning. These cases mirror the 0.1.7 regression: opening
// a long chat landed somewhere in the middle because the old `scrollTop` / pin
// flag were reused and the programmatic jump was a smooth animation.

import assert from "node:assert/strict";
import test from "node:test";

import {
  BOTTOM_THRESHOLD,
  createFeedScrollState,
  distanceFromBottom,
  isAtBottom,
  jumpCompleted,
  jumpRequested,
  shouldFollow,
  showJumpButton,
  switchChat,
  userScrolled,
  userScrolledUp,
} from "../src/chatScroll.ts";

/** Viewport of the feed; `scrollTop` is clamped like a real scroll container. */
function viewport(scrollTop, scrollHeight, clientHeight) {
  const max = Math.max(0, scrollHeight - clientHeight);
  return {
    scrollTop: Math.min(Math.max(0, scrollTop), max),
    scrollHeight,
    clientHeight,
  };
}

const AT_END = (scrollHeight, clientHeight) =>
  viewport(scrollHeight, scrollHeight, clientHeight);

test("a fresh state is pinned and hides the jump button", () => {
  const state = createFeedScrollState("chat-a");
  assert.equal(state.chatId, "chat-a");
  assert.equal(state.pinnedToBottom, true);
  assert.equal(showJumpButton(state), false);
  assert.equal(shouldFollow(state), true);
});

test("switching chats always re-pins (short → long and long → long)", () => {
  // Long chat where the user deliberately scrolled up into history.
  let state = createFeedScrollState("long-a");
  state = userScrolled(state, viewport(400, 20000, 600));
  assert.equal(state.pinnedToBottom, false);
  assert.equal(showJumpButton(state), true);

  const toLong = switchChat(state, "long-b");
  assert.equal(toLong.chatId, "long-b");
  assert.equal(toLong.pinnedToBottom, true, "long → long must start at the end");
  assert.equal(showJumpButton(toLong), false, "no button flash while settling");

  const toShort = switchChat(toLong, "short");
  assert.equal(toShort.pinnedToBottom, true, "short chat is pinned too");
  assert.equal(showJumpButton(toShort), false);
});

test("the same chat id does not reset the pin on message updates", () => {
  const state = createFeedScrollState("chat-a");
  const scrolled = userScrolled(state, viewport(0, 3000, 600));
  assert.equal(scrolled.pinnedToBottom, false);
  assert.equal(switchChat(scrolled, "chat-a"), scrolled);
});

test("content growth while pinned stays at the bottom and shows no button", () => {
  let state = createFeedScrollState("chat-a");
  // Chat opened at the end of a 2000 px feed.
  state = jumpCompleted(state, AT_END(2000, 600));
  assert.equal(state.pinnedToBottom, true);

  // Images finish loading: the feed grows to 2750 px before the observer fires.
  assert.equal(shouldFollow(state), true);
  state = jumpCompleted(state, AT_END(2750, 600));
  assert.equal(state.pinnedToBottom, true);
  assert.equal(showJumpButton(state), false);
  assert.equal(distanceFromBottom(AT_END(2750, 600)), 0);
});

test("content growth while reading history does not move the feed", () => {
  let state = createFeedScrollState("chat-a");
  state = userScrolled(state, viewport(500, 4000, 600));
  assert.equal(state.pinnedToBottom, false);
  assert.equal(shouldFollow(state), false, "no snap while the user reads history");
  assert.equal(showJumpButton(state), true);
});

test("manual scroll up unpins and shows the button", () => {
  const state = jumpCompleted(createFeedScrollState("chat-a"), AT_END(2000, 600));

  const far = userScrolled(state, viewport(700, 2000, 600));
  assert.equal(far.pinnedToBottom, false);
  assert.equal(showJumpButton(far), true);

  // A wheel/touch gesture up unpins even when still within the threshold.
  const gesture = userScrolledUp(state);
  assert.equal(gesture.pinnedToBottom, false);
  assert.equal(showJumpButton(gesture), true);
});

test("scrolling back to the end re-pins and hides the button", () => {
  let state = userScrolled(createFeedScrollState("chat-a"), viewport(200, 2000, 600));
  assert.equal(showJumpButton(state), true);
  state = userScrolled(state, AT_END(2000, 600));
  assert.equal(state.pinnedToBottom, true);
  assert.equal(showJumpButton(state), false);
});

test("the down button hides during the jump and re-pins at the end", () => {
  let state = userScrolled(createFeedScrollState("chat-a"), viewport(100, 5000, 600));
  assert.equal(showJumpButton(state), true);

  state = jumpRequested(state);
  assert.equal(state.settling, true);
  assert.equal(showJumpButton(state), false, "button hides immediately");

  // Intermediate smooth-animation frames must not unpin it.
  state = userScrolled(state, viewport(1500, 5000, 600));
  assert.equal(state.settling, true);
  assert.equal(showJumpButton(state), false);

  state = jumpCompleted(state, AT_END(5000, 600));
  assert.equal(state.pinnedToBottom, true);
  assert.equal(showJumpButton(state), false);
});

test("a jump that was interrupted settles unpinned and restores the button", () => {
  let state = jumpRequested(createFeedScrollState("chat-a"));
  state = jumpCompleted(state, viewport(900, 5000, 600));
  assert.equal(state.settling, false);
  assert.equal(state.pinnedToBottom, false);
  assert.equal(showJumpButton(state), true);
});

test("scroll events during settling are ignored", () => {
  const settling = switchChat(createFeedScrollState("chat-a"), "chat-b");
  assert.equal(settling.settling, true);
  assert.equal(userScrolled(settling, viewport(0, 9000, 600)), settling);
});

test("threshold: exactly 90 px from the end still counts as bottom", () => {
  const border = viewport(2000 - 600 - BOTTOM_THRESHOLD, 2000, 600);
  assert.equal(distanceFromBottom(border), BOTTOM_THRESHOLD);
  assert.equal(isAtBottom(border), true);
  assert.equal(isAtBottom(viewport(2000 - 600 - BOTTOM_THRESHOLD - 1, 2000, 600)), false);
  // A feed shorter than the viewport never reports a negative distance.
  assert.equal(distanceFromBottom({ scrollTop: 0, scrollHeight: 200, clientHeight: 600 }), 0);
});

// A jump (search hit, pinned message, reply, profile media) deliberately leaves
// the feed centred on an old row. From then on the feed must behave exactly like
// “reading history”: later content growth (image decode, a late media height, the
// composer resizing) must never snap it back to the bottom and hide the target.
test("a centred jump is not re-pinned by late content growth", () => {
  let state = createFeedScrollState("chat-a");
  // Jump starts: request, then the target lands in the middle of a long feed.
  state = jumpRequested(state);
  state = jumpCompleted(state, viewport(4000, 20000, 600));
  assert.equal(state.pinnedToBottom, false, "a centred target is not the bottom");
  assert.equal(showJumpButton(state), true);
  assert.equal(shouldFollow(state), false);

  // A photo below the target finishes decoding and the content grows.
  const grown = viewport(4000, 21400, 600);
  assert.equal(shouldFollow(state), false, "growth must not snap to the end");
  // Even the scroll event the browser fires after the growth stays unpinned.
  state = userScrolled(state, grown);
  assert.equal(state.pinnedToBottom, false);
  assert.equal(showJumpButton(state), true);
});

test("a jump explicitly asks the feed to follow again only via jumpRequested", () => {
  // After a centred jump the state is unpinned; `jumpRequested` is the one
  // transition that re-pins without a scroll to the real bottom.
  let state = jumpCompleted(
    jumpRequested(createFeedScrollState("chat-a")),
    viewport(3000, 12000, 600),
  );
  assert.equal(shouldFollow(state), false);

  state = jumpRequested(state);
  assert.equal(shouldFollow(state), true);
  state = jumpCompleted(state, AT_END(12500, 600));
  assert.equal(state.pinnedToBottom, true);
  assert.equal(showJumpButton(state), false);
});

test("a late media height after a jump keeps the target untouched", () => {
  // Minimal model of the ChatView ResizeObserver: while a jump is active, the
  // feed re-centres on the target instead of following the bottom. The scroll
  // state stays unpinned across every growth tick.
  let state = jumpCompleted(
    jumpRequested(createFeedScrollState("chat-a")),
    viewport(1000, 8000, 600),
  );
  for (const height of [8100, 8600, 9000, 9850]) {
    assert.equal(shouldFollow(state), false, `growth to ${height} must not follow`);
    state = userScrolled(state, viewport(1000, height, 600));
    assert.equal(state.pinnedToBottom, false);
  }
});
