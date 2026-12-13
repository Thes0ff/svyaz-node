// Event batching rules for the engine → React bridge.
//
// A catch-up burst must not cause one React commit per WebSocket frame, and the
// last `chats` / `storage` snapshot inside a batch is the only one worth
// applying. The scheduler is injected so the test runs without a DOM.

import assert from "node:assert/strict";
import test from "node:test";
import { createEventQueue } from "../src/eventQueue.ts";

function manualScheduler() {
  const queue = [];
  return {
    schedule(flush) {
      queue.push(flush);
      return () => {
        const index = queue.indexOf(flush);
        if (index >= 0) queue.splice(index, 1);
      };
    },
    runAll() {
      const batch = queue.splice(0, queue.length);
      for (const flush of batch) flush();
    },
    get size() {
      return queue.length;
    },
  };
}

test("one burst drains on a single scheduled tick, in order", () => {
  const scheduler = manualScheduler();
  const seen = [];
  const queue = createEventQueue((event) => seen.push(event), {
    schedule: scheduler.schedule,
  });

  queue.push({ type: "message", id: 1 });
  queue.push({ type: "message", id: 2 });
  queue.push({ type: "typing", id: 3 });
  assert.equal(seen.length, 0, "nothing runs before the frame");
  assert.equal(scheduler.size, 1, "a burst schedules exactly one flush");

  scheduler.runAll();
  assert.deepEqual(
    seen.map((event) => event.id),
    [1, 2, 3],
  );
  assert.equal(queue.pending, 0);
});

test("only the last chats/storage snapshot survives a batch", () => {
  const scheduler = manualScheduler();
  const seen = [];
  const queue = createEventQueue((event) => seen.push(event), {
    coalesce: ["chats", "storage"],
    schedule: scheduler.schedule,
  });

  queue.push({ type: "chats", rev: 1 });
  queue.push({ type: "message", rev: 2 });
  queue.push({ type: "storage", rev: 3 });
  queue.push({ type: "chats", rev: 4 });
  queue.push({ type: "storage", rev: 5 });
  scheduler.runAll();

  assert.deepEqual(
    seen.map((event) => `${event.type}:${event.rev}`),
    ["message:2", "chats:4", "storage:5"],
  );
});

test("an event after a flush schedules a new frame", () => {
  const scheduler = manualScheduler();
  const seen = [];
  const queue = createEventQueue((event) => seen.push(event), {
    schedule: scheduler.schedule,
  });

  queue.push({ type: "message", id: 1 });
  scheduler.runAll();
  queue.push({ type: "message", id: 2 });
  assert.equal(scheduler.size, 1);
  scheduler.runAll();
  assert.deepEqual(
    seen.map((event) => event.id),
    [1, 2],
  );
});

test("dispose drops the frame and pending events", () => {
  const scheduler = manualScheduler();
  const seen = [];
  const queue = createEventQueue((event) => seen.push(event), {
    schedule: scheduler.schedule,
  });

  queue.push({ type: "message", id: 1 });
  queue.dispose();
  assert.equal(queue.pending, 0);
  assert.equal(scheduler.size, 0);
  scheduler.runAll();
  assert.equal(seen.length, 0);
});

test("a flush during handling keeps later events for the next tick", () => {
  const scheduler = manualScheduler();
  const seen = [];
  const queue = createEventQueue(
    (event) => {
      seen.push(event.id);
      if (event.id === 1) queue.push({ type: "late", id: 2 });
    },
    { schedule: scheduler.schedule },
  );

  queue.push({ type: "message", id: 1 });
  scheduler.runAll();
  assert.deepEqual(seen, [1]);
  assert.equal(scheduler.size, 1, "re-entrant push is deferred, not dropped");
  scheduler.runAll();
  assert.deepEqual(seen, [1, 2]);
});
