// Translations. Every user-visible string lives in src/locales/<lang>/<area>.json and is
// read with t('<area>.<key>', params). The active language is reactive: markup and
// $derived values that call t() update the moment it changes, without a reload.
//
// Messages:
//   "save": "Save"                                  plain text
//   "saved": "Saved {name}"                         {name} is replaced by params.name
//   "tabs": { "one": "{count} tab", "other": "{count} tabs" }
//                                                   plural: picked by params.count with
//                                                   Intl.PluralRules (zero/one/two/few/many/other)
//   "hint": "Press <kbd>Enter</kbd> to <b>open</b>" inline tags (b, strong, em, code, kbd)
//                                                   only for tParts() / <Trans>; t() strips them
//
// Numbers in params are formatted for the language ({count} → "1.234" in Spanish).
// A key missing in a language falls back to English, then to the key itself.

type Plural = Partial<Record<Intl.LDMLPluralRule, string>> & { other: string };
type Message = string | Plural;
interface Catalog {
  [key: string]: Message | Catalog;
}

export type Locale = 'en' | 'es';
export type LanguageSetting = 'system' | Locale;
export const LOCALES: readonly Locale[] = ['en', 'es'];
/** Each language by its own name, for the picker. */
export const LOCALE_NAMES: Record<Locale, string> = { en: 'English', es: 'Español' };
const FALLBACK: Locale = 'en';

// src/locales/<lang>/<area>.json → catalogs[lang][area]
const files = import.meta.glob<Catalog>('../locales/*/*.json', { eager: true, import: 'default' });
const catalogs: Record<string, Catalog> = {};
for (const [path, data] of Object.entries(files)) {
  const m = /\/locales\/([^/]+)\/([^/]+)\.json$/.exec(path);
  if (!m) continue;
  (catalogs[m[1]] ??= {})[m[2]] = data;
}

/** The OS (or browser) language, when it is one we have; English otherwise. */
export function systemLocale(): Locale {
  const langs = typeof navigator === 'undefined' ? [] : navigator.languages?.length ? navigator.languages : [navigator.language];
  for (const l of langs) {
    const base = (l ?? '').toLowerCase().split(/[-_]/)[0];
    if ((LOCALES as readonly string[]).includes(base)) return base as Locale;
  }
  return FALLBACK;
}

export function isLanguageSetting(v: unknown): v is LanguageSetting {
  return v === 'system' || (LOCALES as readonly unknown[]).includes(v);
}

class I18n {
  /** What Settings → General says: a language, or "system". */
  setting = $state<LanguageSetting>('system');
  /** The OS language, followed while the setting is "system". */
  system = $state<Locale>(systemLocale());
  /** The language the UI is in now. */
  locale = $derived<Locale>(this.setting === 'system' ? this.system : this.setting);
}

export const i18n = new I18n();

if (typeof window !== 'undefined') {
  window.addEventListener('languagechange', () => (i18n.system = systemLocale()));
}

/** Follows the language setting (from the settings file, or the prompt window's URL). */
export function setLanguage(setting: unknown): void {
  i18n.setting = isLanguageSetting(setting) ? setting : 'system';
  if (typeof document !== 'undefined') document.documentElement.lang = i18n.locale;
}

// ------------------------------------------------------------------ lookup

function lookup(locale: string, key: string): Message | undefined {
  let node: Message | Catalog | undefined = catalogs[locale];
  for (const part of key.split('.')) {
    if (!node || typeof node !== 'object') return undefined;
    node = (node as Catalog)[part];
  }
  if (typeof node === 'string') return node;
  if (node && typeof node === 'object' && typeof (node as Plural).other === 'string') return node as Plural;
  return undefined;
}

/** True when the key has a message (in any language). */
export function has(key: string): boolean {
  return lookup(i18n.locale, key) !== undefined || lookup(FALLBACK, key) !== undefined;
}

const warned = new Set<string>();
const pluralRules = new Map<string, Intl.PluralRules>();
const numberFormats = new Map<string, Intl.NumberFormat>();

function plural(locale: string, n: number): Intl.LDMLPluralRule {
  let r = pluralRules.get(locale);
  if (!r) pluralRules.set(locale, (r = new Intl.PluralRules(locale)));
  return r.select(n);
}

export type Params = Record<string, string | number | null | undefined>;

/** The message for the current language (English when it has none), its plural form
 *  picked by `count`. Params are not filled in yet. */
function message(key: string, count: unknown): string {
  const locale = i18n.locale;
  let msg = lookup(locale, key);
  let lang: string = locale;
  if (msg === undefined) {
    msg = lookup(FALLBACK, key);
    lang = FALLBACK;
    if (import.meta.env.DEV && !warned.has(`${locale}:${key}`)) {
      warned.add(`${locale}:${key}`);
      console.warn(msg === undefined ? `[i18n] missing key: ${key}` : `[i18n] no ${locale} text for ${key}`);
    }
  }
  if (msg === undefined) return key;
  if (typeof msg === 'string') return msg;
  return msg[plural(lang, Number(count ?? 0))] ?? msg.other;
}

/** Puts the params into a message: numbers formatted for the language, the rest as text. */
function fill(text: string, params?: Params): string {
  if (!params) return text;
  return text.replace(/\{(\w+)\}/g, (all, name: string) => {
    const v = params[name];
    if (v === undefined || v === null) return all;
    return typeof v === 'number' ? fmtNumber(v) : v;
  });
}

const TAG = /<(b|strong|em|code|kbd)>([\s\S]*?)<\/\1>/g;

/** The translated text. Inline tags in the message are dropped (their text stays).
 *  Tags are dropped before params go in, so a param (a file name like `a<b>x</b>`) is
 *  always shown exactly as it is. */
export function t(key: string, params?: Params): string {
  return fill(message(key, params?.count).replace(TAG, '$2'), params);
}

export type Tag = 'b' | 'strong' | 'em' | 'code' | 'kbd';
export interface Part {
  text: string;
  tag?: Tag;
}

/** The translated text in pieces, for messages with inline tags (<Trans> renders them).
 *  Tags come only from the translation files; params are always plain text. */
export function tParts(key: string, params?: Params): Part[] {
  // Tags are read before params go in, so a param can never become a tag.
  const raw = message(key, params?.count);
  const parts: Part[] = [];
  let last = 0;
  for (const m of raw.matchAll(TAG)) {
    if (m.index > last) parts.push({ text: raw.slice(last, m.index) });
    parts.push({ text: m[2], tag: m[1] as Tag });
    last = m.index + m[0].length;
  }
  if (last < raw.length) parts.push({ text: raw.slice(last) });
  return parts.map((p) => ({ ...p, text: fill(p.text, params) }));
}

/** A piece of text the core wrote, with the key it may be translated by (see
 *  crates/wm-core/src/texts.rs). In English the core's own text is shown; in another
 *  language the translation when there is one, else the core's text. */
export interface CoreTr {
  key: string;
  args?: Record<string, string>;
}

export function coreText(english: string, tr: CoreTr | null | undefined): string {
  if (!tr || !english || i18n.locale === FALLBACK) return english;
  if (lookup(i18n.locale, tr.key) === undefined) return english;
  return t(tr.key, tr.args);
}

// ------------------------------------------------------------------ formatting

export function fmtNumber(n: number, opts?: Intl.NumberFormatOptions): string {
  const locale = i18n.locale;
  if (!opts) {
    let f = numberFormats.get(locale);
    if (!f) numberFormats.set(locale, (f = new Intl.NumberFormat(locale)));
    return f.format(n);
  }
  return new Intl.NumberFormat(locale, opts).format(n);
}

/** A date and time (ms since the epoch), e.g. "10 dic 2026, 14:05". */
export function fmtDateTime(ms: number, opts: Intl.DateTimeFormatOptions = { dateStyle: 'medium', timeStyle: 'short' }): string {
  return new Date(ms).toLocaleString(i18n.locale, opts);
}

/** A day (ms since the epoch), e.g. "10 dic 2026". */
export function fmtDay(ms: number, opts: Intl.DateTimeFormatOptions = { year: 'numeric', month: 'short', day: 'numeric' }): string {
  return new Date(ms).toLocaleDateString(i18n.locale, opts);
}

/** A time of day (ms since the epoch), e.g. "14:05". */
export function fmtTime(ms: number, opts: Intl.DateTimeFormatOptions = { hour: '2-digit', minute: '2-digit' }): string {
  return new Date(ms).toLocaleTimeString(i18n.locale, opts);
}

/** "a, b and c" / "a, b y c". */
export function fmtList(items: string[], type: 'conjunction' | 'disjunction' = 'conjunction'): string {
  return new Intl.ListFormat(i18n.locale, { style: 'long', type }).format(items);
}

/** "5 minutes ago" / "hace 5 minutos", "in 2 days" / "dentro de 2 días". */
export function fmtRelative(value: number, unit: Intl.RelativeTimeFormatUnit, numeric: 'always' | 'auto' = 'auto'): string {
  return new Intl.RelativeTimeFormat(i18n.locale, { numeric }).format(value, unit);
}

/** Sorts names for the language (accents, case, numbers in order). */
export function compareText(a: string, b: string): number {
  return a.localeCompare(b, i18n.locale, { numeric: true, sensitivity: 'base' });
}
