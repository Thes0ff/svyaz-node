export function readerDesktop(native: boolean, platform: string) {
  return native && ["windows", "linux", "macos"].includes(platform);
}

export type InboxStatus = "new" | "resolved";

export function nextStatus(status: InboxStatus): InboxStatus {
  return status === "new" ? "resolved" : "new";
}
