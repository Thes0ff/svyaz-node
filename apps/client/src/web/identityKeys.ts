import { t as tr } from "../i18n.ts";
type Pair = { secret_b64: string; public_b64: string };

export async function loadPair(
  secret: string | null,
  cached: string | null,
  derive: (secret: string) => Promise<string>,
  generate: () => Promise<Pair>,
): Promise<Pair> {
  if (secret === null && cached === null) return generate();
  if (!secret?.trim()) throw new Error(tr("identityKeys1961"));
  return { secret_b64: secret, public_b64: await derive(secret) };
}

export function checkSnapshotRoot(bound: string | null | undefined, local: string): void {
  if (bound?.trim() && bound.trim() !== local) {
    throw new Error(tr("identityKeys1962"));
  }
}
