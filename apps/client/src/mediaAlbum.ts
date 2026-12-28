import type { MessageView } from "./types";

const LIMIT = 10;

export function validAlbumId(value: unknown): string | null {
  return typeof value === "string" && value.length <= 128 && value.trim() && [...value].length <= 64 ? value : null;
}

export function visualKind(kind: string | null) {
  return kind === "photo" || kind === "image" || kind === "video";
}

function newAlbumId() {
  return Array.from(crypto.getRandomValues(new Uint8Array(16)), b => b.toString(16).padStart(2, "0")).join("");
}

/** Plan each contiguous run separately so files never change position in the queue. */
export function planMedia<T extends { kind: string }>(items: readonly T[], caption: string, replyTo: string | null = null) {
  const plan: { item: T; albumId: string | null; caption: string | null; replyTo: string | null }[] = [];
  for (let start = 0; start < items.length;) {
    let end = start + 1;
    if (visualKind(items[start].kind)) {
      while (end < items.length && end - start < LIMIT && visualKind(items[end].kind)) end++;
    }
    const albumId = end > start + 1 ? newAlbumId() : null;
    for (let i = start; i < end; i++) {
      plan.push({ item: items[i], albumId, caption: i === 0 && caption ? caption : null,
        replyTo: albumId && i === 0 ? replyTo : null });
    }
    start = end;
  }
  return plan;
}

function albumKey(m: MessageView) {
  return m.kind === "media" && visualKind(m.media_kind) && !m.deleted && !m.requires_update && !m.decrypt_error
    ? validAlbumId(m.album_id) : null;
}

export function groupAlbums(messages: readonly MessageView[], unreadId?: string | null) {
  const rows: { message: MessageView; album?: MessageView[] }[] = [];
  for (const m of messages) {
    const row = rows[rows.length - 1];
    const first = row?.message;
    const key = albumKey(m);
    if (key && first && key === albumKey(first) && (row.album?.length ?? 1) < LIMIT &&
        (unreadId == null || m.id !== unreadId) && m.chat_id === first.chat_id && m.sender_id === first.sender_id &&
        m.thread_root_id === first.thread_root_id && !m.body &&
        (!m.reply_to_message_id || m.reply_to_message_id === first.reply_to_message_id) &&
        new Date(m.created_at).toDateString() === new Date(first.created_at).toDateString()) {
      (row.album ??= [first]).push(m);
    } else rows.push({ message: m });
  }
  return rows;
}

const patterns: Record<number, number[]> = {
  5: [2,3], 6: [3,3], 7: [2,3,2], 8: [2,3,3], 9: [3,3,3], 10: [2,3,3,2],
};

/** Explicit grid lines keep seams uniform, including where two columns meet three. */
export function albumLayout(items: readonly MessageView[]) {
  const n = items.length;
  const wide = items.every(m => (m.media_height ?? 0) > 0 && (m.media_width ?? 0) > 1.2 * (m.media_height ?? 0));
  const cell = (x: number, y: number, w = 1, h = 1) => ({ gridColumn: `${x}/${x+w}`, gridRow: `${y}/${y+h}` });
  const tracks = (count: number) => Array(count).fill("1fr").join(" ");
  if (n === 2) return wide
    ? { columns: "1fr", rows: tracks(2), aspectRatio: 0.9, cells: [cell(1,1), cell(1,2)] }
    : { columns: tracks(2), rows: "1fr", aspectRatio: 1.35, cells: [cell(1,1), cell(2,1)] };
  if (n === 3 || n === 4) return wide
    ? { columns: tracks(n-1), rows: "3fr 2fr", aspectRatio: 1.15,
        cells: [cell(1,1,n-1), ...items.slice(1).map((_,i) => cell(i+1,2))] }
    : { columns: "5fr 3fr", rows: tracks(n-1), aspectRatio: n === 4 ? 0.98 : 1.15,
        cells: [cell(1,1,1,n-1), ...items.slice(1).map((_,i) => cell(2,i+1))] };
  const counts = patterns[n] ?? [1];
  return { columns: tracks(6), rows: counts.map(c => c === 2 ? "1.25fr" : "1fr").join(" "),
    aspectRatio: (wide ? 3.2 : 2.45) / counts.length,
    cells: counts.flatMap((count, row) => Array.from({length: count}, (_, i) => cell(1+i*6/count, row+1, 6/count))) };
}
