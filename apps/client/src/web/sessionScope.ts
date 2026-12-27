import { t as tr } from "../i18n.ts";
export function apiBase(page: Window, bridge: string, development: boolean): string {
  const { origin, search } = page.location;
  if (bridge || !development) return origin + bridge;
  const key = "svyaz-node-dev-server";
  const query = new URLSearchParams(search).get("server");
  const override = (query ?? page.localStorage.getItem(key) ?? "").trim().replace(/\/+$/, "");
  if (query) page.localStorage.setItem(key, query);
  return override || origin;
}

export function historyName(url: string, key: string, userId: string): string {
  if (!url || !key || !userId) throw new Error(tr("sessionScope1973"));
  return "svyaz-node-history:" + JSON.stringify([url, key, userId]);
}

type Session = { url: string; key: string; userId: string; token: string };

export function readSession(raw: string | null, url: string, key: string): Session | null {
  if (!raw || !url || !key) return null;
  try {
    const saved: Session = JSON.parse(raw);
    return saved.url === url && saved.key === key && typeof saved.token === "string" &&
      saved.token && typeof saved.userId === "string" && saved.userId ? saved : null;
  } catch {
    return null;
  }
}
