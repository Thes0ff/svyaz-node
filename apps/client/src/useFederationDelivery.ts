import { useEffect, useState } from 'react';
import { stage5 } from './stage5';
import type { DeliveryMap } from './federationDelivery';
import type { MessageView } from './types';

type Snapshot = { off: boolean; states: DeliveryMap };

// Poll only while viewing a federated chat. A previous chat's response must
// never supply acknowledgements in the current conversation.
export function useFederationDelivery(chatId: string | undefined, messages: MessageView[]) {
  const [snapshot, setSnapshot] = useState<(Snapshot & { chatId: string })>();
  const ids = JSON.stringify(chatId ? messages.filter(m => m.chat_id === chatId && m.is_mine && !m.deleted)
    .map(m => m.id).slice(-500) : []);
  useEffect(() => {
    if (!chatId) return;
    let cancelled = false;
    let timeout: number;
    const refresh = async () => {
      try {
        const result = await stage5<Snapshot>('POST', '/api/federation/delivery', {
          chat_id: chatId, message_ids: JSON.parse(ids),
        });
        if (!cancelled) setSnapshot({ ...result, chatId });
      } catch {
        // Keep confirmed states on a transient failure. Older servers have
        // node info but no per-message delivery endpoint.
        try {
          const info = await stage5<{federation_mode: string}>('GET', '/api/node/info');
          if (!cancelled) setSnapshot(prev => ({ chatId, off: info.federation_mode === 'off',
            states: prev?.chatId === chatId ? prev.states : {} }));
        } catch { /* disconnected */ }
      }
      if (!cancelled) timeout = window.setTimeout(refresh, 5000);
    };
    void refresh();
    return () => { cancelled = true; window.clearTimeout(timeout); };
  }, [chatId, ids]);
  if (!chatId) return undefined;
  return snapshot?.chatId === chatId ? snapshot : { off: false, states: {} };
}
