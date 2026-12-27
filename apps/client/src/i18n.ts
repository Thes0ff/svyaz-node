import { russian, english } from './catalog.ts';
export type Locale = 'ru' | 'en';
export type Language = Locale | 'auto';
export const ru = {
  ...russian,
  allowed: 'разрешены', disabled: 'отключены',
  count: 'Количество: {{n}}', brand: 'Связь', today: 'Сегодня', yesterday: 'Вчера',
  bytes: 'Б КБ МБ ГБ', automatic: 'Авто', language: 'Язык',
  description: 'Связь — защищённый мессенджер. Переписка, файлы и звонки.',
};
type Key = keyof typeof ru;
export const en: Record<Key, string> = {
  ...english,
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
