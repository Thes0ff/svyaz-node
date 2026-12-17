// Rebuilds every raster/vector icon of «Связь» from the master SVGs in
// assets/brand/. One command:
//
//   node scripts/generate-icons.mjs
//
// Needs only `@resvg/resvg-js` (a devDependency of apps/client) and Node >= 22.
// Targets: Tauri/Windows (apps/client/src-tauri/icons), Web/PWA
// (apps/client/public), Android launcher + status-bar icons
// (apps/client/src-tauri/gen/android/..., only when that tree exists).
import { createRequire } from "node:module";
import { deflateSync, crc32 } from "node:zlib";
import { mkdirSync, readFileSync, rmSync, writeFileSync, existsSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const root = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const client = join(root, "apps", "client");
const { Resvg } = createRequire(join(client, "package.json"))("@resvg/resvg-js");

const BRAND = join(root, "assets", "brand");
const master = readFileSync(join(BRAND, "svyaz-logo.svg"), "utf8");
const mono = readFileSync(join(BRAND, "svyaz-logo-mono.svg"), "utf8");
const glyph = /<!--GLYPH-->([\s\S]*?)<!--\/GLYPH-->/.exec(master)?.[1];
const tileColor = /id="tile"[^>]*fill="(#[0-9A-Fa-f]{6})"/.exec(master)?.[1];
if (!glyph || !tileColor) throw new Error("svyaz-logo.svg lost its GLYPH markers or tile");

/** One composed SVG: tile shape + (scaled) glyph on a 512 canvas. */
function compose({ shape = "rounded", scale = 1, background = tileColor, withGlyph = true } = {}) {
  const rx = { rounded: 116, circle: 256, square: 0, none: -1 }[shape];
  const tile = rx < 0 ? "" : `<rect width="512" height="512" rx="${rx}" fill="${background}"/>`;
  const g = withGlyph
    ? `<g transform="translate(256 256) scale(${scale}) translate(-256 -256)">${glyph}</g>`
    : "";
  return `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 512 512" width="512" height="512">${tile}${g}</svg>`;
}

function render(svg, size) {
  const r = new Resvg(svg, { fitTo: { mode: "width", value: size }, background: undefined });
  const img = r.render();
  return { width: img.width, height: img.height, rgba: img.pixels, png: Buffer.from(img.asPng()) };
}

/** Opaque RGB PNG (colour type 2): iOS paints transparency black. */
function opaquePng({ width, height, rgba }) {
  const raw = Buffer.alloc((width * 3 + 1) * height);
  for (let y = 0; y < height; y++) {
    const row = y * (width * 3 + 1);
    raw[row] = 0;
    for (let x = 0; x < width; x++) {
      const s = (y * width + x) * 4;
      const d = row + 1 + x * 3;
      raw[d] = rgba[s];
      raw[d + 1] = rgba[s + 1];
      raw[d + 2] = rgba[s + 2];
    }
  }
  const chunk = (type, data) => {
    const body = Buffer.concat([Buffer.from(type), data]);
    const out = Buffer.alloc(body.length + 8);
    out.writeUInt32BE(data.length, 0);
    body.copy(out, 4);
    out.writeUInt32BE(crc32(body) >>> 0, body.length + 4);
    return out;
  };
  const ihdr = Buffer.alloc(13);
  ihdr.writeUInt32BE(width, 0);
  ihdr.writeUInt32BE(height, 4);
  ihdr[8] = 8;
  ihdr[9] = 2;
  return Buffer.concat([
    Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]),
    chunk("IHDR", ihdr),
    chunk("IDAT", deflateSync(raw, { level: 9 })),
    chunk("IEND", Buffer.alloc(0)),
  ]);
}

/** Multi-size .ico with PNG-compressed entries (Vista+). */
function ico(images) {
  const head = Buffer.alloc(6);
  head.writeUInt16LE(1, 2);
  head.writeUInt16LE(images.length, 4);
  let offset = 6 + images.length * 16;
  const dir = images.map(({ size, png }) => {
    const e = Buffer.alloc(16);
    e[0] = size >= 256 ? 0 : size;
    e[1] = size >= 256 ? 0 : size;
    e.writeUInt16LE(1, 4);
    e.writeUInt16LE(32, 6);
    e.writeUInt32LE(png.length, 8);
    e.writeUInt32LE(offset, 12);
    offset += png.length;
    return e;
  });
  return Buffer.concat([head, ...dir, ...images.map((i) => i.png)]);
}

const written = [];
const res = join(client, "src-tauri", "gen", "android", "app", "src", "main", "res");
function put(path, data) {
  mkdirSync(dirname(path), { recursive: true });
  writeFileSync(path, data);
  written.push(path.replace(root + "\\", "").replace(root + "/", ""));
}

const androidOnly = process.argv.includes("--android-only");
const rounded = compose();
const png = (svg, size) => render(svg, size).png;

if (!androidOnly) {
  // ---- Tauri / Windows -------------------------------------------------------
  const tauri = join(client, "src-tauri", "icons");
  put(join(tauri, "icon.png"), png(rounded, 512));
  put(join(tauri, "32x32.png"), png(rounded, 32));
  put(join(tauri, "128x128.png"), png(rounded, 128));
  put(join(tauri, "128x128@2x.png"), png(rounded, 256));
  put(
    join(tauri, "icon.ico"),
    ico([16, 24, 32, 48, 64, 128, 256].map((size) => ({ size, png: png(rounded, size) }))),
  );

  // ---- Web / PWA -------------------------------------------------------------
  const pub = join(client, "public");
  const icons = join(pub, "icons");
  put(join(pub, "favicon.svg"), master.replace(/<!--[\s\S]*?-->\s*/g, "").replace("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n", ""));
  put(join(pub, "favicon.ico"), ico([16, 32, 48].map((size) => ({ size, png: png(rounded, size) }))));
  put(join(icons, "icon-192.png"), png(rounded, 192));
  put(join(icons, "icon-512.png"), png(rounded, 512));
  // Maskable: full-bleed solid tile, glyph well inside the 80 % safe circle.
  put(join(icons, "icon-maskable-512.png"), opaquePng(render(compose({ shape: "square", scale: 0.92 }), 512)));
  // iOS: opaque, square (iOS rounds the corners itself).
  put(join(icons, "apple-touch-icon.png"), opaquePng(render(compose({ shape: "square", scale: 0.96 }), 180)));
}

// ---- Android ---------------------------------------------------------------
if (existsSync(join(res, ".."))) {
  const densities = { mdpi: 1, hdpi: 1.5, xhdpi: 2, xxhdpi: 3, xxxhdpi: 4 };
  for (const [name, k] of Object.entries(densities)) {
    const dir = join(res, `mipmap-${name}`);
    put(join(dir, "ic_launcher.png"), png(rounded, Math.round(48 * k)));
    put(join(dir, "ic_launcher_round.png"), png(compose({ shape: "circle", scale: 0.9 }), Math.round(48 * k)));
    // Adaptive foreground: 108 dp canvas, glyph inside the 66 dp safe zone.
    put(join(dir, "ic_launcher_foreground.png"), png(compose({ shape: "none", scale: 0.9 }), Math.round(108 * k)));
  }
  const bg = tileColor.toUpperCase();
  put(
    join(res, "drawable", "ic_launcher_background.xml"),
    `<?xml version="1.0" encoding="utf-8"?>\n<shape xmlns:android="http://schemas.android.com/apk/res/android" android:shape="rectangle">\n    <solid android:color="${bg}" />\n</shape>\n`,
  );
  rmSync(join(res, "drawable-v24", "ic_launcher_foreground.xml"), { force: true });
  const adaptive = `<?xml version="1.0" encoding="utf-8"?>\n<adaptive-icon xmlns:android="http://schemas.android.com/apk/res/android">\n    <background android:drawable="@drawable/ic_launcher_background" />\n    <foreground android:drawable="@mipmap/ic_launcher_foreground" />\n</adaptive-icon>\n`;
  put(join(res, "mipmap-anydpi-v26", "ic_launcher.xml"), adaptive);
  put(join(res, "mipmap-anydpi-v26", "ic_launcher_round.xml"), adaptive);

  // Status-bar silhouette: same geometry as svyaz-logo-mono.svg, as a vector.
  const arc = /<path d="([^"]+)"/.exec(mono)?.[1];
  const dot = /<circle cx="([\d.]+)" cy="([\d.]+)" r="([\d.]+)"/.exec(mono);
  const strokeW = /stroke-width="([\d.]+)"/.exec(mono)?.[1];
  if (!arc || !dot || !strokeW) throw new Error("svyaz-logo-mono.svg changed shape");
  const [, cx, cy, r] = dot.map(Number);
  const arcPath = arc;
  put(
    join(res, "drawable", "ic_stat_svyaz.xml"),
    `<?xml version="1.0" encoding="utf-8"?>\n<vector xmlns:android="http://schemas.android.com/apk/res/android"\n    android:width="24dp"\n    android:height="24dp"\n    android:viewportWidth="512"\n    android:viewportHeight="512">\n    <path\n        android:pathData="${arcPath}"\n        android:strokeColor="#FFFFFFFF"\n        android:strokeWidth="${strokeW}"\n        android:strokeLineCap="round" />\n    <path\n        android:fillColor="#FFFFFFFF"\n        android:pathData="M${cx - r},${cy}a${r},${r} 0 1,0 ${2 * r},0a${r},${r} 0 1,0 ${-2 * r},0z" />\n</vector>\n`,
  );
} else {
  if (androidOnly) throw new Error("Run tauri android init before generating launcher icons");
  console.log("[icons] Android project not generated yet — skipped res/ (run again after `tauri android init`).");
}

console.log(`[icons] wrote ${written.length} files:`);
for (const f of written) console.log("  " + f);
