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
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const dist = process.argv[2] ?? "dist";
const scriptDir = dirname(fileURLToPath(import.meta.url));
const repoRoot = resolve(scriptDir, "..");
const normalizeVersion = (raw) => {
  const value = String(raw ?? "").trim().replace(/^v/i, "");
  return /^\d+\.\d+\.\d+(?:[-+][0-9A-Za-z.-]+)?$/.test(value) ? value : "";
};
let version = normalizeVersion(process.env.VERSION);
if (!version) {
  // workflow_dispatch runs on `main`, not on a tag: derive the version from
  // tauri.conf.json so the dry-run manifest is valid and reviewable.
  try {
    const conf = JSON.parse(
      readFileSync(join(repoRoot, "apps", "client", "src-tauri", "tauri.conf.json"), "utf8"),
    );
    version = normalizeVersion(conf.version);
  } catch {
    version = "";
  }
}
version = version || "0.0.0";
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
  platforms["windows-x86_64"] = { signature: signature(windows), url: `${base}/${windows}`, sha256: sha256(windows) };
}
const linux = pick(".AppImage");
if (linux) {
  platforms["linux-x86_64"] = { signature: signature(linux), url: `${base}/${linux}`, sha256: sha256(linux) };
}

const manifest = {
  version,
  notes: `Связь ${version}`,
  pub_date: new Date().toISOString().replace(/\.\d{3}Z$/, "Z"),
  platforms,
};

const server = pick("svyaz-server-linux-x86_64");
if (server) manifest.server = { ...asset(server, manifest.notes), auto_update: true };

const android = pick(".apk");
if (android) manifest.android = asset(android, "Android APK (arm64)");

writeFileSync(join(dist, "latest.json"), `${JSON.stringify(manifest, null, 2)}\n`);
console.log(JSON.stringify(manifest, null, 2));
