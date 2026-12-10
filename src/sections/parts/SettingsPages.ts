// The Settings pages, shared with the command palette so both search the same words.

import { t } from '../../lib/i18n.svelte';
import en from '../../locales/en/settings.json';
import es from '../../locales/es/settings.json';

export type SettingsPageId = 'general' | 'appearance' | 'terminal' | 'keyboard' | 'security' | 'transfers' | 'notifications' | 'data' | 'about';

/** Search words in both languages, whatever the UI is in, also without accents
 *  (so "boveda" finds "bóveda"). */
function keywords(id: SettingsPageId): string {
  const words = `${en.pages[id].label} ${en.pages[id].keywords} ${es.pages[id].label} ${es.pages[id].keywords}`;
  return `${words} ${words.normalize('NFD').replace(/\p{M}/gu, '')}`;
}

/** label and sub follow the UI language (getters). */
function page(id: SettingsPageId, icon: string): { id: SettingsPageId; label: string; icon: string; sub: string; keywords: string } {
  return {
    id,
    icon,
    get label() {
      return t(`settings.pages.${id}.label`);
    },
    get sub() {
      return t(`settings.pages.${id}.sub`);
    },
    get keywords() {
      return keywords(id);
    },
  };
}

export const SETTINGS_PAGES: { id: SettingsPageId; label: string; icon: string; sub: string; keywords: string }[] = [
  page('general', 'gear'),
  page('appearance', 'palette'),
  page('terminal', 'term'),
  page('keyboard', 'keyboard'),
  page('security', 'shield'),
  page('transfers', 'swap'),
  page('notifications', 'bell'),
  page('data', 'archive'),
  page('about', 'info'),
];
