export type Delivery = 'pending' | 'retry' | 'dead' | 'delivered';
export type DeliveryMap = Record<string, Delivery>;

/** Local chats have no map. Missing acknowledgements (including old nodes)
 * must never turn into a delivery tick, even for one item in an album. */
export function deliveryState(items: readonly {id: string}[], states?: DeliveryMap) {
  if (!states) return undefined;
  const values = items.map(({id}) => states[id]);
  for (const state of ['dead', 'retry', 'pending'] as const) {
    if (values.includes(state)) return state;
  }
  return values.every(value => value === 'delivered') ? 'delivered' : 'unknown';
}
