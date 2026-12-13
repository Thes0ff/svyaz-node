// The “Вы:” prefix in the chat list.
//
// It is purely cosmetic and must never lie: channels and «Избранное» have no
// conversational “me vs peer”, and a placeholder/empty tail has no author.
// The sender id itself comes from the locally decrypted tail message, so the
// relay never learns who wrote what in an E2E chat.

export interface ChatPreviewFlags {
  kind: string;
  is_channel?: boolean;
  is_official?: boolean;
  last_message?: string | null;
  last_message_sender_id?: string | null;
}

/** `true` when the previewed tail is the current account's own message. */
export function showsOwnPrefix(chat: ChatPreviewFlags, meId: string | null): boolean {
  if (!meId) return false;
  if (chat.kind === "saved") return false;
  if (chat.is_channel === true || chat.is_official === true) return false;
  if (!chat.last_message) return false;
  if (!chat.last_message_sender_id) return false;
  return chat.last_message_sender_id === meId;
}
