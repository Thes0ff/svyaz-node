// Node legal documents (Terms of Use / Privacy Policy) for the login,
// connection, guest-call and settings surfaces.
//
// The body is stored by the node operator as Markdown and rendered from
// `legalText.ts` data as React nodes — never as raw injected HTML — so a
// document cannot inject markup, script or a `javascript:` link.

import { useEffect, useMemo, useState, type ReactNode } from "react";
import { invoke } from "../bridge";
import { openExternal } from "../links";
import type { LegalDocs, LegalSummary } from "../pack";
import { fetchLegalDocs, parseLegalInline, parseLegalMarkdown } from "../legalText";
import type { UserDto } from "../types";
import { acceptedAll, type LegalChecks } from "../legalText";

function inlineNodes(line: string, keyBase: string): ReactNode[] {
  return parseLegalInline(line).map((part, index) => {
    const key = `${keyBase}-${index}`;
    switch (part.kind) {
      case "bold":
        return <strong key={key}>{part.text}</strong>;
      case "italic":
        return <em key={key}>{part.text}</em>;
      case "code":
        return <code className="md-inline-code" key={key}>{part.text}</code>;
      case "link":
        return (
          <a
            key={key}
            className="md-link"
            href={part.href}
            title={part.href}
            onClick={(event) => {
              event.preventDefault();
              if (part.href) openExternal(part.href);
            }}
          >
            {part.text}
          </a>
        );
      default:
        return part.text;
    }
  });
}

/** Safe rendering of one legal document body. */
export function LegalMarkdown({ text }: { text: string }) {
  const blocks = useMemo(() => parseLegalMarkdown(text), [text]);
  return (
    <div className="legal-doc-body">
      {blocks.map((block, index) => {
        const key = `legal-${index}`;
        if (block.kind === "heading") {
          const Tag = (`h${Math.min(6, Math.max(1, block.level ?? 2))}` as "h1");
          return <Tag key={key}>{inlineNodes(block.text, key)}</Tag>;
        }
        if (block.kind === "bullet") {
          return <div className="legal-doc-bullet" key={key}>• {inlineNodes(block.text, key)}</div>;
        }
        if (block.kind === "quote") {
          return <blockquote key={key}>{inlineNodes(block.text, key)}</blockquote>;
        }
        return <p key={key}>{inlineNodes(block.text, key)}</p>;
      })}
    </div>
  );
}

type Tab = keyof LegalChecks;

export function LegalChoices({ legal, checks, onChange }: {
  legal: LegalSummary; checks: LegalChecks; onChange: (value: LegalChecks) => void;
}) {
  const choice = (key: Tab, label: string) => (
    <label className="legal-consent">
      <input type="checkbox" checked={checks[key] === true}
        onChange={(event) => onChange({ ...checks, [key]: event.target.checked })} />
      <span>{label}</span>
    </label>
  );
  return <div>
    {legal.has_terms && choice("terms", "Принимаю условия использования")}
    {legal.has_privacy && choice("privacy", "Подтверждаю ознакомление с политикой конфиденциальности")}
    {legal.has_processing && choice("processing", "Даю согласие на обработку персональных данных")}
  </div>;
}

/** Modal with both documents. Fetches the full text once per open. */
export function LegalDocumentsDialog({
  base,
  summary,
  initialTab = "terms",
  onClose,
}: {
  base?: string;
  summary?: LegalSummary;
  initialTab?: Tab;
  onClose: () => void;
}) {
  const [tab, setTab] = useState<Tab>(initialTab);
  const [docs, setDocs] = useState<LegalDocs | null>(null);
  const [error, setError] = useState(false);

  useEffect(() => {
    let cancelled = false;
    if (!base) {
      setError(true);
      return;
    }
    void fetchLegalDocs(base).then((loaded) => {
      if (cancelled) return;
      if (loaded) setDocs(loaded);
      else setError(true);
    });
    return () => {
      cancelled = true;
    };
  }, [base]);

  useEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      if (event.key === "Escape") onClose();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [onClose]);

  const hasTerms = docs ? docs.terms_markdown.trim().length > 0 : summary?.has_terms !== false;
  const hasPrivacy = docs ? docs.privacy_markdown.trim().length > 0 : summary?.has_privacy !== false;
  const body = docs?.[`${tab}_markdown`] ?? "";
  const contact = docs?.contact || summary?.contact || "";
  const version = docs?.version ?? summary?.version ?? 0;

  return (
    <div className="modal-backdrop legal-modal" role="dialog" aria-modal="true" aria-label="Правовые документы узла">
      <div className="modal legal-modal-card">
        <div className="legal-modal-head">
          <div className="segmented" role="tablist">
            <button type="button" role="tab" aria-selected={tab === "terms"} className={tab === "terms" ? "active" : ""} onClick={() => setTab("terms")}>
              Условия использования
            </button>
            <button type="button" role="tab" aria-selected={tab === "privacy"} className={tab === "privacy" ? "active" : ""} onClick={() => setTab("privacy")}>
              Политика конфиденциальности
            </button>
            {summary?.has_processing && <button type="button" role="tab" aria-selected={tab === "processing"}
              className={tab === "processing" ? "active" : ""} onClick={() => setTab("processing")}>Обработка данных</button>}
          </div>
          <button type="button" className="ghost" onClick={onClose}>Закрыть</button>
        </div>
        <div className="legal-modal-meta muted small">
          Версия документов: {version || "—"}
          {contact && <> · Контакт: {contact}</>}
        </div>
        {error && <div className="login-error">Не удалось загрузить текст документов. Проверьте подключение к узлу.</div>}
        {!error && !docs && <div className="muted small">Загружаем документы…</div>}
        {!error && docs && (
          ((tab === "terms" && !hasTerms) || (tab === "privacy" && !hasPrivacy))
            ? <div className="muted small">Оператор узла не опубликовал этот документ.</div>
            : <LegalMarkdown text={body} />
        )}
      </div>
    </div>
  );
}

/**
 * «Условия использования · Политика конфиденциальности» links. Rendered where
 * the node profile is shown (connection screen, login, «О сервере», guest
 * call). Hidden when the node publishes neither document.
 */
export function LegalLinks({
  base,
  legal,
  compact = false,
}: {
  base?: string;
  legal?: LegalSummary;
  compact?: boolean;
}) {
  const [open, setOpen] = useState<Tab | null>(null);
  if (!legal || (!legal.has_terms && !legal.has_privacy)) return null;
  return (
    <div className={compact ? "legal-links compact" : "legal-links"}>
      {legal.has_terms && (
        <button type="button" className="legal-link" onClick={() => setOpen("terms")}>
          Условия использования
        </button>
      )}
      {legal.has_privacy && (
        <button type="button" className="legal-link" onClick={() => setOpen("privacy")}>
          Политика конфиденциальности
        </button>
      )}
      {legal.has_processing && <button type="button" className="legal-link" onClick={() => setOpen("processing")}>Согласие на обработку данных</button>}
      {legal.version > 0 && <span className="muted small">ред. {legal.version}</span>}
      {open && <LegalDocumentsDialog base={base} summary={legal} initialTab={open} onClose={() => setOpen(null)} />}
    </div>
  );
}

/**
 * Non-blocking bar for an already signed-in account whose accepted version is
 * behind the published one. Dismissible; acceptance is explicit.
 */
export function LegalAcceptanceBanner({
  legal,
  acceptedVersion,
  base,
  onAccepted,
  onDismiss,
}: {
  legal?: LegalSummary;
  acceptedVersion?: number;
  base?: string;
  onAccepted: (user: UserDto) => void;
  onDismiss: () => void;
}) {
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [open, setOpen] = useState(false);
  const [checks, setChecks] = useState<LegalChecks>({});
  useEffect(() => setChecks({}), [base, legal?.version]);
  if (!legal || !legal.require_acceptance || legal.version === 0) return null;
  if ((acceptedVersion ?? 0) >= legal.version) return null;

  async function accept() {
    setBusy(true);
    setError(null);
    try {
      const user = await invoke<UserDto>("accept_legal", { version: legal?.version ?? 0, checks });
      onAccepted(user);
    } catch (err) {
      setError(String(err));
    } finally {
      setBusy(false);
    }
  }

  return (
    <div className="legal-banner" role="status">
      <span>
        Оператор узла обновил правовые документы (редакция {legal.version}). Примите новую редакцию, чтобы продолжить пользоваться узлом.
      </span>
      <LegalChoices legal={legal} checks={checks} onChange={setChecks} />
      <span className="legal-banner-actions">
        <button type="button" className="ghost small" onClick={() => setOpen(true)}>Открыть</button>
        <button type="button" className="primary small" disabled={busy || !acceptedAll(legal, checks)} onClick={() => void accept()}>
          {busy ? "Сохраняем…" : "Принимаю"}
        </button>
        <button type="button" className="ghost small" onClick={onDismiss}>Позже</button>
      </span>
      {error && <div className="login-error">{error}</div>}
      {open && <LegalDocumentsDialog base={base} summary={legal} onClose={() => setOpen(false)} />}
    </div>
  );
}
