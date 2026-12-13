import { memo, useMemo, type ReactNode } from "react";
import { openExternal } from "../links";

// A deliberately small, allocation-friendly Markdown subset. Everything is
// rendered as real React nodes (never `dangerouslySetInnerHTML`), so a hostile
// message body cannot inject markup or script.
//
// Supported: **bold**, *italic*, `inline code`, ``` fenced blocks, > quotes and
// bare http(s) links.

const INLINE = /(`[^`\n]+`|\*\*[^*\n]+\*\*|\*[^*\n]+\*|https?:\/\/[^\s<>"']+)/g;

function trimUrl(raw: string): { url: string; tail: string } {
  let url = raw;
  let tail = "";
  while (url.length > 0 && ".,;:!?)]}".includes(url[url.length - 1])) {
    tail = url[url.length - 1] + tail;
    url = url.slice(0, -1);
  }
  return { url, tail };
}

function renderInline(text: string, keyBase: string): ReactNode[] {
  const nodes: ReactNode[] = [];
  let last = 0;
  let key = 0;
  INLINE.lastIndex = 0;
  let match: RegExpExecArray | null;
  while ((match = INLINE.exec(text)) !== null) {
    if (match.index > last) nodes.push(text.slice(last, match.index));
    const token = match[0];
    const id = `${keyBase}-i${key++}`;
    if (token.startsWith("`")) {
      nodes.push(
        <code className="md-inline-code" key={id}>
          {token.slice(1, -1)}
        </code>,
      );
    } else if (token.startsWith("**")) {
      nodes.push(
        <strong key={id}>{token.slice(2, -2)}</strong>,
      );
    } else if (token.startsWith("*")) {
      nodes.push(<em key={id}>{token.slice(1, -1)}</em>);
    } else {
      const { url, tail } = trimUrl(token);
      if (!url) {
        nodes.push(token);
      } else {
        nodes.push(
          <a
            key={id}
            className="md-link"
            href={url}
            title={url}
            onClick={(event) => {
              event.preventDefault();
              openExternal(url);
            }}
          >
            {url}
          </a>,
        );
        if (tail) nodes.push(tail);
      }
    }
    last = match.index + token.length;
  }
  if (last < text.length) nodes.push(text.slice(last));
  return nodes;
}

/**
 * Parse the whole body once per text change. The result is a React tree, so a
 * re-render of the surrounding bubble (new props, menu state, …) reuses it
 * instead of re-running the regexes and rebuilding every block.
 */
function parseBody(text: string): ReactNode[] {
  const lines = text.split("\n");
  const blocks: ReactNode[] = [];
  let i = 0;
  let key = 0;

  while (i < lines.length) {
    const line = lines[i];
    const trimmed = line.trimStart();

    if (trimmed.startsWith("```")) {
      const body: string[] = [];
      i += 1;
      while (i < lines.length && !lines[i].trimStart().startsWith("```")) {
        body.push(lines[i]);
        i += 1;
      }
      if (i < lines.length) i += 1; // closing fence
      blocks.push(
        <pre className="md-code-block" key={`b${key++}`}>
          <code>{body.join("\n")}</code>
        </pre>,
      );
      continue;
    }

    if (trimmed.startsWith(">")) {
      const body: string[] = [];
      while (i < lines.length && lines[i].trimStart().startsWith(">")) {
        body.push(lines[i].replace(/^\s*>\s?/, ""));
        i += 1;
      }
      blocks.push(
        <blockquote className="md-quote" key={`b${key++}`}>
          {body.map((entry, index) => (
            <p key={`q${index}`}>{renderInline(entry, `b${key}-${index}`)}</p>
          ))}
        </blockquote>,
      );
      continue;
    }

    if (trimmed === "") {
      i += 1;
      continue;
    }

    blocks.push(
      <p className="md-line" key={`b${key++}`}>
        {renderInline(line, `b${key}`)}
      </p>,
    );
    i += 1;
  }

  return blocks;
}

function RichText({ text }: { text: string }) {
  const blocks = useMemo(() => parseBody(text), [text]);
  return <div className="md-body">{blocks}</div>;
}

export default memo(RichText);
