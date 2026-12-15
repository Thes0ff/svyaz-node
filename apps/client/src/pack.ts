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
  federation_rules: FederationRule[];
}

export const DEFAULT_BRANDING: Branding = {
  display_name: "", description: "", rules_markdown: "", accent_color: "#5b8def",
  logo_url: "", support_url: "", support_label: "",
};

export const PACK_PRESETS = [
  {
    id: "private", label: "Семейный / личный", preview: "Приглашения · небольшие лимиты · гостевые звонки",
    policies: { registration_mode: "invite_only", guest_calls_enabled: true, max_upload_mb: 25, media_retention_days: 90, max_users: 20, federation_policy: "disabled" },
  },
  {
    id: "community", label: "Игровое сообщество", preview: "Открытая или приглашённая регистрация · увеличенная загрузка · гостевые звонки",
    policies: { registration_mode: "invite_only", guest_calls_enabled: true, max_upload_mb: 100, media_retention_days: 180, max_users: 500, federation_policy: "allowlist" },
  },
  {
    id: "open", label: "Публичный узел", preview: "Открытая регистрация · ограниченная загрузка и хранение · открытая федерация",
    policies: { registration_mode: "open", guest_calls_enabled: false, max_upload_mb: 25, media_retention_days: 30, max_users: null, federation_policy: "open" },
  },
] as const;

const DEFAULT_POLICIES: Policies = {
  registration_mode: "invite_only", guest_calls_enabled: true, max_upload_mb: 25,
  media_retention_days: 90, max_users: 20, federation_policy: "disabled",
};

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
      guest_calls_enabled: p.guest_calls_enabled === undefined ? DEFAULT_POLICIES.guest_calls_enabled : p.guest_calls_enabled === true,
      max_upload_mb: typeof p.max_upload_mb === "number" && Number.isFinite(p.max_upload_mb) ? Math.max(1, Math.min(200, p.max_upload_mb)) : DEFAULT_POLICIES.max_upload_mb,
      federation_policy: federation,
      media_retention_days: p.media_retention_days === null ? null : typeof p.media_retention_days === "number" && Number.isFinite(p.media_retention_days) ? Math.max(1, Math.min(3650, p.media_retention_days)) : DEFAULT_POLICIES.media_retention_days,
      max_users: p.max_users === null ? null : typeof p.max_users === "number" && Number.isFinite(p.max_users) ? Math.max(1, Math.min(1000000, p.max_users)) : DEFAULT_POLICIES.max_users,
    },
    branding,
    federation_rules: Array.isArray(source.federation_rules) ? source.federation_rules.filter((r): r is FederationRule => Boolean(r && typeof r === "object" && typeof (r as FederationRule).target === "string" && ["allow", "block"].includes((r as FederationRule).rule_type))) : [],
  };
}

export function applyPackPreset(id: string): Policies {
  const preset = PACK_PRESETS.find((item) => item.id === id) ?? PACK_PRESETS[0];
  return { ...preset.policies } as Policies;
}

export function policySummary(value: Partial<Policies>): string {
  const registration = value.registration_mode === "open" ? "Открытая регистрация" : value.registration_mode === "closed" ? "Регистрация закрыта" : "Регистрация по приглашениям";
  const federation = value.federation_policy === "open" ? "Открытая федерация" : value.federation_policy === "allowlist" ? "Федерация по списку" : value.federation_policy === "blocklist" ? "Федерация с блок-листом" : "Федерация отключена";
  return `${registration} · ${federation}`;
}
