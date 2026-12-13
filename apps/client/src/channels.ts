// Pure rules for news channels. Kept DOM-free and dependency-free so the same
// logic is unit-tested in Node (`tests/channelsUi.test.mjs`) and used by the UI.

import type { ChatView, MessageView } from "./types";

/** Declension of «комментарий» for a count. */
export function commentWord(count: number): string {
  const n = Math.abs(Math.trunc(count));
  const mod100 = n % 100;
  if (mod100 >= 11 && mod100 <= 14) return "комментариев";
  const mod10 = n % 10;
  if (mod10 === 1) return "комментарий";
  if (mod10 >= 2 && mod10 <= 4) return "комментария";
  return "комментариев";
}

/** Footer label under a channel post. Zero comments is the call to action. */
export function commentsFooterLabel(count: number): string {
  const n = Math.max(0, Math.trunc(count));
  if (n === 0) return "Прокомментировать";
  return `${n} ${commentWord(n)}`;
}

/** Short label for the comments screen subtitle (always shows the number). */
export function commentsCountLabel(count: number): string {
  const n = Math.max(0, Math.trunc(count));
  return `${n} ${commentWord(n)}`;
}

/** Declension of «подписчик» for the channel header. */
export function subscriberLabel(count: number): string {
  const n = Math.abs(Math.trunc(count));
  const mod100 = n % 100;
  let word = "подписчиков";
  if (mod100 < 11 || mod100 > 14) {
    const mod10 = n % 10;
    if (mod10 === 1) word = "подписчик";
    else if (mod10 >= 2 && mod10 <= 4) word = "подписчика";
  }
  return `${n} ${word}`;
}

/**
 * The comment footer is shown only for feed posts (not for comments
 * themselves) of a channel that allows comments, and never on a deleted post.
 */
export function commentsFooterVisible(
  chat: Pick<ChatView, "is_channel" | "comments_enabled">,
  post: Pick<MessageView, "deleted" | "thread_root_id">,
): boolean {
  if (!chat.is_channel || !chat.comments_enabled) return false;
  if (post.deleted) return false;
  return post.thread_root_id === null || post.thread_root_id === undefined;
}

/** Official channels are read-only for everyone except their admins. */
export function isChannelPostAuthor(chat: ChatView): boolean {
  return !chat.is_channel || chat.role === "admin";
}

/** What sits under the feed: a real composer, a mute toggle, or nothing. */
export type ChannelBottomMode = "composer" | "mute";

export function channelBottomMode(chat: ChatView): ChannelBottomMode {
  if (!chat.is_channel) return "composer";
  return chat.role === "admin" ? "composer" : "mute";
}

/** True when the message belongs to the given feed post's comment thread. */
export function isCommentOf(message: Pick<MessageView, "thread_root_id">, postId: string): boolean {
  return message.thread_root_id === postId;
}

/** Feed messages only: comments never leak into the channel timeline. */
export function isFeedMessage(message: Pick<MessageView, "thread_root_id">): boolean {
  return message.thread_root_id === null || message.thread_root_id === undefined;
}

/** Merge a live comment into an existing thread, de-duplicated and ordered. */
export function mergeComment(list: MessageView[], incoming: MessageView): MessageView[] {
  const index = list.findIndex((item) => item.id === incoming.id);
  const next =
    index >= 0
      ? list.map((item) => (item.id === incoming.id ? incoming : item))
      : [...list, incoming];
  next.sort((a, b) => a.created_at - b.created_at || a.seq - b.seq);
  return next;
}

/** Full comments screen availability for a regular participant. */
export function canComment(chat: ChatView): boolean {
  return chat.is_channel && chat.comments_enabled;
}
