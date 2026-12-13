// One call room gets exactly one “Звонок завершён” card.
//
// Every session of both accounts receives `CallUpdated`/`CallEnded`, so a naive
// “record on end” writes a card per tab: the caller's window, the callee's
// window and any passive tab of the same account all saw the room. Only the
// initiator's originating window writes the card, and the deterministic
// message id makes a network retry hit the relay's `client_id` idempotency
// check instead of adding a second row.

import type { CallDto } from "./types";

export interface CallHistoryGate {
  /** Room this window actually started (null in passive sessions). */
  startedCallId: string | null;
  /** Rooms this window already recorded. */
  sent: Set<string>;
}

/** `true` only for the initiating window, once per `call_id`. */
export function shouldRecordCallHistory(
  call: Pick<CallDto, "call_id" | "initiator_id">,
  meId: string,
  gate: CallHistoryGate,
): boolean {
  if (call.initiator_id !== meId) return false;
  if (gate.startedCallId !== call.call_id) return false;
  return !gate.sent.has(call.call_id);
}

/**
 * Deterministic `client_id`: the relay returns the existing row for a repeated
 * id, so even two accidental sends collapse into one message.
 */
export function callHistoryMessageId(callId: string): string {
  return `call-${callId}`;
}
