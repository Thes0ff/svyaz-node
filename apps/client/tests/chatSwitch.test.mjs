// Chat switching: the three primitives that keep a burst of sidebar clicks
// cheap. The regression they pin is “the feed changes only after the network
// catches up”: a late reply for chat A must never overwrite chat B, the heavy
// secondary reloads of intermediate chats must be dropped, and the media queue
// must not decrypt the whole history of chats the user merely passed through.

import assert from "node:assert/strict";
import test from "node:test";

import {
  CHAT_SWITCH_DEBOUNCE_MS,
  OLDER_PAGE_TRIGGER_PX,
  createDebouncer,
  createSwitchGuard,
  createSwitchQueue,
  scrollTopAfterPrepend,
  shouldLoadOlder,
} from "../src/chatSwitch.ts";

// -- latest-wins token --------------------------------------------------------

test("a reply from an older switch is no longer current", () => {
  const guard = createSwitchGuard();
  assert.equal(guard.current(), 0);

  const a = guard.begin();
  const b = guard.begin();
  assert.ok(b > a);
  assert.equal(guard.isCurrent(a), false, "the reply for A is stale");
  assert.equal(guard.isCurrent(b), true, "only the newest chat owns the feed");
  assert.equal(guard.current(), b);

  // Re-opening the same chat is a new generation too: a pending reply of the
  // previous visit must not land in the fresh feed.
  const again = guard.begin();
  assert.equal(guard.isCurrent(b), false);
  assert.equal(guard.isCurrent(again), true);
});

test("the guard starts from a caller-provided generation", () => {
  const guard = createSwitchGuard(7);
  assert.equal(guard.current(), 7);
  assert.equal(guard.isCurrent(7), true);
  assert.equal(guard.begin(), 8);
});

// -- debouncer ---------------------------------------------------------------

/** Deterministic timers: nothing fires until `run()` is called. */
function manualTimers() {
  let next = 1;
  const pending = new Map();
  return {
    api: {
      setTimeout(handler) {
        const handle = next++;
        pending.set(handle, handler);
        return handle;
      },
      clearTimeout(handle) {
        pending.delete(handle);
      },
    },
    run() {
      const handlers = [...pending.values()];
      pending.clear();
      for (const handler of handlers) handler();
    },
    get size() {
      return pending.size;
    },
  };
}

test("only the last chat of a burst reaches the heavy reload", () => {
  const timers = manualTimers();
  const debouncer = createDebouncer(120, timers.api);
  const seen = [];

  debouncer.schedule("active", { chatId: "a", token: 1 }, (value) => seen.push(value.chatId));
  debouncer.schedule("active", { chatId: "b", token: 2 }, (value) => seen.push(value.chatId));
  debouncer.schedule("active", { chatId: "c", token: 3 }, (value) => seen.push(value.chatId));

  assert.equal(debouncer.size(), 1, "one timer per key");
  assert.equal(timers.size, 1, "previous timers are cancelled");
  timers.run();
  assert.deepEqual(seen, ["c"], "intermediate chats cost nothing");
  assert.equal(debouncer.pending("active"), false);
});

test("a cancelled key never fires and cancelAll clears the burst", () => {
  const timers = manualTimers();
  const debouncer = createDebouncer(CHAT_SWITCH_DEBOUNCE_MS, timers.api);
  const seen = [];

  debouncer.schedule("active", "closed", (value) => seen.push(value));
  debouncer.cancel("active");
  debouncer.schedule("comments", "thread", (value) => seen.push(value));
  debouncer.schedule("files", "chat", (value) => seen.push(value));
  assert.equal(debouncer.size(), 2);

  debouncer.cancelAll();
  assert.equal(debouncer.size(), 0);
  timers.run();
  assert.deepEqual(seen, [], "nothing from a closed chat runs later");
});

test("a timer that fires after a re-schedule uses the newest payload", () => {
  const timers = manualTimers();
  const debouncer = createDebouncer(50, timers.api);
  const seen = [];

  debouncer.schedule("active", "first", (value) => seen.push(value));
  debouncer.schedule("active", "second", (value) => seen.push(value));
  timers.run();
  assert.deepEqual(seen, ["second"]);
});

// -- bounded media queue -----------------------------------------------------

/** A queue loader whose promises are resolved by the test. */
function controlledLoader() {
  const calls = [];
  const waiting = new Map();
  return {
    calls,
    load(id) {
      calls.push(id);
      return new Promise((resolve) => waiting.set(id, resolve));
    },
    resolve(id, value) {
      const handler = waiting.get(id);
      assert.ok(handler, `no pending load for ${id}`);
      waiting.delete(id);
      handler(value);
    },
    get pending() {
      return [...waiting.keys()];
    },
  };
}

const flush = () => new Promise((resolve) => setImmediate(resolve));

test("the media queue never runs more than its limit", async () => {
  const loader = controlledLoader();
  const batches = [];
  const queue = createSwitchQueue({ limit: 2, load: loader.load, onBatch: (batch) => batches.push(batch) });

  queue.enqueue(["1", "2", "3", "4", "5"]);
  assert.deepEqual(loader.calls, ["1", "2"], "two files in flight");
  assert.equal(queue.active(), 2);
  assert.equal(queue.size(), 3);

  loader.resolve("1", { status: "local" });
  await flush();
  assert.deepEqual(loader.calls, ["1", "2", "3"], "the next file starts as one finishes");
  assert.deepEqual(batches, [{ "1": { status: "local" } }], "results land as one batch");
});

test("a chat switch cancels the queue and drops late results", async () => {
  const loader = controlledLoader();
  const batches = [];
  const queue = createSwitchQueue({ limit: 2, load: loader.load, onBatch: (batch) => batches.push(batch) });

  queue.enqueue(["old-1", "old-2", "old-3"]);
  assert.deepEqual(loader.calls, ["old-1", "old-2"]);

  queue.cancel();
  assert.equal(queue.size(), 0);

  // The previous chat still had two files in flight; their results must be
  // dropped instead of evicting the photos of the chat the user opened now.
  loader.resolve("old-1", { status: "local" });
  loader.resolve("old-2", { status: "local" });
  await flush();
  assert.deepEqual(batches, [], "stale files never reach the LRU");

  queue.enqueue(["new-1"]);
  assert.deepEqual(loader.calls, ["old-1", "old-2", "new-1"], "the new chat loads its own ids");
  loader.resolve("new-1", { status: "local" });
  await flush();
  assert.deepEqual(batches, [{ "new-1": { status: "local" } }]);
});

test("visible ids are loaded first and never twice", async () => {
  const loader = controlledLoader();
  const queue = createSwitchQueue({ limit: 1, load: loader.load, onBatch: () => {} });

  queue.enqueue(["a", "b", "c"], ["c"]);
  assert.deepEqual(loader.calls, ["c"], "the visible row wins");

  // The same ids can arrive again from a later render while the queue is busy.
  queue.enqueue(["c", "b"], ["c"]);
  loader.resolve("c", { status: "local" });
  await flush();
  assert.deepEqual(loader.calls, ["c", "a"], "queued ids keep their order and are not duplicated");

  loader.resolve("a", { status: "local" });
  await flush();
  assert.deepEqual(loader.calls, ["c", "a", "b"]);
  assert.equal(queue.size(), 0);
});

test("a failed file does not stall the queue", async () => {
  const calls = [];
  const queue = createSwitchQueue({
    limit: 1,
    load: (id) => {
      calls.push(id);
      return id === "bad" ? Promise.reject(new Error("boom")) : Promise.resolve({ status: "local" });
    },
    onBatch: () => {},
  });
  queue.enqueue(["bad", "good"]);
  await flush();
  await flush();
  assert.deepEqual(calls, ["bad", "good"], "the next id starts after a rejection");
});

// -- scroll anchoring --------------------------------------------------------

test("prepending older rows keeps the bubble in place", () => {
  const before = { scrollTop: 120, scrollHeight: 2000 };
  assert.equal(scrollTopAfterPrepend(before, 2600), 720);
  assert.equal(scrollTopAfterPrepend(before, 2000), 120, "no growth, no shift");
  assert.equal(scrollTopAfterPrepend(before, 1900), 120, "shrinking never scrolls up");
});

test("older history starts loading only near the top", () => {
  assert.equal(shouldLoadOlder({ scrollTop: 0, scrollHeight: 4000 }), true);
  assert.equal(shouldLoadOlder({ scrollTop: OLDER_PAGE_TRIGGER_PX, scrollHeight: 4000 }), true);
  assert.equal(shouldLoadOlder({ scrollTop: OLDER_PAGE_TRIGGER_PX + 1, scrollHeight: 4000 }), false);
  assert.equal(shouldLoadOlder({ scrollTop: 900, scrollHeight: 4000 }, 1200), true);
});
