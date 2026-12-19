import { useCallback, useSyncExternalStore } from "react";
import { activePerk, watchExpiry } from "../perks";
import type { Perk } from "../types";

export function usePerk(user?: Perk | null) {
  const end = activePerk(user) && user?.perk_expires_at;
  const subscribe = useCallback((notify: () => void) =>
    end == null ? () => {} : watchExpiry(end, notify), [end]);
  const snapshot = () => activePerk(user);
  return useSyncExternalStore(subscribe, snapshot, snapshot);
}

export default function PerkBadge({ user }: { user?: Perk | null }) {
  const level = usePerk(user);
  return level && <span className="perk-badge" data-perk={level.tier} role="img"
    aria-label={level.label} title={level.label}>{level.mark}</span>;
}
