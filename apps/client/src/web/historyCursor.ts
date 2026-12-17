export function historyCursor(settings: ReadonlyMap<string, string>, chatId: string, cleared = 0): number {
  return Math.max(cleared, Number(settings.get(`history_cursor:${chatId}`)) || 0);
}

// These keys live only in the account's history database. Never advance the
// page cursor for a local deletion: earlier messages may still be missing.
function deletionKey(id: string): string {
  return `deleted_for_me:${id}`;
}

export function markDeletedForMe(kv: IDBObjectStore, id: string): void {
  kv.put(true, deletionKey(id));
}

/** Both stores must belong to the same read/write transaction. */
export async function putHistoryMessage(
  kv: IDBObjectStore,
  messages: IDBObjectStore,
  message: { id: string },
): Promise<boolean> {
  const hidden = await new Promise<boolean>((resolve, reject) => {
    const lookup = kv.get(deletionKey(message.id));
    lookup.onsuccess = () => resolve(lookup.result === true);
    lookup.onerror = () => reject(lookup.error);
  });
  if (hidden) return false;
  messages.put(message);
  return true;
}
