// node crates/crypto-wasm/tests/worker.mjs <wasm-bindgen --target web output dir>
import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import { resolve } from 'node:path';
import { pathToFileURL } from 'node:url';
import { isMainThread, Worker, workerData } from 'node:worker_threads';

if (isMainThread) {
  for (const entropy of [true, false]) {
    await new Promise((ok, fail) => {
      const worker = new Worker(new URL(import.meta.url), {
        workerData: { dir: resolve(process.argv[2]), entropy },
      });
      worker.on('error', fail);
      worker.on('exit', code => code ? fail(new Error(`exit ${code}`)) : ok());
    });
  }
} else {
  const { dir, entropy } = workerData;
  if (!entropy) Object.defineProperty(globalThis, 'crypto', { value: undefined });
  const wasm = await import(pathToFileURL(resolve(dir, 'messeger_crypto.js')));
  await wasm.default({ module_or_path: await readFile(resolve(dir, 'messeger_crypto_bg.wasm')) });
  assert.equal(typeof wasm.identity_generate, 'function');
  assert.equal(typeof wasm.ratchet_self_test, 'function');
  assert.equal(wasm.ratchet_self_test(), entropy);
  const { root, bundle } = JSON.parse(await readFile(new URL('bundle.json', import.meta.url)));
  assert.equal(wasm.ratchet_verify_bundle(root, JSON.stringify(bundle), 1n), true);
  assert.equal(wasm.ratchet_verify_bundle(root, JSON.stringify(bundle), 2n), false);
  bundle.keys[0].key_id = 'substituted';
  assert.equal(wasm.ratchet_verify_bundle(root, JSON.stringify(bundle), 1n), false);
}
