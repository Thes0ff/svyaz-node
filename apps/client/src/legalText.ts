// Safe Markdown subset for the node legal documents (Terms of Use and Privacy
// Policy). The parser returns plain data, and the component renders it as real
// React nodes — never HTML — so a hostile document body cannot inject markup,
// script or an `javascript:` link. It runs unchanged in the Node test runner.

import { nodeDocument } from "./nodeSetup.ts";

export type LegalBlockKind = "heading" | "paragraph" | "bullet" | "quote";

export interface LegalBlock {
  kind: LegalBlockKind;
  /** Heading level 1–6 (only for `heading`). */
  level?: number;
  text: string;
}

export type LegalInlineKind = "text" | "bold" | "italic" | "code" | "link";

export interface LegalInline {
  kind: LegalInlineKind;
  text: string;
  /** Only present for `link`; always an `https?://` URL. */
  href?: string;
}

/** The documents are plain text; a 32 KiB body is the server limit. */
export const LEGAL_MAX_BODY = 32_768;

/**
 * Split one line into inline tokens. Only bare `https://` / `http://` links are
 * recognised, so `javascript:` and `data:` can never become a hyperlink.
 */
export function parseLegalInline(line: string): LegalInline[] {
  const parts: LegalInline[] = [];
  const pattern = /(`[^`\n]+`|\*\*[^*\n]+\*\*|\*[^*\n]+\*|https?:\/\/[^\s<>"']+)/g;
  let last = 0;
  let match: RegExpExecArray | null;
  while ((match = pattern.exec(line)) !== null) {
    if (match.index > last) parts.push({ kind: "text", text: line.slice(last, match.index) });
    const token = match[0];
    if (token.startsWith("`")) {
      parts.push({ kind: "code", text: token.slice(1, -1) });
    } else if (token.startsWith("**")) {
      parts.push({ kind: "bold", text: token.slice(2, -2) });
    } else if (token.startsWith("*")) {
      parts.push({ kind: "italic", text: token.slice(1, -1) });
    } else {
      let href = token;
      let tail = "";
      while (href.length > 0 && ".,;:!?)]}".includes(href[href.length - 1])) {
        tail = href[href.length - 1] + tail;
        href = href.slice(0, -1);
      }
      if (href) {
        parts.push({ kind: "link", text: href, href });
        if (tail) parts.push({ kind: "text", text: tail });
      } else {
        parts.push({ kind: "text", text: token });
      }
    }
    last = match.index + token.length;
  }
  if (last < line.length) parts.push({ kind: "text", text: line.slice(last) });
  return parts;
}

/**
 * Parse a document into blocks. Supported: `#`–`######` headings, `-`/`*`
 * bullets, `>` quotes, blank-line paragraphs and inline emphasis/code/links.
 * Everything else is kept verbatim as paragraph text.
 */
export function parseLegalMarkdown(text: string): LegalBlock[] {
  const blocks: LegalBlock[] = [];
  const lines = String(text ?? "").slice(0, LEGAL_MAX_BODY).split(/\r?\n/);
  for (const raw of lines) {
    const line = raw.trimEnd();
    const trimmed = line.trimStart();
    if (!trimmed) continue;
    const heading = /^(#{1,6})\s+(.*)$/.exec(trimmed);
    if (heading) {
      blocks.push({ kind: "heading", level: heading[1].length, text: heading[2].trim() });
      continue;
    }
    if (/^[-*]\s+/.test(trimmed)) {
      blocks.push({ kind: "bullet", text: trimmed.replace(/^[-*]\s+/, "") });
      continue;
    }
    if (trimmed.startsWith(">")) {
      blocks.push({ kind: "quote", text: trimmed.replace(/^>\s?/, "") });
      continue;
    }
    // A numbered list is rendered as a plain paragraph line: predictable and
    // enough for the operator templates.
    blocks.push({ kind: "paragraph", text: line });
  }
  return blocks;
}

/** Fetch `GET <base>/api/node/legal`; a failure returns `null` (docs are optional). */
export async function fetchLegalDocs(
  base: string,
  options: { timeoutMs?: number } = {},
): Promise<import("./pack").LegalDocs | null> {
  const root = String(base ?? "").trim().replace(/\/+$/, "");
  if (!root) return null;
  try {
    const response = await nodeDocument(root, "legal", options.timeoutMs ?? 8000);
    if (!response.ok) return null;
    const data: unknown = await response.json();
    if (!data || typeof data !== "object") return null;
    const record = data as Record<string, unknown>;
    const text = (key: string) => (typeof record[key] === "string" ? record[key] as string : "");
    return {
      version: typeof record.version === "number" && Number.isFinite(record.version) ? Math.max(0, Math.trunc(record.version)) : 0,
      require_acceptance: record.require_acceptance === true,
      contact: text("contact"),
      terms_markdown: text("terms_markdown").slice(0, LEGAL_MAX_BODY),
      privacy_markdown: text("privacy_markdown").slice(0, LEGAL_MAX_BODY),
      processing_markdown: text("processing_markdown").slice(0, LEGAL_MAX_BODY),
    };
  } catch {
    return null;
  }
}

export type LegalChecks = Partial<Record<"terms" | "privacy" | "processing", boolean>>;

export function acceptedAll(legal: import("./pack").LegalSummary | undefined, checks: LegalChecks): boolean {
  return Boolean(legal && (legal.has_terms || legal.has_privacy)
    && (!legal.has_terms || checks.terms)
    && (!legal.has_privacy || checks.privacy)
    && (!legal.has_processing || checks.processing));
}
