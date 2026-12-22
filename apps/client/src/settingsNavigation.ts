import type { IconName } from "./components/Icon";

export const categories = {
  profile: ["Профиль", "user"],
  privacy: ["Приватность", "eye"],
  security: ["Безопасность", "shield"],
  network: ["Сеть и офлайн", "globe"],
  appearance: ["Уведомления и оформление", "bell"],
  storage: ["Хранилище и кэш", "folder"],
  calls: ["Звонки и звук", "headphones"],
  home: ["Домашний узел", "cloud"],
  admin: ["Администрирование узла", "settings"],
  about: ["О приложении и поддержка", "info"],
} as const satisfies Record<string, readonly [string, IconName]>;

export type Category = keyof typeof categories;
export type Destination = { category: Category; page?: string; pane?: string };
type Result = Destination & { title: string; icon: IconName; keywords?: string; windows?: boolean; native?: boolean; android?: boolean };

export const parameters: Result[] = [
  { category: "profile", title: "Имя и о себе", icon: "edit", keywords: "аватар фото загрузить удалить" },
  { category: "profile", title: "Выйти из аккаунта", icon: "log-out", keywords: "выход" },
  { category: "privacy", title: "Поиск на других узлах", icon: "search", keywords: "справочник найти" },
  { category: "privacy", title: "Кто может писать первым", icon: "mail", keywords: "контакты запросы" },
  { category: "privacy", title: "Отчёты о прочтении", icon: "check-check" },
  {
    category: "privacy",
    page: "blocked",
    title: "Чёрный список",
    icon: "ban",
    keywords: "разблокировать блокировка",
  },
  { category: "security", page: "password", title: "Смена пароля", icon: "lock", keywords: "пароль" },
  {
    category: "security",
    page: "totp",
    title: "Двухфакторная защита",
    icon: "shield",
    keywords: "2fa totp резервные коды",
  },
  {
    category: "security",
    page: "recovery",
    title: "Восстановление доступа",
    icon: "refresh",
    keywords: "ключ максимальная приватность",
  },
  {
    category: "security",
    page: "identity",
    title: "Переносимая личность и переезд",
    icon: "share",
    keywords: "снимок экспорт импорт миграция",
  },
  {
    category: "security",
    page: "pin",
    title: "ПИН-код приложения",
    icon: "lock",
    keywords: "pin блокировка",
  },
  {
    category: "security",
    page: "devices",
    title: "Активные устройства",
    icon: "users",
    keywords: "сессии завершить",
  },
  { category: "network", title: "Транспорт", icon: "globe", keywords: "quic https авто" },
  {
    category: "network",
    title: "Офлайн по Bluetooth (BLE)",
    icon: "share",
    keywords: "блютуз",
  },
  {
    category: "network",
    page: "lan",
    title: "Домашний резерв по Wi-Fi (LAN/mDNS)",
    icon: "cloud",
    keywords: "локальная сеть привязка QR",
    native: true,
  },
  {
    category: "network",
    page: "server",
    title: "О сервере",
    icon: "info",
    keywords: "отпечаток ключа сменить узел правовые ссылки",
  },
  { category: "appearance", title: "Тема оформления", icon: "moon", keywords: "светлая тёмная" },
  { category: "appearance", title: "Звук и текст уведомлений", icon: "bell", keywords: "тест" },
  { category: "appearance", page: "unified-push", title: "Фоновые уведомления (UnifiedPush)", icon: "bell", keywords: "unifiedpush пуш push ntfy фон", android: true },
  {
    category: "appearance",
    page: "window",
    title: "Окно и запуск",
    icon: "settings",
    keywords: "холодный трей автозапуск windows всплывающие",
    windows: true,
  },
  {
    category: "storage",
    title: "Объём кэша и автозагрузка",
    icon: "download",
    keywords: "лимит максимум медиа",
  },
  {
    category: "storage",
    page: "cleanup",
    title: "Выборочная очистка",
    icon: "eraser",
    keywords: "удалить защищённые файлы очистить кэш",
  },
  { category: "calls", title: "Разрешения", icon: "mic", keywords: "микрофон камера уведомления" },
  {
    category: "calls",
    title: "Устройства звука",
    icon: "headphones",
    keywords: "микрофон динамик аудио шумоподавление эхо",
  },
  {
    category: "home",
    title: "Запуск узла",
    icon: "cloud",
    keywords: "порт upnp автозапуск каталог данных журнал остановить",
  },
  {
    category: "home",
    page: "internet",
    title: "Доступ из интернета",
    icon: "globe",
    keywords: "публичный адрес",
  },
  {
    category: "admin",
    page: "branding",
    title: "Оформление",
    icon: "image",
    keywords: "пресеты логотип брендинг",
  },
  {
    category: "admin",
    page: "documents",
    title: "Документы",
    icon: "file",
    keywords: "tos согласие условия использования политика конфиденциальности",
  },
  {
    category: "admin",
    page: "access",
    pane: "invites",
    title: "Приглашения",
    icon: "user-plus",
    keywords: "приглашение ссылка",
  },
  {
    category: "admin",
    page: "access",
    pane: "users",
    title: "Зарегистрированные пользователи",
    icon: "users",
    keywords: "участники бан",
  },
  {
    category: "admin",
    page: "access",
    title: "Доступ и приглашения",
    icon: "user-plus",
    keywords: "регистрация публичный узел федерация allowlist гости гостевые звонки официальные новости",
  },
  { category: "admin", page: "media", pane: "bridge", title: "Узел-мост", icon: "cloud" },
  { category: "admin", page: "media", pane: "connect", title: "Подключение к мосту", icon: "globe" },
  {
    category: "admin",
    page: "media",
    title: "Хранилище и мост",
    icon: "cloud",
    keywords: "политика хранения медиа загрузка",
  },
  { category: "admin", page: "audit", pane: "journal", title: "Журнал аудита", icon: "clock" },
  { category: "admin", page: "audit", pane: "feedback", title: "Обращения пользователей", icon: "comment" },
  { category: "admin", page: "audit", title: "Обновления и аудит", icon: "clock" },
  { category: "about", title: "Версия и обновления клиента", icon: "refresh", keywords: "источник релизов" },
  { category: "about", page: "logs", title: "Диагностика и логи", icon: "file", keywords: "журнал" },
  {
    category: "about",
    page: "feedback",
    title: "Жалобы и предложения",
    icon: "comment",
    keywords: "жалоба обратная связь",
  },
  {
    category: "about",
    page: "perks",
    title: "Значок поддержки и благодарности",
    icon: "heart",
    keywords: "токен boosty бусти",
  },
];

const normalize = (text: string) => text.trim().toLowerCase().replaceAll("ё", "е");

export function settingsResults(query: string, desktop: boolean, admin: boolean, windows = false, native = desktop, android = false): Result[] {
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
        (!item.windows || windows) &&
        (!item.native || native) &&
        (!item.android || android) &&
        words.every((word) => normalize(`${item.title} ${item.keywords ?? ""}`).includes(word)),
    ),
  ];
}
