import type { Branding, LegalSummary, PublicPolicies } from "../pack";
import { policySummary } from "../pack";
import { openExternal } from "../links";
import { LegalLinks } from "./LegalDocuments";

export default function NodePackSummary({ base, branding, policies, legal }: { base?: string; branding?: Branding; policies?: PublicPolicies; legal?: LegalSummary }) {
  if (!branding && !policies && !legal) return null;
  const logo = branding?.logo_url;
  const safeLogo = logo === "/api/node/logo" ? (base ?? "").replace(/\/$/, "") + logo : "";
  const accent = /^#[\da-f]{6}$/i.test(branding?.accent_color ?? "") ? branding?.accent_color : undefined;
  return (
    <section className="node-note node-public-pack" aria-label="Информация об узле" style={accent ? { borderColor: accent } : undefined}>
      {safeLogo && <img src={safeLogo} alt="" className="node-public-logo" />}
      {branding?.display_name && <strong>{branding.display_name}</strong>}
      {branding?.description && <p>{branding.description}</p>}
      {branding?.rules_markdown && <details><summary>Правила узла</summary>
        {branding.rules_markdown.split(/\r?\n/).map((line, i) => <div key={i}>{/^#{1,6} /.test(line)
          ? <strong>{line.replace(/^#+ /, "")}</strong> : line.replace(/^[-*] /, "• ")}</div>)}
      </details>}
      {policies && <div className="muted small">
        {policySummary(policies)}
        {` · загрузка до ${policies.max_upload_mb} МиБ`}
        {` · гостевые звонки ${policies.guest_calls_enabled ? "разрешены" : "отключены"}`}
      </div>}
      {branding?.support_url.startsWith("https://") && <button type="button" className="ghost small-btn" onClick={() => openExternal(branding.support_url)}>{branding.support_label || "Поддержать сервер"}</button>}
      <LegalLinks base={base} legal={legal} compact />
    </section>
  );
}
