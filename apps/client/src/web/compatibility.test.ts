import { strict as assert } from "node:assert";
import { test } from "node:test";
import { compatibilityState, compareVersions, probeCompatibility } from "./compatibility.ts";

test("probe falls back to public health and preserves bridge prefix", async () => {
  const paths: string[] = [];
  const issue = await probeCompatibility("/bridge/id", "0.7.0", 2, async (url, init) => {
    paths.push(String(url));
    assert.equal(init?.credentials, "omit");
    return paths.length === 1 ? new Response("<html>") : Response.json({ version: "0.6.4" });
  });
  assert.deepEqual(paths, ["/bridge/id/api/server-info", "/bridge/id/api/health"]);
  assert.equal(issue, "server_outdated");
});

test("probe accepts 0.7.0 without a second request and ignores network errors", async () => {
  let requests = 0;
  assert.equal(await probeCompatibility("", "0.7.0", 2, async () => {
    requests++;
    return Response.json({ version: "0.7.0" });
  }), null);
  assert.equal(requests, 1);
  assert.equal(await probeCompatibility("", "0.7.0", 2, async () => { throw Error("offline"); }), null);
});

const info = (overrides = {}) => ({
  invite_required: false,
  turn_configured: false,
  version: "0.7.0",
  ...overrides,
});

test("version comparison orders numeric components", () => {
  assert.equal(compareVersions("0.6.10", "0.6.9"), 1);
  assert.equal(compareVersions("0.6.8", "0.6.9"), -1);
  assert.equal(compareVersions("0.6.9-rc.1", "0.6.9"), -1);
  assert.equal(compareVersions("unknown", "0.6.9"), null);
});

test("compatibility uses protocol and minimum client version", () => {
  assert.equal(compatibilityState(info({ min_protocol_version: 3 }), "0.7.0", 2), "client_outdated");
  assert.equal(compatibilityState(info({ min_client_version: "0.7.1" }), "0.7.0", 2), "client_outdated");
});

test("WS auth marker controls compatibility, with legacy server cutoff", () => {
  assert.equal(compatibilityState(info({ version: "0.7.1", ws_auth: "first_frame" }), "0.7.0", 2), "compatible");
  assert.equal(compatibilityState(info(), "0.7.0", 2), "compatible");
  assert.equal(compatibilityState(info({ ws_auth: "" }), "0.7.0", 2), "client_outdated");
  assert.equal(compatibilityState(info({ ws_auth: "bearer_header" }), "0.7.0", 2), "client_outdated");
  assert.equal(compatibilityState(info({ version: "0.6.8" }), "0.7.0", 2), "server_outdated");
  assert.equal(compatibilityState(info({ version: "0.6.9" }), "0.7.0", 2), "compatible");
});
