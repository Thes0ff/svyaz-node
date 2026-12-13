// "Проверить обновления": a published build must only be offered when it is
// strictly newer than the installed one. These cases mirror the regression where
// 0.1.6 offered to download 0.1.6 again.

import assert from "node:assert/strict";
import test from "node:test";

import {
  compareVersions,
  currentVersionMessage,
  isNewerVersion,
  normalizeVersion,
  parseVersion,
  resolveUpdateCheck,
} from "../src/updateCheck.ts";

test("isNewerVersion: only a strictly newer build counts", () => {
  assert.equal(isNewerVersion("0.1.7", "0.1.6"), true);
  assert.equal(isNewerVersion("0.1.6", "0.1.7"), false);
  assert.equal(isNewerVersion("0.1.6", "0.1.6"), false);
  assert.equal(isNewerVersion("0.0.9", "0.1.0"), false);
});

test("isNewerVersion: compares numbers, not strings", () => {
  assert.equal(isNewerVersion("0.2.10", "0.2.9"), true);
  assert.equal(isNewerVersion("0.2.9", "0.2.10"), false);
  assert.equal(isNewerVersion("0.10.0", "0.9.99"), true);
  assert.equal(isNewerVersion("1.0.0", "0.99.99"), true);
});

test("isNewerVersion: normalises a v prefix and surrounding spaces", () => {
  assert.equal(isNewerVersion("v0.1.7", "0.1.6"), true);
  assert.equal(isNewerVersion("V0.1.7", "v0.1.6"), true);
  assert.equal(isNewerVersion(" v0.1.7 ", "0.1.7"), false);
  assert.equal(isNewerVersion("0.1.7", "v0.1.7"), false);
});

test("isNewerVersion: missing parts are zero", () => {
  assert.equal(isNewerVersion("1.0", "1"), false);
  assert.equal(isNewerVersion("1.0.1", "1.0"), true);
  assert.equal(isNewerVersion("1", "1.0.0"), false);
});

test("compareVersions returns -1 / 0 / 1", () => {
  assert.equal(compareVersions("0.2.9", "0.2.10"), -1);
  assert.equal(compareVersions("0.2.10", "0.2.9"), 1);
  assert.equal(compareVersions("v0.1.7", "0.1.7"), 0);
  assert.equal(compareVersions(" 0.1.7 ", "V0.1.7"), 0);
});

test("parseVersion and normalizeVersion handle odd input", () => {
  assert.deepEqual(parseVersion("v0.1.10"), [0, 1, 10]);
  assert.deepEqual(parseVersion("garbage"), [0]);
  assert.equal(normalizeVersion(" v0.1.7 "), "0.1.7");
  assert.equal(normalizeVersion("0.1.7"), "0.1.7");
});

test("resolveUpdateCheck: newer release is offered", () => {
  const release = { version: "0.1.8", filename: "Svyaz-Setup-0.1.8.exe" };
  const status = resolveUpdateCheck(release, "0.1.7");
  assert.equal(status.kind, "available");
  assert.equal(status.release, release);
});

test("resolveUpdateCheck: same version is NOT offered again", () => {
  const release = { version: "0.1.7", filename: "Svyaz-Setup-0.1.7.exe" };
  const status = resolveUpdateCheck(release, "0.1.7");
  assert.equal(status.kind, "current");
  assert.equal(status.version, "0.1.7");
});

test("resolveUpdateCheck: older release (or v-prefixed same) is not offered", () => {
  assert.equal(resolveUpdateCheck({ version: "0.1.6" }, "0.1.7").kind, "current");
  assert.equal(resolveUpdateCheck({ version: "v0.1.7" }, "0.1.7").kind, "current");
  assert.equal(resolveUpdateCheck({ version: "v0.2.9" }, "0.2.10").kind, "current");
  assert.equal(resolveUpdateCheck({ version: "v0.1.11" }, "0.1.10").kind, "available");
});

test("resolveUpdateCheck: no release published anywhere means up to date", () => {
  assert.deepEqual(resolveUpdateCheck(null, "0.1.7"), {
    kind: "current",
    version: "0.1.7",
  });
  assert.deepEqual(resolveUpdateCheck(undefined, "v0.1.7"), {
    kind: "current",
    version: "0.1.7",
  });
});

test("currentVersionMessage names the installed version", () => {
  assert.equal(
    currentVersionMessage("0.1.7"),
    "У вас установлена актуальная версия (0.1.7)",
  );
  assert.equal(
    currentVersionMessage("v0.1.7"),
    "У вас установлена актуальная версия (0.1.7)",
  );
  assert.equal(currentVersionMessage(""), "У вас установлена актуальная версия");
});
