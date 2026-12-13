// Одна комната — одна карточка «Звонок завершён».
//
// Both accounts and every tab receive `CallEnded`; only the initiator acting
// from the window that actually pressed “call” may write the card, and the
// same `call_id` is written once. The deterministic message id is the second
// line of defence against a network retry.

import assert from "node:assert/strict";
import test from "node:test";

import { callHistoryMessageId, shouldRecordCallHistory } from "../src/callHistory.ts";

const call = { call_id: "c-1", initiator_id: "u1" };

test("the initiating window records the card once", () => {
  const gate = { startedCallId: "c-1", sent: new Set() };
  assert.equal(shouldRecordCallHistory(call, "u1", gate), true);
  gate.sent.add("c-1");
  assert.equal(shouldRecordCallHistory(call, "u1", gate), false, "repeated CallEnded");
});

test("passive tabs of the initiator stay silent", () => {
  const gate = { startedCallId: null, sent: new Set() };
  assert.equal(shouldRecordCallHistory(call, "u1", gate), false);
});

test("a window that started another room stays silent", () => {
  const gate = { startedCallId: "c-0", sent: new Set() };
  assert.equal(shouldRecordCallHistory(call, "u1", gate), false);
});

test("the callee never writes the card", () => {
  const gate = { startedCallId: "c-1", sent: new Set() };
  assert.equal(shouldRecordCallHistory(call, "u2", gate), false);
});

test("message id is derived from the call id", () => {
  assert.equal(callHistoryMessageId("c-1"), "call-c-1");
  assert.equal(callHistoryMessageId("c-1"), callHistoryMessageId("c-1"));
  assert.notEqual(callHistoryMessageId("c-1"), callHistoryMessageId("c-2"));
});
