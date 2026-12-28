import { russianSource } from './localizedSource.mjs';
import assert from "node:assert/strict";
import test from "node:test";
import { readFileSync } from "node:fs";
import { createRequire } from "node:module";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import Module from "node:module";
import ts from "typescript";
import { isGuestSurface } from "../src/diagnostics.ts";
import { setLanguage } from "../src/i18n.ts";

const client = join(dirname(fileURLToPath(import.meta.url)), "..");
const require = createRequire(join(client, "package.json"));

test("GuestCall renders a self-contained guest join screen", async () => {
  const source = readFileSync(join(client, "src/components/GuestCall.tsx"), "utf8");
  function component(name) {
    const path = join(client, `src/components/${name}.tsx`);
    const { outputText } = ts.transpileModule(readFileSync(path, 'utf8'), {
      compilerOptions: { jsx: ts.JsxEmit.ReactJSX, module: ts.ModuleKind.CommonJS, target: ts.ScriptTarget.ES2022 },
    });
    const loaded = new Module(path);
    loaded.filename = path;
    loaded.paths = Module._nodeModulePaths(client);
    const original = loaded.require.bind(loaded);
    loaded.require = id => {
      if (id === './PeerAudio' || id === './Icon') return component(id.slice(2)).exports;
      return original(id.startsWith('../') && !id.endsWith('.ts') ? `${id}.ts` : id);
    };
    loaded._compile(outputText, path);
    return loaded;
  }
  const loaded = component('GuestCall');
  const React = require("react");
  const { renderToStaticMarkup } = require("react-dom/server");
  const render = () => renderToStaticMarkup(React.createElement(loaded.exports.default, {
    base: "https://example.test/bridge/svyaz1demo", token: "invite-token",
  }));

  setLanguage('en');
  const english = render();
  assert.match(english, /Guest call/);
  assert.match(english, /Checking invitation/);
  assert.match(english, /The server can access audio and video/);
  assert.doesNotMatch(english, /[а-яё]/i);
  setLanguage('ru');
  const html = render();
  assert.match(html, /Проверяем приглашение/);
  assert.match(html, /Гостевой звонок/);
  assert.match(russianSource(source), /Имя для звонка/);
  assert.match(russianSource(source), /Войти в звонок/);
  assert.match(source, /guest\/calls/);
  assert.match(source, /guest\/rooms/);
  assert.match(source, /guest:/);
  assert.match(html, /Гостевой доступ к звонку не обеспечивает сквозное шифрование/);
  assert.doesNotMatch(source, /localStorage|sessionStorage|indexedDB|web\/engine/);
});

test("guest invitations warn the inviter that guests can access call media", () => {
  const source = russianSource(readFileSync(join(client, "src/components/GuestInvites.tsx"), "utf8"));
  assert.match(source, /Гости смогут слышать и видеть участников/);
  assert.match(source, /DTLS-SRTP/);
});

test("guest call surfaces never persist diagnostic logs to localStorage", () => {
  assert.equal(isGuestSurface("/join/abc_DEF-123"), true);
  assert.equal(isGuestSurface("/bridge/svyaz1aaaaaaaaaaaaaaaaaaaaaaaaaa/join/token"), true);
  assert.equal(isGuestSurface("/"), false);
  assert.equal(isGuestSurface("/settings"), false);
  const diagnostics = readFileSync(join(client, "src/diagnostics.ts"), "utf8");
  assert.match(diagnostics, /isGuestSurface\(window\.location\?\.pathname/);
});
