// Browser sanitizer probe, run by `tests/wasm_sanitize.rs`.
//
// Loads the real wasm-bindgen build, sanitizes a JPEG that carries EXIF GPS and
// camera-model strings, and writes both the cleaned bytes and the metadata back
// so Rust can assert on them.

import { readFileSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

const here = dirname(fileURLToPath(import.meta.url));
const wasmDir = join(here, "..", "..", "..", "apps", "client", "src", "web", "wasm");

const [, , inputPath, metaPath, outPath] = process.argv;
if (!inputPath || !metaPath || !outPath) {
  console.error("usage: node wasm_sanitize.mjs <input.jpg> <meta.json> <out.bin>");
  process.exit(2);
}

const wasm = await import(pathToFileURL(join(wasmDir, "messeger_crypto.js")).href);
await wasm.default({
  module_or_path: new Uint8Array(readFileSync(join(wasmDir, "messeger_crypto_bg.wasm"))),
});

const input = new Uint8Array(readFileSync(inputPath));
const result = wasm.sanitize_image(input, 2048, 82, false);
const meta = {
  mime: result.mime,
  width: result.width,
  height: result.height,
  originalSize: result.originalSize,
  sanitizedSize: result.sanitizedSize,
  strippedMetadata: result.strippedMetadata,
  animated: result.animated,
};
const bytes = result.bytes;
result.free();

writeFileSync(outPath, Buffer.from(bytes));
writeFileSync(metaPath, JSON.stringify(meta));
