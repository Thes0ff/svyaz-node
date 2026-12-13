// Validates every generated icon: real PNG/ICO, expected size, and the
// alpha rules iOS/maskable need. Regenerate with `node scripts/generate-icons.mjs`.
import test from "node:test";
import assert from "node:assert/strict";
import { existsSync, readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const client = join(dirname(fileURLToPath(import.meta.url)), "..");
const SIG = Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]);

function png(path) {
  assert.ok(existsSync(path), `missing ${path}`);
  const b = readFileSync(path);
  assert.ok(b.length > 200, `${path} is suspiciously small (${b.length} B)`);
  assert.ok(b.subarray(0, 8).equals(SIG), `${path} is not a PNG`);
  assert.equal(b.subarray(12, 16).toString(), "IHDR");
  return { width: b.readUInt32BE(16), height: b.readUInt32BE(20), colorType: b[25], size: b.length };
}

const tauri = (n) => join(client, "src-tauri", "icons", n);
const pub = (n) => join(client, "public", n);
const res = join(client, "src-tauri", "gen", "android", "app", "src", "main", "res");

test("desktop PNG sizes", () => {
  for (const [name, px] of [["icon.png", 512], ["32x32.png", 32], ["128x128.png", 128], ["128x128@2x.png", 256]]) {
    const i = png(tauri(name));
    assert.deepEqual([i.width, i.height], [px, px], name);
  }
});

function icoSizes(path) {
  assert.ok(existsSync(path), `missing ${path}`);
  const b = readFileSync(path);
  assert.equal(b.readUInt16LE(0), 0);
  assert.equal(b.readUInt16LE(2), 1, "not an ICO");
  const n = b.readUInt16LE(4);
  const sizes = [];
  for (let i = 0; i < n; i++) {
    const e = 6 + i * 16;
    const w = b[e] || 256;
    const len = b.readUInt32LE(e + 8);
    const off = b.readUInt32LE(e + 12);
    assert.ok(off + len <= b.length, "ICO entry out of range");
    assert.ok(b.subarray(off, off + 8).equals(SIG), "ICO entry is not PNG");
    sizes.push(w);
  }
  return sizes;
}

test("icon.ico carries 16..256", () => {
  assert.deepEqual(icoSizes(tauri("icon.ico")), [16, 24, 32, 48, 64, 128, 256]);
  assert.deepEqual(icoSizes(pub("favicon.ico")), [16, 32, 48]);
});

test("PWA icons", () => {
  const sizes = { "icon-192.png": 192, "icon-512.png": 512, "icon-maskable-512.png": 512, "apple-touch-icon.png": 180 };
  for (const [name, px] of Object.entries(sizes)) {
    const i = png(pub(`icons/${name}`));
    assert.deepEqual([i.width, i.height], [px, px], name);
  }
});

test("apple-touch-icon and maskable are opaque (no alpha channel)", () => {
  for (const name of ["apple-touch-icon.png", "icon-maskable-512.png"]) {
    assert.equal(png(pub(`icons/${name}`)).colorType, 2, `${name} must be RGB without alpha`);
  }
});

test("favicon.svg is the brand logo", () => {
  const svg = readFileSync(pub("favicon.svg"), "utf8");
  assert.match(svg, /<svg[^>]+viewBox="0 0 512 512"/);
  assert.match(svg, /#2F66E6/i);
});

test("Android launcher densities", { skip: !existsSync(res) }, () => {
  const dp = { mdpi: 1, hdpi: 1.5, xhdpi: 2, xxhdpi: 3, xxxhdpi: 4 };
  for (const [d, k] of Object.entries(dp)) {
    for (const [name, base] of [["ic_launcher.png", 48], ["ic_launcher_round.png", 48], ["ic_launcher_foreground.png", 108]]) {
      const i = png(join(res, `mipmap-${d}`, name));
      const px = Math.round(base * k);
      assert.deepEqual([i.width, i.height], [px, px], `${d}/${name}`);
    }
  }
  for (const f of ["mipmap-anydpi-v26/ic_launcher.xml", "drawable/ic_launcher_background.xml", "drawable/ic_stat_svyaz.xml"]) {
    assert.ok(existsSync(join(res, f)), f);
  }
  assert.match(readFileSync(join(res, "drawable", "ic_stat_svyaz.xml"), "utf8"), /#FFFFFFFF/);
});
