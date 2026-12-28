import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { createRequire } from "node:module";
import test from "node:test";
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import ts from "typescript";

const require = createRequire(import.meta.url);
const source = readFileSync(new URL("../src/components/RichText.tsx", import.meta.url), "utf8");
const js = ts.transpile(source, {
  module: ts.ModuleKind.CommonJS, target: ts.ScriptTarget.ES2022, jsx: ts.JsxEmit.ReactJSX,
}, "RichText.tsx");
const exports = {};
new Function("exports", "require", js)(exports, id => id === "../links" ? {} : require(id));

const render = text => renderToStaticMarkup(createElement(exports.default, { text }));
const body = content => `<div class="md-body">${content}</div>`;
const line = content => `<div class="md-line">${content}</div>`;
const blank = '<div class="md-line md-blank" aria-hidden="true"><br/></div>';

test("RichText preserves line breaks and blank lines, including bilingual posts", () => {
  for (const [text, expected] of [
    ["a\n\nb", line("a") + blank + line("b")],
    ["a\nb", line("a") + line("b")],
    ["RU: текст\n\nEN: text", line("RU: текст") + blank + line("EN: text")],
    ["a\n\n\nb", line("a") + blank + blank + line("b")],
    ["a\r\n\r\nb", line("a") + blank + line("b")],
    ["a\r\rb", line("a") + blank + line("b")],
    ["\na\n", blank + line("a")],
    ["a\n\n", line("a") + blank],
    ["", ""],
  ]) assert.equal(render(text), body(expected), JSON.stringify(text));
});

test("RichText keeps indentation, tabs and repeated spaces", () => {
  assert.equal(render("  a   b\n  \n\tc"), body(line("  a   b") + blank + line("\tc")));
});

test("RichText keeps blank lines in quotes and literal whitespace in fenced code", () => {
  assert.equal(render("> a\n>\n>   b"), body(
    `<blockquote class="md-quote">${line("a")}${blank}${line("  b")}</blockquote>`,
  ));
  assert.equal(render("```\r\n  a\r\n\r\n\t**b**\r\n```"), body(
    '<pre class="md-code-block"><code>  a\n\n\t**b**</code></pre>',
  ));
});

test("RichText renders inline formatting and separates punctuation from long links", () => {
  const url = `https://example.test/${"x".repeat(200)}`;
  assert.equal(render("**bold** *italic* `code` " + url + "."), body(line(
    '<strong>bold</strong> <em>italic</em> <code class="md-inline-code">code</code> ' +
    `<a class="md-link" href="${url}" title="${url}">${url}</a>.`,
  )));
});
