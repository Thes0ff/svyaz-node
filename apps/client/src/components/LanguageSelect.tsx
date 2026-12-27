import { useSyncExternalStore } from 'react';
import { preference, setLanguage, subscribeLanguage, t, type Language } from '../i18n.ts';

export default function LanguageSelect() {
  const choice = useSyncExternalStore(subscribeLanguage, preference, preference);
  return <select aria-label={t('language')} value={choice} style={{width: 'auto', maxWidth: '10em'}}
    onChange={event => setLanguage(event.target.value as Language)}>
    <option value="auto">{t('automatic')}</option>
    <option value="en">English</option>
    <option value="ru">Русский</option>
  </select>;
}
