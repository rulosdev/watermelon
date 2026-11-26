// Keyboard shortcuts: defaults, user overrides (settings.keybindings) and matching.

import type { Settings } from './types';

export interface Action {
  id: string;
  label: string;
  group: string;
  default: string;
}

export const ACTIONS: Action[] = [
  { id: 'palette', label: 'Command palette', group: 'General', default: 'Ctrl+K' },
  { id: 'paletteAlt', label: 'Command palette (also inside a terminal)', group: 'General', default: 'Ctrl+Shift+P' },
  { id: 'shortcuts', label: 'Keyboard shortcuts', group: 'General', default: 'Ctrl+/' },
  { id: 'settings', label: 'Settings', group: 'General', default: 'Ctrl+,' },
  { id: 'lock', label: 'Lock Watermelon', group: 'General', default: 'Ctrl+Shift+L' },
  { id: 'newHost', label: 'New host', group: 'Hosts', default: 'Ctrl+N' },
  { id: 'hosts', label: 'Open hosts', group: 'Hosts', default: 'Ctrl+Shift+H' },
  { id: 'newLocal', label: 'New local terminal', group: 'Tabs', default: 'Ctrl+Shift+T' },
  { id: 'closeTab', label: 'Close tab', group: 'Tabs', default: 'Ctrl+Shift+W' },
  { id: 'nextTab', label: 'Next tab', group: 'Tabs', default: 'Ctrl+Tab' },
  { id: 'prevTab', label: 'Previous tab', group: 'Tabs', default: 'Ctrl+Shift+Tab' },
  { id: 'reopenTab', label: 'Reopen closed tab', group: 'Tabs', default: 'Ctrl+Alt+T' },
  { id: 'toggleFiles', label: 'Files beside the terminal', group: 'Terminal', default: 'Ctrl+Shift+F' },
  { id: 'findInTerminal', label: 'Find in terminal', group: 'Terminal', default: 'Ctrl+Shift+G' },
  { id: 'historySearch', label: 'Search command history', group: 'Terminal', default: 'Ctrl+Shift+R' },
  { id: 'splitTerminal', label: 'Split the terminal', group: 'Terminal', default: 'Ctrl+Shift+D' },
  { id: 'copy', label: 'Copy selection', group: 'Terminal', default: 'Ctrl+Shift+C' },
  { id: 'paste', label: 'Paste', group: 'Terminal', default: 'Ctrl+Shift+V' },
  { id: 'zoomIn', label: 'Larger text', group: 'Terminal', default: 'Ctrl+=' },
  { id: 'zoomOut', label: 'Smaller text', group: 'Terminal', default: 'Ctrl+-' },
  { id: 'zoomReset', label: 'Reset text size', group: 'Terminal', default: 'Ctrl+0' },
  { id: 'openSftp', label: 'Full SFTP tab in the current folder', group: 'Terminal', default: 'Ctrl+Shift+O' },
  { id: 'broadcast', label: 'Broadcast to the hosts in this folder', group: 'Terminal', default: 'Ctrl+Shift+B' },
  { id: 'transfers', label: 'Transfers', group: 'Files', default: 'Ctrl+Shift+J' },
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
