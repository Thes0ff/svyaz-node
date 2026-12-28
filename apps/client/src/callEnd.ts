/** Deduplicates end signals that can race across HTTP, WebSocket and native UI. */
export interface CallEndDeduper {
  claim: (callId: string) => boolean;
  has: (callId: string) => boolean;
}

/** Local identity for SFU sessions, whose wire events only carry chat_id. */
export function createCallSessionId(chatId: string, generation: number): string {
  return `${chatId}:${generation}`;
}

export function createCallEndDeduper(limit = 128): CallEndDeduper {
  const ended = new Set<string>();
  const capacity = Math.max(1, Math.trunc(limit) || 128);
  return {
    has: id => ended.has(id),
    claim(callId: string): boolean {
      if (!callId || ended.has(callId)) return false;
      ended.add(callId);
      if (ended.size > capacity) {
        const oldest = ended.values().next().value;
        if (oldest !== undefined) ended.delete(oldest);
      }
      return true;
    },
  };
}
