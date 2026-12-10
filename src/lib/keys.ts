// Keyboard shortcuts: defaults, user overrides (settings.keybindings) and matching.

import { t } from './i18n.svelte';
import type { Settings } from './types';

export interface Action {
  id: string;
  label: string;
  group: string;
  default: string;
}

// label and group are getters: they follow the UI language.
export const ACTIONS: Action[] = [
  { id: 'palette', get label() { return t('shortcuts.actions.palette'); }, get group() { return t('shortcuts.groups.general'); }, default: 'Ctrl+K' },
  { id: 'paletteAlt', get label() { return t('shortcuts.actions.paletteAlt'); }, get group() { return t('shortcuts.groups.general'); }, default: 'Ctrl+Shift+P' },
  { id: 'shortcuts', get label() { return t('shortcuts.actions.shortcuts'); }, get group() { return t('shortcuts.groups.general'); }, default: 'Ctrl+/' },
  { id: 'settings', get label() { return t('shortcuts.actions.settings'); }, get group() { return t('shortcuts.groups.general'); }, default: 'Ctrl+,' },
  { id: 'lock', get label() { return t('shortcuts.actions.lock'); }, get group() { return t('shortcuts.groups.general'); }, default: 'Ctrl+Shift+L' },
  { id: 'newHost', get label() { return t('shortcuts.actions.newHost'); }, get group() { return t('shortcuts.groups.hosts'); }, default: 'Ctrl+N' },
  { id: 'hosts', get label() { return t('shortcuts.actions.hosts'); }, get group() { return t('shortcuts.groups.hosts'); }, default: 'Ctrl+Shift+H' },
  { id: 'newLocal', get label() { return t('shortcuts.actions.newLocal'); }, get group() { return t('shortcuts.groups.tabs'); }, default: 'Ctrl+Shift+T' },
  { id: 'closeTab', get label() { return t('shortcuts.actions.closeTab'); }, get group() { return t('shortcuts.groups.tabs'); }, default: 'Ctrl+Shift+W' },
  { id: 'nextTab', get label() { return t('shortcuts.actions.nextTab'); }, get group() { return t('shortcuts.groups.tabs'); }, default: 'Ctrl+Tab' },
  { id: 'prevTab', get label() { return t('shortcuts.actions.prevTab'); }, get group() { return t('shortcuts.groups.tabs'); }, default: 'Ctrl+Shift+Tab' },
  { id: 'reopenTab', get label() { return t('shortcuts.actions.reopenTab'); }, get group() { return t('shortcuts.groups.tabs'); }, default: 'Ctrl+Alt+T' },
  { id: 'toggleFiles', get label() { return t('shortcuts.actions.toggleFiles'); }, get group() { return t('shortcuts.groups.terminal'); }, default: 'Ctrl+Shift+F' },
  { id: 'findInTerminal', get label() { return t('shortcuts.actions.findInTerminal'); }, get group() { return t('shortcuts.groups.terminal'); }, default: 'Ctrl+Shift+G' },
  { id: 'historySearch', get label() { return t('shortcuts.actions.historySearch'); }, get group() { return t('shortcuts.groups.terminal'); }, default: 'Ctrl+Shift+R' },
  { id: 'splitTerminal', get label() { return t('shortcuts.actions.splitTerminal'); }, get group() { return t('shortcuts.groups.terminal'); }, default: 'Ctrl+Shift+D' },
  { id: 'copy', get label() { return t('shortcuts.actions.copy'); }, get group() { return t('shortcuts.groups.terminal'); }, default: 'Ctrl+Shift+C' },
  { id: 'paste', get label() { return t('shortcuts.actions.paste'); }, get group() { return t('shortcuts.groups.terminal'); }, default: 'Ctrl+Shift+V' },
  { id: 'zoomIn', get label() { return t('shortcuts.actions.zoomIn'); }, get group() { return t('shortcuts.groups.terminal'); }, default: 'Ctrl+=' },
  { id: 'zoomOut', get label() { return t('shortcuts.actions.zoomOut'); }, get group() { return t('shortcuts.groups.terminal'); }, default: 'Ctrl+-' },
  { id: 'zoomReset', get label() { return t('shortcuts.actions.zoomReset'); }, get group() { return t('shortcuts.groups.terminal'); }, default: 'Ctrl+0' },
  { id: 'openSftp', get label() { return t('shortcuts.actions.openSftp'); }, get group() { return t('shortcuts.groups.terminal'); }, default: 'Ctrl+Shift+O' },
  { id: 'broadcast', get label() { return t('shortcuts.actions.broadcast'); }, get group() { return t('shortcuts.groups.terminal'); }, default: 'Ctrl+Shift+B' },
  { id: 'transfers', get label() { return t('shortcuts.actions.transfers'); }, get group() { return t('shortcuts.groups.files'); }, default: 'Ctrl+Shift+J' },
];

export function binding(settings: Settings | null, id: string): string {
  return settings?.keybindings?.[id] || ACTIONS.find((a) => a.id === id)?.default || '';
}

const isMac = typeof navigator !== 'undefined' && /Mac/i.test(navigator.platform);

/** "Ctrl+Shift+K" from a keyboard event. On macOS Cmd counts as Ctrl. */
export function comboFromEvent(e: KeyboardEvent): string {
  const parts: string[] = [];
  if (e.ctrlKey || (isMac && e.metaKey)) parts.push('Ctrl');
  if (e.altKey) parts.push('Alt');
  if (e.shiftKey) parts.push('Shift');
  let k = e.key;
  if (k === ' ') k = 'Space';
  else if (k.length === 1) k = k.toUpperCase();
  if (['Control', 'Shift', 'Alt', 'Meta'].includes(k)) return parts.join('+');
  // keep punctuation stable regardless of Shift (e.g. Ctrl+Shift+? -> /)
  if (e.code === 'Slash') k = '/';
  if (e.code === 'Comma') k = ',';
  if (e.code === 'Equal') k = '=';
  if (e.code === 'Minus') k = '-';
  if (/^Digit\d$/.test(e.code)) k = e.code.slice(5);
  if (/^Key[A-Z]$/.test(e.code)) k = e.code.slice(3);
  parts.push(k);
  return parts.join('+');
}

export function matches(e: KeyboardEvent, combo: string): boolean {
  return !!combo && comboFromEvent(e).toLowerCase() === combo.toLowerCase();
}

export function actionFor(e: KeyboardEvent, settings: Settings | null): string | null {
  const c = comboFromEvent(e).toLowerCase();
  for (const a of ACTIONS) if (binding(settings, a.id).toLowerCase() === c) return a.id;
  return null;
}

/** Shortcut text for menus. */
export function pretty(combo: string): string {
  return isMac ? combo.replace(/Ctrl/g, '⌘').replace(/Shift/g, '⇧').replace(/Alt/g, '⌥').replace(/\+/g, '') : combo.replace(/\+/g, ' ');
}

/** Inside a terminal, plain Ctrl+letter belongs to the shell (Ctrl+K kills the line, Ctrl+N
 *  is "next" in readline, Ctrl+/ is undo…), and so does plain Alt+letter (word moves). The
 *  app only takes combos a shell never sees: Ctrl+Shift, Ctrl+Alt, function keys,
 *  Ctrl+Tab, Ctrl+digit and the zoom keys. */
export function terminalTakes(combo: string): boolean {
  if (!combo) return false;
  const parts = combo.split('+');
  const key = parts[parts.length - 1];
  if (parts.includes('Shift') && parts.length > 2) return true;
  if (parts.includes('Alt') && parts.includes('Ctrl')) return true;
  if (/^F\d{1,2}$/.test(key)) return true;
  return ['Tab', '=', '-', '0', ','].includes(key) || /^[1-9]$/.test(key);
}
