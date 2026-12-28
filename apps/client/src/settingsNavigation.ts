import { t as tr, subscribeLanguage } from "./i18n.ts";
import type { IconName } from "./components/Icon";

function makecategories() { return {
  profile: [tr("SettingsScreen1245"), "user"],
  privacy: [tr("SettingsScreen1140"), "eye"],
  security: [tr("settingsNavigation1759"), "shield"],
  network: [tr("settingsNavigation1760"), "globe"],
  appearance: [tr("settingsNavigation1761"), "bell"],
  storage: [tr("settingsNavigation1762"), "folder"],
  calls: [tr("settingsNavigation1763"), "headphones"],
  home: [tr("settingsNavigation1764"), "cloud"],
  admin: [tr("settingsNavigation1765"), "settings"],
  about: [tr("settingsNavigation1766"), "info"],
} as const satisfies Record<string, readonly [string, IconName]>; }
export let categories = makecategories();
subscribeLanguage(() => { categories = makecategories(); });

export type Category = keyof typeof categories;
export type Destination = { category: Category; page?: string; pane?: string };
type Result = Destination & { title: string; icon: IconName; keywords?: string; windows?: boolean; native?: boolean; android?: boolean };

function makeparameters(): Result[] { return [
  { category: "profile", title: tr("settingsNavigation1767"), icon: "edit", keywords: tr("settingsNavigation1768") },
  { category: "profile", title: tr("SettingsScreen1251"), icon: "log-out", keywords: tr("settingsNavigation1769") },
  { category: "privacy", title: tr("settingsNavigation1770"), icon: "search", keywords: tr("settingsNavigation1771") },
  { category: "privacy", title: tr("SettingsScreen1077"), icon: "mail", keywords: tr("settingsNavigation1772") },
  { category: "privacy", title: tr("SettingsScreen1252"), icon: "check-check" },
  {
    category: "privacy",
    page: "blocked",
    title: tr("ChatInfoModal282"),
    icon: "ban",
    keywords: tr("settingsNavigation1773"),
  },
  { category: "security", page: "password", title: tr("settingsNavigation1774"), icon: "lock", keywords: tr("settingsNavigation1775") },
  {
    category: "security",
    page: "totp",
    title: tr("LoginScreen741"),
    icon: "shield",
    keywords: tr("settingsNavigation1776"),
  },
  {
    category: "security",
    page: "recovery",
    title: tr("ForgotPasswordModal483"),
    icon: "refresh",
    keywords: tr("settingsNavigation1777"),
  },
  {
    category: "security",
    page: "identity",
    title: tr("SecuritySettings989"),
    icon: "share",
    keywords: tr("settingsNavigation1778"),
  },
  {
    category: "security",
    page: "pin",
    title: tr("settingsNavigation1779"),
    icon: "lock",
    keywords: tr("settingsNavigation1780"),
  },
  {
    category: "security",
    page: "devices",
    title: tr("settingsNavigation1781"),
    icon: "users",
    keywords: tr("settingsNavigation1782"),
  },
  { category: "network", title: tr("TransportSettings1457"), icon: "globe", keywords: tr("settingsNavigation1783") },
  {
    category: "network",
    title: tr("settingsNavigation1784"),
    icon: "share",
    keywords: tr("settingsNavigation1785"),
  },
  {
    category: "network",
    page: "lan",
    title: tr("settingsNavigation1786"),
    icon: "cloud",
    keywords: tr("settingsNavigation1787"),
    native: true,
  },
  {
    category: "network",
    page: "server",
    title: tr("settingsNavigation1788"),
    icon: "info",
    keywords: tr("settingsNavigation1789"),
  },
  { category: "appearance", title: tr("SettingsScreen1257"), icon: "moon", keywords: tr("settingsNavigation1790") },
  { category: "appearance", title: tr("settingsNavigation1791"), icon: "bell", keywords: tr("settingsNavigation1792") },
  { category: "appearance", page: "unified-push", title: tr("UnifiedPushSettings1470"), icon: "bell", keywords: tr("settingsNavigation1793"), android: true },
  {
    category: "appearance",
    page: "window",
    title: tr("settingsNavigation1794"),
    icon: "settings",
    keywords: tr("settingsNavigation1795"),
    windows: true,
  },
  {
    category: "storage",
    title: tr("settingsNavigation1796"),
    icon: "download",
    keywords: tr("settingsNavigation1797"),
  },
  {
    category: "storage",
    page: "cleanup",
    title: tr("StorageSettings1424"),
    icon: "eraser",
    keywords: tr("settingsNavigation1798"),
  },
  { category: "calls", title: tr("PermissionPanel893"), icon: "mic", keywords: tr("settingsNavigation1799") },
  {
    category: "calls",
    title: tr("settingsNavigation1800"),
    icon: "headphones",
    keywords: tr("settingsNavigation1801"),
  },
  {
    category: "home",
    title: tr("settingsNavigation1802"),
    icon: "cloud",
    keywords: tr("settingsNavigation1803"),
  },
  {
    category: "home",
    page: "internet",
    title: tr("LocalServerPanel681"),
    icon: "globe",
    keywords: tr("settingsNavigation1804"),
  },
  {
    category: "admin",
    page: "branding",
    title: tr("settingsNavigation1805"),
    icon: "image",
    keywords: tr("settingsNavigation1806"),
  },
  {
    category: "admin",
    page: "documents",
    title: tr("settingsNavigation1807"),
    icon: "file",
    keywords: tr("settingsNavigation1808"),
  },
  {
    category: "admin",
    page: "access",
    pane: "invites",
    title: tr("SettingsScreen1159"),
    icon: "user-plus",
    keywords: tr("settingsNavigation1809"),
  },
  {
    category: "admin",
    page: "access",
    pane: "users",
    title: tr("settingsNavigation1810"),
    icon: "users",
    keywords: tr("settingsNavigation1811"),
  },
  {
    category: "admin",
    page: "access",
    title: tr("settingsNavigation1812"),
    icon: "user-plus",
    keywords: tr("settingsNavigation1813"),
  },
  { category: "admin", page: "media", pane: "bridge", title: tr("SettingsScreen1161"), icon: "cloud" },
  { category: "admin", page: "media", pane: "connect", title: tr("SettingsScreen1162"), icon: "globe" },
  {
    category: "admin",
    page: "media",
    title: tr("settingsNavigation1814"),
    icon: "cloud",
    keywords: tr("settingsNavigation1815"),
  },
  { category: "admin", page: "audit", pane: "journal", title: tr("settingsNavigation1816"), icon: "clock" },
  { category: "admin", page: "audit", pane: "feedback", title: tr("SupportSettings1443"), icon: "comment" },
  { category: "admin", page: "audit", title: tr("settingsNavigation1817"), icon: "clock" },
  { category: "about", title: tr("settingsNavigation1818"), icon: "refresh", keywords: tr("settingsNavigation1819") },
  { category: "about", page: "logs", title: tr("SupportSettings1435"), icon: "file", keywords: tr("settingsNavigation1820") },
  { category: "about", page: "developerInbox", title: tr("inboxTitle"), icon: "comment", native: true },
  {
    category: "about",
    page: "feedback",
    title: tr("FeedbackModal471"),
    icon: "comment",
    keywords: tr("settingsNavigation1821"),
  },
  {
    category: "about",
    page: "perks",
    title: tr("settingsNavigation1822"),
    icon: "heart",
    keywords: tr("settingsNavigation1823"),
  },
]; }
export let parameters: Result[] = makeparameters();
subscribeLanguage(() => { parameters = makeparameters(); });

const normalize = (text: string) => text.trim().toLowerCase().replace(/ё/g, letter => letter.normalize('NFD')[0]);

export function settingsResults(query: string, desktop: boolean, admin: boolean, windows = false, native = desktop, android = false, reader = false): Result[] {
  const visible = (category: Category) => (category !== "home" || desktop) && (category !== "admin" || admin);
  const sections = (Object.keys(categories) as Category[]).filter(visible).map((category) => {
    const [title, icon] = categories[category];
    return { category, title, icon };
  });
  const text = normalize(query);
  if (!text) return sections;
  const words = text.split(/\s+/);
  return [
    ...sections.filter((item) => normalize(item.title).includes(text)),
    ...parameters.filter(
      (item) =>
        visible(item.category) &&
        (item.page !== "developerInbox" || (reader && !android)) &&
        (!item.windows || windows) &&
        (!item.native || native) &&
        (!item.android || android) &&
        words.every((word) => normalize(`${item.title} ${item.keywords ?? ""}`).includes(word)),
    ),
  ];
}
