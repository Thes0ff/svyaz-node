// Bounded media cache rules: LRU order, byte budget, entry ceiling, pinning of
// what is currently on screen, and object-URL disposal. DOM-free module, so the
// same code drives `App.loadMediaFor` and these checks.

import assert from "node:assert/strict";
import test from "node:test";

import { MediaLru } from "../src/mediaLru.ts";

function media(size, url = `blob:${size}`) {
  return { status: "local", mime: "image/jpeg", size, url };
}

test("get refreshes the LRU position so the oldest untouched entry goes first", () => {
  const lru = new MediaLru({ limitBytes: 0, maxEntries: 2 });
  lru.set("a", media(10, "blob:a"));
  lru.set("b", media(10, "blob:b"));
  assert.equal(lru.get("a")?.url, "blob:a");
  lru.set("c", media(10, "blob:c"));
  assert.deepEqual([...lru.entries.keys()], ["a", "c"]);
  assert.equal(lru.has("b"), false);
});

test("byte budget evicts oldest entries until it fits", () => {
  const released = [];
  const lru = new MediaLru({
    limitBytes: 25,
    maxEntries: 100,
    dispose: (entry) => released.push(entry.url),
  });
  lru.set("a", media(10, "blob:a"));
  lru.set("b", media(10, "blob:b"));
  lru.set("c", media(10, "blob:c"));
  assert.deepEqual([...lru.entries.keys()], ["b", "c"]);
  assert.deepEqual(released, ["blob:a"], "evicted URL must be released");
  assert.equal(lru.stats().bytes, 20);
});

test("entry ceiling bounds a cache of tiny files", () => {
  const lru = new MediaLru({ limitBytes: 0, maxEntries: 3 });
  for (const id of ["a", "b", "c", "d"]) lru.set(id, media(1, `blob:${id}`));
  assert.deepEqual([...lru.entries.keys()], ["b", "c", "d"]);
  assert.equal(lru.stats().entries, 3);
});

test("pinned entries survive eviction, and an all-pinned cache stops quietly", () => {
  const lru = new MediaLru({ limitBytes: 20, maxEntries: 100 });
  lru.set("old", media(10, "blob:old"));
  // The ids on screen are pinned before their bytes arrive (App pins the open
  // chat as soon as the message list changes), so `set` must respect the pin.
  lru.pin(["open-1", "open-2"]);
  lru.set("open-1", media(10, "blob:1"));
  lru.set("open-2", media(10, "blob:2"));
  assert.deepEqual([...lru.entries.keys()], ["open-1", "open-2"], "unpinned row goes first");
  assert.equal(lru.stats().bytes, 20);
  // Still over budget with only pinned entries left: no infinite loop, no
  // revocation of a player that is on screen.
  lru.set("open-3", media(10, "blob:3"));
  assert.equal(lru.stats().entries, 2, "a new unpinned row is the eviction victim");
  lru.pin(["open-1", "open-2", "open-3"]);
  lru.set("open-3", media(10, "blob:3"));
  assert.equal(lru.stats().entries, 3, "everything on screen stays despite the budget");
  assert.equal(lru.stats().bytes, 30);
});

test("prune drops everything that is not in the keep set", () => {
  const lru = new MediaLru();
  lru.set("a", media(1, "blob:a"));
  lru.set("b", media(1, "blob:b"));
  lru.set("c", media(1, "blob:c"));
  lru.prune(["b"]);
  assert.deepEqual([...lru.entries.keys()], ["b"]);
});

test("clear releases every URL once and resets the budget", () => {
  const released = [];
  const lru = new MediaLru({ dispose: (entry) => released.push(entry.url) });
  lru.set("a", media(5, "blob:a"));
  lru.set("b", media(5, "blob:b"));
  lru.clear();
  assert.deepEqual(released, ["blob:a", "blob:b"]);
  assert.equal(lru.stats().bytes, 0);
  assert.equal(lru.stats().entries, 0);
});

test("replacing an entry releases only the old URL; same URL is not revoked", () => {
  const released = [];
  const lru = new MediaLru({ dispose: (entry) => released.push(entry.url) });
  lru.set("a", media(5, "blob:old"));
  lru.set("a", media(5, "blob:new"));
  assert.deepEqual(released, ["blob:old"]);
  // A re-insert of the same object (e.g. a refreshed metadata row) keeps the
  // URL alive: revoking it would break an <img> that is still on screen.
  const same = lru.peek("a");
  assert.ok(same);
  lru.set("a", same);
  assert.deepEqual(released, ["blob:old"]);
  assert.equal(lru.stats().bytes, 5);
});

test("snapshot is a detached copy", () => {
  const lru = new MediaLru();
  lru.set("a", media(1, "blob:a"));
  const snap = lru.snapshot();
  lru.delete("a");
  assert.equal(snap.a.url, "blob:a");
  assert.equal(lru.has("a"), false);
});

test("non-local statuses count as zero bytes but still occupy a slot", () => {
  const lru = new MediaLru({ limitBytes: 0, maxEntries: 2 });
  lru.set("e", { status: "evicted", size: 10_000_000 });
  lru.set("m", { status: "missing" });
  assert.equal(lru.stats().bytes, 0);
  assert.equal(lru.stats().entries, 2);
});
