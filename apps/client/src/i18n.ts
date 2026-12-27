import { russian, english } from './catalog.ts';
export type Locale = 'ru' | 'en';
export type Language = Locale | 'auto';
export const ru = {
  ...russian,
  renamed: '{{actor}} изменил(а) название на «{{value}}»',
  joinedChannel: '{{actor}} принял(а) приглашение в канал',
  joinedGroup: '{{actor}} принял(а) приглашение в группу',
  removedMember: '{{actor}} исключил(а) {{value}}',
  promoted: '{{actor}} назначил(а) {{value}} администратором',
  demoted: '{{actor}} снял(а) права администратора с {{value}}',
  leftGroup: '{{actor}} вышел(ла) из группы',
  guest_forbidden: 'Недоступно для гостя', account_banned: 'Аккаунт заблокирован',
  group_call_unavailable: 'Групповые звонки недоступны в этом чате',
  group_calls_disabled: 'Групповые звонки отключены на сервере',
  group_call_forbidden: 'Нет доступа к этой группе',
  remote_node_unreachable: 'Удалённый узел недоступен',
  media_expired: 'Срок хранения файла на сервере истёк',
  invalid_bridge_settings: 'Проверьте настройки моста. Укажите внешний HTTPS-адрес VPS без пути.',
  allowed: 'разрешены', disabled: 'отключены',
  count: 'Количество: {{n}}', brand: 'Связь', today: 'Сегодня', yesterday: 'Вчера',
  bytes: 'Б КБ МБ ГБ', automatic: 'Авто', language: 'Язык',
  description: 'Связь — защищённый мессенджер. Переписка, файлы и звонки.',
};
type Key = keyof typeof ru;
export const en: Record<Key, string> = {
  ...english,
  renamed: '{{actor}} changed the group name to ‘{{value}}’',
  joinedChannel: '{{actor}} joined via an invitation to the channel',
  joinedGroup: '{{actor}} joined via an invitation to the group',
  removedMember: '{{actor}} removed {{value}} from the group',
  promoted: '{{actor}} made {{value}} an administrator',
  demoted: "{{actor}} removed {{value}}'s administrator role",
  leftGroup: '{{actor}} left the group',
  guest_forbidden: 'Unavailable to guests', account_banned: 'Account banned',
  group_call_unavailable: 'Group calls are unavailable in this chat',
  group_calls_disabled: 'Group calls are disabled on this server',
  group_call_forbidden: 'You do not have access to this group',
  remote_node_unreachable: 'Remote node unavailable',
  media_expired: 'File retention period expired on server',
  invalid_bridge_settings: 'Check the bridge settings. Enter the public VPS HTTPS address without a path.',
  allowed: 'allowed', disabled: 'disabled',
  count: 'Count: {{n}}', brand: 'Svyaz', today: 'Today', yesterday: 'Yesterday',
  bytes: 'B KB MB GB', automatic: 'Automatic', language: 'Language',
  description: 'Svyaz — secure messaging, file sharing and calls.',
};
const storageKey = 'svyaz-node-language';
const listeners = new Set<() => void>();
function readLanguage(): Language {
  try {
    const saved = localStorage.getItem(storageKey);
    if (saved === 'en' || saved === 'ru') return saved;
  } catch { /* private browsing */ }
  return 'auto';
}
export function resolveLanguage(choice: Language, system: string): Locale {
  return choice === 'auto' ? (/^ru/i.test(system) ? 'ru' : 'en') : choice;
}
let choice = readLanguage();
export const preference = () => choice;
export const locale = () => resolveLanguage(choice, globalThis.navigator?.language ?? 'en');
export const plural = (n: number) => new Intl.PluralRules(locale()).select(n);
const serverCodes = new Set<Key>(['guest_forbidden', 'account_banned', 'group_call_unavailable',
  'group_calls_disabled', 'group_call_forbidden', 'remote_node_unreachable', 'media_expired', 'invalid_bridge_settings']);
export function serverMessage(code: string, message: string): string {
  if (serverCodes.has(code as Key)) return t(code as Key);
  if (serverCodes.has(message as Key)) return t(message as Key);
  return message;
}
export function t(key: Key, args: Record<string, unknown> = {}): string {
  const text = (locale() === 'ru' ? ru : en)[key];
  return text.replace(/{{(\w+)}}/g, (_, name) => String(args[name]));
}
export function subscribeLanguage(listener: () => void) {
  listeners.add(listener);
  return () => { listeners.delete(listener); };
}
function refresh() {
  if (typeof document !== 'undefined' && document.documentElement) {
    document.documentElement.lang = locale();
    document.title = (document.title?.match(/^\(\d+\) /)?.[0] ?? '') + t('brand');
    document.querySelector?.('meta[name=description]')?.setAttribute('content', t('description'));
    document.querySelector?.('meta[name=apple-mobile-web-app-title]')?.setAttribute('content', t('brand'));
    document.querySelector?.('link[rel=manifest]')?.setAttribute('href', locale() === 'ru' ? '/manifest.ru.webmanifest' : '/manifest.webmanifest');
  }
  listeners.forEach(fn => fn());
}
export function setLanguage(next: Language) {
  choice = next;
  try { localStorage.setItem(storageKey, next); } catch { /* keep session choice */ }
  refresh();
}
if (typeof window !== 'undefined') {
  window.addEventListener?.('languagechange', () => { if (choice === 'auto') refresh(); });
  window.addEventListener?.('storage', e => {
    if (e.key === storageKey) { choice = readLanguage(); refresh(); }
  });
  refresh();
}
