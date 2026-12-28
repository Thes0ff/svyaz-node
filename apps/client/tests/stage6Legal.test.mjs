import { russianSource } from './localizedSource.mjs';
// Stage 6: the node legal documents are plain data and are rendered as React
// nodes, so a hostile operator body cannot inject HTML, script or a
// `javascript:` link. The registration consent gate is checked in the source
// because the form itself is React state.

import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import { runInNewContext } from "node:vm";

import {
  LEGAL_MAX_BODY,
  acceptedAll,
  parseLegalInline,
  parseLegalMarkdown,
} from "../src/legalText.ts";

const root = new URL("../src/", import.meta.url);
const source = (path) => russianSource(readFileSync(new URL(path, root), "utf8"));

test("license navigation leaves the offline shell intact", async () => {
  const origin = "https://example.test";
  const writes = [];
  let onFetch;
  runInNewContext(readFileSync(new URL("../public/sw.js", import.meta.url), "utf8"), {
    URL,
    self: {
      location: { origin },
      addEventListener(type, handler) {
        if (type === "fetch") onFetch = handler;
      },
    },
    fetch: async (request) => new Response(request.url),
    caches: { open: async () => ({
      async put(key, response) { writes.push([key, await response.text()]); },
    }) },
  });
  function navigate(path) {
    let response;
    onFetch({
      request: { url: origin + path, method: "GET", mode: "navigate" },
      respondWith(value) { response = value; },
    });
    return response;
  }
  await navigate("/");
  assert.deepEqual(writes, [["/", origin + "/"]]);
  const license = await navigate("/licenses/LICENSES/Apache-2.0.txt");
  assert.deepEqual(writes, [["/", origin + "/"]]);
  assert.equal(license, undefined);
  assert.equal(await navigate("/licenses/NOTICE.txt?v=1"), undefined);
});

test("markdown keeps raw HTML as text, never as markup", () => {
  const blocks = parseLegalMarkdown("<script>alert(1)</script>");
  assert.equal(blocks.length, 1);
  assert.equal(blocks[0].kind, "paragraph");
  assert.equal(blocks[0].text, "<script>alert(1)</script>");
  assert.equal("html" in blocks[0], false);
});

test("headings, bullets and quotes become typed blocks", () => {
  const blocks = parseLegalMarkdown("# Условия\n- первый\n> цитата\nобычный текст");
  assert.deepEqual(
    blocks.map((block) => [block.kind, block.level ?? 0, block.text]),
    [
      ["heading", 1, "Условия"],
      ["bullet", 0, "первый"],
      ["quote", 0, "цитата"],
      ["paragraph", 0, "обычный текст"],
    ],
  );
});

test("only https/http links are produced; javascript: stays text", () => {
  const evil = parseLegalInline("javascript:alert(1)");
  assert.equal(evil.every((part) => part.kind === "text"), true);

  const html = parseLegalInline("<a href=\"https://evil\">x</a>");
  assert.equal(html.some((part) => part.kind === "link" && !/^https?:\/\//.test(part.href ?? "")), false);

  const good = parseLegalInline("см. https://example.org/rules, спасибо");
  const link = good.find((part) => part.kind === "link");
  assert.equal(link.href, "https://example.org/rules");
  assert.equal(good[good.length - 1].text.includes("спасибо"), true);
});

test("bold, italic and inline code are tokenised", () => {
  const parts = parseLegalInline("**важно** *курсив* `code`");
  assert.deepEqual(
    parts.map((part) => part.kind),
    ["bold", "text", "italic", "text", "code"],
  );
});

test("bodies are capped like the server limit", () => {
  const huge = "a".repeat(LEGAL_MAX_BODY + 5000);
  const blocks = parseLegalMarkdown(huge);
  assert.equal(blocks[0].text.length, LEGAL_MAX_BODY);
});

test("documents render through React nodes, not dangerouslySetInnerHTML", () => {
  const component = source("components/LegalDocuments.tsx");
  assert.equal(component.includes("dangerouslySetInnerHTML"), false);
  assert.equal(component.includes("openExternal"), true);
  const markdown = source("legalText.ts");
  assert.equal(markdown.includes("dangerouslySetInnerHTML"), false);
});

test("each published document requires its own affirmative choice", () => {
  const legal = { has_terms: true, has_privacy: true };
  assert.equal(acceptedAll(legal, {}), false);
  assert.equal(acceptedAll(legal, { terms: true }), false);
  assert.equal(acceptedAll(legal, { privacy: true }), false);
  const pair = { terms: true, privacy: true };
  assert.equal(acceptedAll(legal, pair), true);
  assert.equal(acceptedAll({ ...legal, has_processing: true }, pair), false);
  assert.equal(acceptedAll({ ...legal, has_processing: true }, { ...pair, processing: true }), true);
});

test("registration blocks the button until all required boxes are checked", () => {
  const login = source("components/LoginScreen.tsx");
  assert.match(login, /LegalChoices/);
  assert.match(login, /acceptedAll\(legal, checks\)/);
  assert.match(login, /registering && Boolean\(legal\?\.require_acceptance\)/);
  const app = source("App.tsx");
  assert.match(app, /acceptedLegalVersion/);
  assert.match(app, /legalAccepted/);
  assert.match(app, /LegalAcceptanceBanner/);
});

test("the update settings have an auto-check switch and a feed source", () => {
  const settings = source("components/SettingsScreen.tsx");
  assert.match(settings, /auto_update_check/);
  assert.match(settings, /check_app_update/);
  assert.match(settings, /<UpdatePanel/);
  assert.doesNotMatch(settings, /download_app_update|"install_update"/);
  assert.match(source("components/UpdateModal.tsx"), /invoke\("install_desktop_update"/);
  assert.match(settings, /Проверить обновления узла/);
  // No background request when the operator turns auto-check off.
  const app = source("App.tsx");
  assert.match(app, /autoCheck === "0"/);
});

test("the admin can edit both documents and the abuse contact", () => {
  const settings = source("components/SettingsScreen.tsx");
  assert.match(settings, /Правовые документы \(ToS \/ Приватность\)/);
  assert.match(settings, /terms_markdown/);
  assert.match(settings, /privacy_markdown/);
  assert.match(settings, /require_acceptance/);
  assert.match(settings, /\/api\/admin\/legal/);
});
