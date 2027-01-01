import { readFileSync } from "node:fs";
import * as scope from "../src/web/sessionScope.ts";
import * as recovery from "../src/web/recovery.ts";
import ts from "typescript";
import * as i18n from "../src/i18n.ts";
import * as wasm from "../src/web/wasm/messeger_crypto.js";

const read = path => readFileSync(new URL("../src/web/" + path, import.meta.url));
await wasm.default({ module_or_path: read("wasm/messeger_crypto_bg.wasm") });

// Exercise the actual engine methods and WASM without starting a browser session.
function load(file, imports) {
  const source = read(file).toString().replace("import.meta.url", JSON.stringify(import.meta.url))
    .replace("import.meta.env.DEV", "false");
  const js = ts.transpile(source, { module: ts.ModuleKind.CommonJS, target: ts.ScriptTarget.ES2022 });
  const exports = {};
  Function("exports", "require", js)(exports, id => imports[id] ?? {});
  return exports;
}
const crypto = load("crypto.ts", { "./wasm/messeger_crypto.js": wasm });
const api = load("api.ts", { "../i18n.ts": i18n });
export const { ApiFailure } = api;
const { WebEngine } = load("engine.ts", {
  "./sessionScope": scope, "./recovery": recovery, "../diagnostics": { diag: { warn() {}, info() {} } },
  "./crypto": crypto, "./api": api, "../i18n.ts": i18n,
});
const { WebStore } = load("db.ts", { "../i18n.ts": i18n });
export { crypto, WebEngine, WebStore, wasm, i18n, recovery };
