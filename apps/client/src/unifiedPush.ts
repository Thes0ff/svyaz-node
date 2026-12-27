import { t as tr } from "./i18n.ts";
export interface UnifiedPushStatus {
  state: "disabled" | "missing" | "connected" | "pending" | "error";
  distributor: string;
  distributors: { id: string; name: string }[];
}

export function unifiedPushLabel(status: UnifiedPushStatus | null): string {
  if (!status) return tr("PinLockOverlay909");
  switch (status.state) {
    case "disabled": return tr("unifiedPush1854");
    case "missing": return tr("unifiedPush1855");
    case "connected": return tr("unifiedPush1856", { v0: status.distributor || tr('UnifiedPushSettings1472').toLowerCase() });
    case "pending": return tr("BridgeSettings141");
    case "error": return tr("unifiedPush1857");
  }
}
