import { t as tr, subscribeLanguage } from "./i18n.ts";
// Matches messeger_shared::MAX_UPLOAD_MIB (whole encrypted container).
export const MAX_UPLOAD_MIB = 32768;

export interface Branding {
  display_name: string;
  description: string;
  rules_markdown: string;
  accent_color: string;
  logo_url: string;
  support_url: string;
  support_label: string;
}

export interface PublicPolicies {
  registration_mode: "open" | "invite_only" | "closed";
  guest_calls_enabled: boolean;
  official_news_enabled: boolean;
  developer_feedback_enabled: boolean;
  max_upload_mb: number;
  federation_policy: "open" | "allowlist" | "blocklist" | "disabled";
}

export interface Policies extends PublicPolicies {
  media_retention_days: number | null;
  max_users: number | null;
}

export interface FederationRule {
  target: string;
  rule_type: "allow" | "block";
  note?: string;
  [key: string]: unknown;
}

export interface Pack {
  policies: Policies;
  branding: Branding;
  /** Absent in a stage-5 export; the node then keeps its current documents. */
  legal?: LegalDocs;
  federation_rules: FederationRule[];
}

/** Public summary of the node legal documents (signed inside `profile_signature`). */
export interface LegalSummary {
  version: number;
  require_acceptance: boolean;
  has_terms: boolean;
  has_privacy: boolean;
  has_processing?: boolean;
  contact: string;
}

/** Full documents served by `GET /api/node/legal` and edited in the admin panel. */
export interface LegalDocs {
  version: number;
  require_acceptance: boolean;
  contact: string;
  terms_markdown: string;
  privacy_markdown: string;
  processing_markdown?: string;
}

export const DEFAULT_LEGAL: LegalDocs = {
  version: 0, require_acceptance: false, contact: "", terms_markdown: "", privacy_markdown: "",
};

export const DEFAULT_BRANDING: Branding = {
  display_name: "", description: "", rules_markdown: "", accent_color: "#5b8def",
  logo_url: "", support_url: "", support_label: "",
};

function makePACK_PRESETS() { return [
  {
    id: "private", label: tr("pack1692"), preview: tr("pack1693"),
    legal: { require_acceptance: false },
    policies: { registration_mode: "invite_only", guest_calls_enabled: true, official_news_enabled: true, max_upload_mb: 25, media_retention_days: 90, max_users: 20, federation_policy: "disabled" },
  },
  {
    id: "community", label: tr("pack1694"), preview: tr("pack1695"),
    legal: { require_acceptance: false },
    policies: { registration_mode: "invite_only", guest_calls_enabled: true, official_news_enabled: true, max_upload_mb: 100, media_retention_days: 180, max_users: 500, federation_policy: "allowlist" },
  },
  {
    id: "open", label: tr("SettingsScreen1087"), preview: tr("pack1696"),
    legal: { require_acceptance: true },
    policies: { registration_mode: "open", guest_calls_enabled: false, official_news_enabled: true, max_upload_mb: 25, media_retention_days: 30, max_users: null, federation_policy: "open" },
  },
] as const; }
export let PACK_PRESETS = makePACK_PRESETS();
subscribeLanguage(() => { PACK_PRESETS = makePACK_PRESETS(); });

const DEFAULT_POLICIES: Policies = {
  registration_mode: "invite_only", guest_calls_enabled: true, official_news_enabled: true,
  developer_feedback_enabled: true, max_upload_mb: 25,
  media_retention_days: 90, max_users: 20, federation_policy: "disabled",
};

export function normalizeLegal(value: unknown): LegalDocs {
  const source = value && typeof value === "object" ? value as Record<string, unknown> : {};
  const text = (raw: unknown) => typeof raw === "string" ? raw : "";
  return {
    version: typeof source.version === "number" && Number.isFinite(source.version) ? Math.max(0, Math.trunc(source.version)) : 0,
    require_acceptance: source.require_acceptance === true,
    contact: text(source.contact).slice(0, 256),
    terms_markdown: text(source.terms_markdown).slice(0, 32768),
    privacy_markdown: text(source.privacy_markdown).slice(0, 32768),
    ...(source.processing_markdown ? { processing_markdown: text(source.processing_markdown).slice(0, 32768) } : {}),
  };
}

export function normalizePack(value: unknown): Pack {
  const source = value && typeof value === "object" ? value as Record<string, unknown> : {};
  const p = source.policies && typeof source.policies === "object" ? source.policies as Record<string, unknown> : {};
  const b = source.branding && typeof source.branding === "object" ? source.branding as Record<string, unknown> : {};
  const registration = ["open", "invite_only", "closed"].includes(String(p.registration_mode)) ? p.registration_mode as Policies["registration_mode"] : DEFAULT_POLICIES.registration_mode;
  const federation = ["open", "allowlist", "blocklist", "disabled"].includes(String(p.federation_policy)) ? p.federation_policy as Policies["federation_policy"] : DEFAULT_POLICIES.federation_policy;
  const branding = { ...DEFAULT_BRANDING };
  for (const key of Object.keys(branding) as (keyof Branding)[]) {
    if (typeof b[key] === "string") branding[key] = b[key] as string;
  }
  if (!/^#[\da-f]{6}$/i.test(branding.accent_color)) branding.accent_color = DEFAULT_BRANDING.accent_color;
  if (branding.logo_url !== "/api/node/logo") branding.logo_url = "";
  if (branding.support_url && !/^https:\/\//i.test(branding.support_url)) branding.support_url = "";
  return {
    policies: {
      registration_mode: registration,
      official_news_enabled: p.official_news_enabled !== false,
      developer_feedback_enabled: p.developer_feedback_enabled !== false,
      guest_calls_enabled: p.guest_calls_enabled === undefined ? DEFAULT_POLICIES.guest_calls_enabled : p.guest_calls_enabled === true,
      max_upload_mb: typeof p.max_upload_mb === "number" && Number.isFinite(p.max_upload_mb) ? Math.max(1, Math.min(MAX_UPLOAD_MIB, p.max_upload_mb)) : DEFAULT_POLICIES.max_upload_mb,
      federation_policy: federation,
      media_retention_days: p.media_retention_days === null ? null : typeof p.media_retention_days === "number" && Number.isFinite(p.media_retention_days) ? Math.max(1, Math.min(3650, p.media_retention_days)) : DEFAULT_POLICIES.media_retention_days,
      max_users: p.max_users === null ? null : typeof p.max_users === "number" && Number.isFinite(p.max_users) ? Math.max(1, Math.min(1000000, p.max_users)) : DEFAULT_POLICIES.max_users,
    },
    branding,
    ...(source.legal && typeof source.legal === "object" ? { legal: normalizeLegal(source.legal) } : {}),
    federation_rules: Array.isArray(source.federation_rules) ? source.federation_rules.filter((r): r is FederationRule => Boolean(r && typeof r === "object" && typeof (r as FederationRule).target === "string" && ["allow", "block"].includes((r as FederationRule).rule_type))) : [],
  };
}

export function applyPackPreset(id: string): Policies {
  const preset = PACK_PRESETS.find((item) => item.id === id) ?? PACK_PRESETS[0];
  return { ...preset.policies, developer_feedback_enabled: true };
}

/** Whether the preset makes new accounts tick the legal acceptance box. */
export function presetRequiresLegal(id: string): boolean {
  const preset = PACK_PRESETS.find((item) => item.id === id) ?? PACK_PRESETS[0];
  return preset.legal.require_acceptance;
}

export function policySummary(value: Partial<Policies>): string {
  const registration = value.registration_mode === "open" ? tr("NodeConnectScreen832") : value.registration_mode === "closed" ? tr("NodeConnectScreen833") : tr("pack1697");
  const federation = value.federation_policy === "open" ? tr("pack1698") : value.federation_policy === "allowlist" ? tr("pack1699") : value.federation_policy === "blocklist" ? tr("pack1700") : tr("pack1701");
  return `${registration} · ${federation}`;
}
