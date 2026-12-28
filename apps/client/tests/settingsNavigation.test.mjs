import test from "node:test";
import assert from "node:assert/strict";
import { settingsResults } from "../src/settingsNavigation.ts";
import { readFileSync } from "node:fs";
import { nextStatus, readerDesktop } from "../src/developerInbox.ts";

test("developer inbox requires a desktop reader, independently of admin role", () => {
  for (const [native, os, reader, visible] of [
    [false, "windows", true, false], [true, "android", true, false],
    [true, "", true, false], [true, "linux", false, false], [true, "macos", true, true],
  ]) {
    const show = readerDesktop(native, os) && reader;
    const results = settingsResults("входящие разработчика", true, !reader, false, native, os === "android", show);
    assert.equal(results.some(r => r.page === "developerInbox"), visible);
  }
  assert.equal(nextStatus("new"), "resolved");
  assert.equal(nextStatus("resolved"), "new");
  for (const file of ["components/DeveloperInbox.tsx", "developerInbox.ts"]) {
    const source = readFileSync(new URL(`../src/${file}`, import.meta.url), "utf8");
    assert.doesNotMatch(source, /localStorage|sessionStorage|indexedDB|diag\.|console\.|set_setting|private_key_b64/);
  }
});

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
