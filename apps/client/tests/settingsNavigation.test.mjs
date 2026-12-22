import test from "node:test";
import assert from "node:assert/strict";
import { settingsResults } from "../src/settingsNavigation.ts";

test("category and search visibility follow role and platform", () => {
  assert.equal(settingsResults("", true, true).length, 10);
  assert.equal(settingsResults("", false, false).length, 8);
  assert.deepEqual(settingsResults("аудит", true, false), []);
  assert.deepEqual(settingsResults("UPnP", false, true), []);
  assert.deepEqual(settingsResults("mDNS", false, false), []);
  assert.equal(settingsResults("mDNS", false, false, false, true)[0].page, "lan");
});

test("Windows launch settings and admin subviews open directly", () => {
  assert.deepEqual(settingsResults("трей", true, true, false), []);
  assert.equal(settingsResults("трей", true, false, true)[0].page, "window");
  for (const [query, pane] of [
    ["приглашение", "invites"],
    ["аудит", "journal"],
    ["участники", "users"],
    ["обращения", "feedback"],
  ]) {
    assert.equal(settingsResults(query, true, true)[0].pane, pane);
    assert.deepEqual(settingsResults(query, true, false), []);
  }
});

test("search resolves parameters to their category and nested view", () => {
  for (const [query, category, page] of [
    ["пароль", "security", "password"],
    [" ПИН ", "security", "pin"],
    ["кэш", "storage"],
    ["микрофон", "calls"],
    ["BLE", "network"],
    ["приглашение", "admin", "access"],
    ["аудит", "admin", "audit"],
    ["тема", "appearance"],
    ["черный список", "privacy", "blocked"],
  ]) {
    const hit = settingsResults(query, true, true)[0];
    assert.equal(hit.category, category, query);
    assert.equal(hit.page, page, query);
  }
});
