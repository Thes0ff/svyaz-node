// News-channel UI rules. The module under test is DOM-free, so the same code
// drives the React screens and these Node checks: Russian plurals, who sees a
// composer, when the comment footer is visible, and how a comment thread stays
// separate from the channel feed.

import assert from "node:assert/strict";
import test from "node:test";

import {
  canComment,
  channelBottomMode,
  commentWord,
  commentsCountLabel,
  commentsFooterLabel,
  commentsFooterVisible,
  isChannelPostAuthor,
  isCommentOf,
  isFeedMessage,
  mergeComment,
  subscriberLabel,
} from "../src/channels.ts";
import { plainPreview } from "../src/format.ts";

/** Minimal ChatView-shaped object for the pure rules. */
function chat(overrides = {}) {
  return {
    id: "chat-1",
    kind: "group",
    title: "Новости проекта",
    peer_id: null,
    last_message: null,
    last_message_at: 0,
    unread: 0,
    last_seq: 0,
    role: "member",
    peer_online: false,
    peer_last_seen_at: null,
    pinned_message_id: null,
    avatar_id: null,
    avatar_hash: null,
    description: null,
    peer_read_seq: 0,
    is_pinned_chat: false,
    is_archived: false,
    disappear_ttl_secs: 0,
    muted: false,
    draft: null,
    is_channel: true,
    comments_enabled: true,
    is_official: false,
    ...overrides,
  };
}

/** Minimal MessageView-shaped object. */
function message(id, overrides = {}) {
  return {
    id,
    chat_id: "chat-1",
    sender_id: "user-1",
    is_mine: false,
    kind: "text",
    media_kind: null,
    body: id,
    media_id: null,
    created_at: 1,
    seq: 1,
    status: "sent",
    media_state: "none",
    media_mime: null,
    media_size: null,
    media_duration_ms: null,
    encrypted: true,
    decrypt_error: null,
    reply_to_message_id: null,
    edited_at: null,
    deleted: false,
    reactions: [],
    media_name: null,
    media_protected: false,
    forwarded_from: null,
    requires_update: false,
    thread_root_id: null,
    comments_count: 0,
    views_count: 0,
    ...overrides,
  };
}

test("«комментарий» declines for every awkward Russian count", () => {
  const cases = {
    0: "комментариев",
    1: "комментарий",
    2: "комментария",
    4: "комментария",
    5: "комментариев",
    11: "комментариев",
    14: "комментариев",
    21: "комментарий",
    22: "комментария",
    100: "комментариев",
    101: "комментарий",
    111: "комментариев",
  };
  for (const [count, word] of Object.entries(cases)) {
    assert.equal(commentWord(Number(count)), word, `count ${count}`);
  }
});

test("the footer invites a comment at zero and counts above it", () => {
  assert.equal(commentsFooterLabel(0), "Прокомментировать");
  assert.equal(commentsFooterLabel(1), "1 комментарий");
  assert.equal(commentsFooterLabel(3), "3 комментария");
  assert.equal(commentsFooterLabel(12), "12 комментариев");
  assert.equal(commentsCountLabel(0), "0 комментариев");
  assert.equal(commentsCountLabel(21), "21 комментарий");
});

test("channel subscribers decline like the comments do", () => {
  assert.equal(subscriberLabel(1), "1 подписчик");
  assert.equal(subscriberLabel(3), "3 подписчика");
  assert.equal(subscriberLabel(12), "12 подписчиков");
  assert.equal(subscriberLabel(22), "22 подписчика");
});

test("only channel admins publish posts and see the composer", () => {
  assert.equal(channelBottomMode(chat({ role: "member" })), "mute");
  assert.equal(channelBottomMode(chat({ role: "admin" })), "composer");
  // A regular group is untouched: everyone gets a normal composer.
  assert.equal(channelBottomMode(chat({ is_channel: false, role: "member" })), "composer");

  assert.equal(isChannelPostAuthor(chat({ role: "member" })), false);
  assert.equal(isChannelPostAuthor(chat({ role: "admin" })), true);
  assert.equal(isChannelPostAuthor(chat({ is_channel: false, role: "member" })), true);

  // The official channel is admin-only for everyone below the server admin;
  // the UI still keeps the composer for the promoted admins.
  assert.equal(channelBottomMode(chat({ role: "admin", is_official: true })), "composer");
  assert.equal(channelBottomMode(chat({ role: "member", is_official: true })), "mute");
});

test("the comment footer is hidden when comments are disabled or the post is deleted", () => {
  assert.equal(commentsFooterVisible(chat(), message("post-1")), true);
  assert.equal(commentsFooterVisible(chat({ comments_enabled: false }), message("post-1")), false);
  assert.equal(commentsFooterVisible(chat({ is_channel: false }), message("post-1")), false);
  assert.equal(
    commentsFooterVisible(chat(), message("post-1", { deleted: true })),
    false,
  );
  // Comments themselves never render a footer.
  assert.equal(
    commentsFooterVisible(chat(), message("post-1", { thread_root_id: "root-1" })),
    false,
  );
  assert.equal(canComment(chat()), true);
  assert.equal(canComment(chat({ comments_enabled: false })), false);
});

test("comments are recognised by their root post and never counted as feed rows", () => {
  const post = message("post-1");
  const comment = message("comment-1", { thread_root_id: "post-1", seq: 2 });
  const other = message("comment-2", { thread_root_id: "post-2", seq: 3 });

  assert.equal(isFeedMessage(post), true);
  assert.equal(isFeedMessage(comment), false);
  assert.equal(isCommentOf(comment, "post-1"), true);
  assert.equal(isCommentOf(other, "post-1"), false);
  // A root post is not a comment of itself.
  assert.equal(isCommentOf(post, "post-1"), false);
});

test("channel posts keep a clean one-line preview", () => {
  // The publisher renders the headline as a bold first line; chat lists and the
  // pin bar must not show the raw asterisks.
  assert.equal(
    plainPreview("**Комментарии в каналах**\nВ каналах появились комментарии."),
    "Комментарии в каналах В каналах появились комментарии.",
  );
  assert.equal(plainPreview("> цитата\n**жирный** и `код`"), "цитата жирный и код");
  assert.equal(plainPreview("  несколько\n\nстрок  "), "несколько строк");
  assert.equal(plainPreview(null), "");
});

test("merging a live comment keeps one copy and orders the thread", () => {
  const early = message("c-early", { thread_root_id: "post-1", created_at: 10, seq: 2 });
  const late = message("c-late", { thread_root_id: "post-1", created_at: 30, seq: 4 });
  const middle = message("c-middle", { thread_root_id: "post-1", created_at: 20, seq: 3 });

  let thread = mergeComment([], late);
  thread = mergeComment(thread, early);
  thread = mergeComment(thread, middle);
  assert.deepEqual(
    thread.map((row) => row.id),
    ["c-early", "c-middle", "c-late"],
  );

  // A duplicate delivery (engine echo + WS event) must not create two rows.
  const edited = { ...middle, body: "edited", edited_at: 40 };
  thread = mergeComment(thread, edited);
  assert.equal(thread.length, 3);
  assert.equal(thread.find((row) => row.id === "c-middle").body, "edited");

  // The caller filters by root post before merging, so another thread's
  // comment never reaches this list.
  const incoming = [message("c-other", { thread_root_id: "post-2" })];
  const forThisPost = incoming.filter((row) => isCommentOf(row, "post-1"));
  assert.equal(forThisPost.length, 0);
});
