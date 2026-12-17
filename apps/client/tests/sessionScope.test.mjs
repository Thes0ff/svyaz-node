import assert from "node:assert/strict";
import test from "node:test";
import { apiBase, historyName, readSession } from "../src/web/sessionScope.ts";

const url = "https://node.example";
const key = "key-A";

test("release PWA ignores query and persisted server, including same-origin paths", () => {
  const page = {
    location: { origin: url, search: "?server=" + url + "/wrong" },
    get localStorage() { throw new Error("release accessed dev storage"); },
  };
  assert.equal(apiBase(page, "", false), url);
  assert.equal(apiBase(page, "/bridge/home", false), url + "/bridge/home");
  page.location.search = "";
  assert.equal(apiBase(page, "", false), url);
  const map = new Map();
  const dev = { location: { ...page.location, search: "?server=http://localhost:8088/" },
    localStorage: { getItem: k => map.get(k), setItem: (k, v) => map.set(k, v) } };
  assert.equal(apiBase(dev, "", true), "http://localhost:8088");
  dev.location.search = "";
  assert.equal(apiBase(dev, "", true), "http://localhost:8088");
});

test("saved session requires exact verified API base and key", () => {
  const session = { url, key, token: "test", userId: "alice" };
  const raw = JSON.stringify(session);
  assert.equal(readSession(raw, url, ""), null);
  assert.equal(readSession(raw, url, "key-B"), null);
  assert.equal(readSession(raw, url + "/bridge/b", key), null);
  assert.equal(readSession("legacy", url, key), null);
  assert.deepEqual(readSession(raw, url, key), session);
});

test("IndexedDB history separates users, nodes and key changes", () => {
  const name = historyName(url, key, "alice");
  assert.notEqual(name, historyName(url, key, "bob"));
  assert.notEqual(name, historyName(url + "/bridge/b", key, "alice"));
  assert.notEqual(name, historyName(url, "key-B", "alice"));
  assert.equal(name, historyName(url, key, "alice"));
});
