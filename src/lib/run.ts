// Typing a command into an open terminal: the one path every "run in terminal" button
// takes (Snippets, the command palette). Asks for {{placeholders}}, confirms on
// production hosts and turns newlines into Enter presses.

import { api } from './api';
import { store, type Tab } from './state.svelte';
import { placeholders, renderCommand } from '../sections/parts/HostsUtil';

/** A terminal tab whose session is still open. */
export function isLiveTerminal(t: Tab | null | undefined): t is Tab {
  return !!t && (t.kind === 'terminal' || t.kind === 'local') && !!t.sessionId && !t.exited;
}

/** Control characters (except tab and newlines) and bidi overrides are invisible in the
 *  UI and in the confirmation, yet the shell would get them: drop them. Snippets can come
 *  from imported files. */
export function stripControls(text: string): string {
  // eslint-disable-next-line no-control-regex
  return text.replace(/[\u0000-\u0008\u000b\u000c\u000e-\u001f\u007f-\u009f\u200b-\u200f\u202a-\u202e\u2066-\u2069\ufeff]/g, '');
}

/** Newlines become carriage returns (what Enter sends); trailing ones are dropped and a
 *  single Enter is added at the end. */
export function normalizeCommand(text: string): string {
  return stripControls(text).replace(/(\r\n|\r|\n)+$/, '').replace(/\r\n|\r|\n/g, '\r') + '\r';
}

/** Types `command` into the tab's terminal and switches to it. Placeholders without a
 *  value in `vars` are asked one by one. Returns false when cancelled or it failed. */
export async function runInTerminal(tab: Tab, command: string, opts: { vars?: Record<string, string>; title?: string } = {}): Promise<boolean> {
  if (!isLiveTerminal(tab)) {
    store.toast('info', 'That terminal is closed', 'Open a terminal tab, then run the command again.');
    return false;
  }
  let text = command;
  const names = placeholders(command);
  if (names.length) {
    const vars: Record<string, string> = { ...(opts.vars ?? {}) };
    const missing = names.filter((n) => !vars[n]);
    for (let i = 0; i < missing.length; i++) {
      const n = missing[i];
      const v = await store.ask({
        title: `Value for {{${n}}}`,
        message: `${opts.title ? `${opts.title}\n` : ''}${missing.length > 1 ? `${i + 1} of ${missing.length}. ` : ''}Typed into ${tab.title}.`,
        input: '',
        placeholder: n,
        confirm: i === missing.length - 1 ? 'Run' : 'Next',
      });
      if (v === null) return false;
      vars[n] = v;
    }
    try {
      text = renderCommand(command, vars);
    } catch (e) {
      store.error('Command not run', e);
      return false;
    }
  }
  text = stripControls(text);
  if (!text.trim()) return false;
  const host = store.hostById(tab.hostId);
  if (host && store.envOf(host) === 'production') {
    const ok = await store.ask({
      title: 'Run on production?',
      message: `This types the command into ${tab.title}, on ${host.label} (production):\n\n${text}`,
      confirm: 'Send it',
      danger: true,
    });
    if (ok === null) return false;
  }
  // the tab may have closed while a dialog was open
  const live = store.tabs.find((t) => t.id === tab.id);
  if (!isLiveTerminal(live)) {
    store.toast('info', 'That terminal is closed', 'Nothing was sent.');
    return false;
  }
  try {
    await api.terminalWrite(live.sessionId!, normalizeCommand(text));
    store.activate(live.id);
    return true;
  } catch (e) {
    store.error('Could not send to the terminal', e);
    return false;
  }
}
