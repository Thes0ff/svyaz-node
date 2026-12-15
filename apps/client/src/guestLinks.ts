export function guestLink(base: string, token: string) {
  return `${base.replace(/\/+$/, "")}/join/${encodeURIComponent(token)}`;
}

export function guestRoute({ origin, pathname }: Pick<Location, "origin" | "pathname">) {
  const match = /^(\/bridge\/svyaz1[a-z2-7]+)?\/join\/([A-Za-z0-9_-]+)\/?$/.exec(pathname);
  return match ? { base: origin + (match[1] ?? ""), token: match[2] } : null;
}
