import type { FeedbackKind } from "./types";

export interface FeedbackStatus { configured: boolean; enabled: boolean }

export function developerPolicyEnabled(policies: unknown): boolean {
  if (!policies || typeof policies !== "object" || Array.isArray(policies)) throw new Error("feedback_network");
  if (!("developer_feedback_enabled" in policies)) return true;
  if (typeof policies.developer_feedback_enabled !== "boolean") throw new Error("feedback_network");
  return policies.developer_feedback_enabled;
}

export function feedbackRoute(kind: FeedbackKind, status: FeedbackStatus | null) {
  if (kind === "complaint") return "node";
  if (!status) return "pending";
  if (!status.configured) return "unconfigured";
  return status.enabled ? "developer" : "disabled";
}

interface Recipient { origin: string; kid: string; publicKey: string }

export function validateDeveloperConfig(url?: string, kid?: string, publicKey?: string, enabled?: string): Recipient | null {
  if (enabled === "false" || !url || !kid || !publicKey || !/^[A-Za-z0-9._-]{1,64}$/.test(kid)) return null;
  try {
    if (!/^https?:\/\/[^\s/@?#\\]+\/?$/i.test(url)) return null;
    const { origin, protocol, hostname } = new URL(url);
    const local = hostname === "localhost" || hostname === "[::1]" || /^127\.\d+\.\d+\.\d+$/.test(hostname);
    if (protocol !== "https:" && !local) return null;
    const bytes = atob(publicKey);
    if (bytes.length !== 32 || btoa(bytes) !== publicKey || !/[^\0]/.test(bytes)) return null;
    return { origin, kid, publicKey };
  } catch {
    return null;
  }
}

export const developerRecipient = validateDeveloperConfig(
  import.meta.env?.VITE_DEVELOPER_FEEDBACK_URL,
  import.meta.env?.VITE_DEVELOPER_FEEDBACK_KEY_ID,
  import.meta.env?.VITE_DEVELOPER_FEEDBACK_PUBLIC_KEY_B64,
  import.meta.env?.VITE_DEVELOPER_FEEDBACK_ENABLED,
);

// Never use the active node's authenticated API client for this request.
export async function postDeveloperEnvelope(recipient: Recipient, envelope: string): Promise<void> {
  const controller = new AbortController();
  const timer = setTimeout(() => controller.abort(), 20_000);
  let response: Response;
  try {
    response = await fetch(`${recipient.origin}/api/developer-feedback`, {
      method: "POST", headers: { "Content-Type": "application/json" }, body: envelope,
      credentials: "omit", redirect: "error", referrerPolicy: "no-referrer", signal: controller.signal,
    });
  } catch {
    throw new Error("feedback_network");
  } finally {
    clearTimeout(timer);
  }
  switch (response.status) {
    case 201: return;
    case 429: throw new Error("feedback_rate_limited");
    case 413: throw new Error("feedback_too_large");
    case 404:
    case 503: throw new Error("feedback_unavailable");
    default: throw new Error("feedback_network");
  }
}
