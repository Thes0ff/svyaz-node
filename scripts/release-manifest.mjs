#!/usr/bin/env node
// Build `latest.json` (and keep `SHA256SUMS.txt` nearby) from a directory of
// release artifacts. Used by `.github/workflows/release.yml`; the same manifest
// shape is validated by `apps/client/src/updateFeed.ts` and consumed by the
// Tauri updater, the Android build and the node admin.
//
// Usage: node scripts/release-manifest.mjs <dist-dir>
// Env:   VERSION (tag, may start with `v`), REPO (owner/name)

import { createHash } from "node:crypto";
import { readdirSync, readFileSync, statSync, writeFileSync } from "node:fs";
import { join } from "node:path";

const dist = process.argv[2] ?? "dist";
const version = String(process.env.VERSION ?? "")
  .trim()
  .replace(/^v/i, "")
  .replace(/[^0-9A-Za-z.+-]/g, "") || "0.0.0";
const repo = String(process.env.REPO ?? "").trim();
const base = repo ? `https://github.com/${repo}/releases/download/v${version}` : "";

const files = readdirSync(dist).filter((name) => statSync(join(dist, name)).isFile());

function sha256(name) {
  return createHash("sha256").update(readFileSync(join(dist, name))).digest("hex");
}

function signature(name) {
  try {
    return readFileSync(join(dist, `${name}.sig`), "utf8").trim();
  } catch {
    return "";
  }
}

function pick(suffix, prefix = "") {
  return files.find((name) => name.startsWith(prefix) && name.endsWith(suffix)) ?? null;
}

function asset(name, notes) {
  return name
    ? { version, url: `${base}/${name}`, sha256: sha256(name), notes }
    : null;
}

const platforms = {};
const windows = pick("-setup.exe");
if (windows) {
  platforms["windows-x86_64"] = { signature: signature(windows), url: `${base}/${windows}` };
}
const linux = pick(".AppImage");
if (linux) {
  platforms["linux-x86_64"] = { signature: signature(linux), url: `${base}/${linux}` };
}

const manifest = {
  version,
  notes: `Связь ${version}`,
  pub_date: new Date().toISOString().replace(/\.\d{3}Z$/, "Z"),
  platforms,
};

const server = pick("svyaz-server-linux-x86_64");
if (server) manifest.server = asset(server, "svyaz-server для Linux x86_64");

const android = pick(".apk");
if (android) manifest.android = asset(android, "Android APK (arm64)");

writeFileSync(join(dist, "latest.json"), `${JSON.stringify(manifest, null, 2)}\n`);
console.log(JSON.stringify(manifest, null, 2));
