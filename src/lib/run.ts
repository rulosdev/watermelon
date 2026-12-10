// Typing a command into an open terminal: the one path every "run in terminal" button
// takes (Snippets, the command palette). Asks for {{placeholders}}, confirms on
// production hosts and turns newlines into Enter presses.

import { api } from './api';
import { t } from './i18n.svelte';
import { store, tabTitle, type Tab } from './state.svelte';
import { placeholders, renderCommand } from '../sections/parts/HostsUtil';
import { UNSAFE } from '../sections/parts/SftpFiles';

/** A terminal tab whose session is still open. */
export function isLiveTerminal(t: Tab | null | undefined): t is Tab {
  return !!t && (t.kind === 'terminal' || t.kind === 'local') && !!t.sessionId && !t.exited;
}

/** What a typed or run command may carry: no character the UI can't show (the shared
 *  list, UNSAFE, from unsafe_chars.json) except tab and newline, and every line break as
 *  LF. ops.rs `runnable_command` does exactly the same for run-on-many, so the
 *  confirmation shows what runs. Snippets can come from imported files. */
export function stripControls(text: string): string {
  return text.replace(/\r\n?/g, '\n').replace(UNSAFE, (c) => (c === '\t' || c === '\n' ? c : ''));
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
    store.toast('info', t('app.run.closed'), t('app.run.closedBody'));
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
        title: t('app.run.valueFor', { name: `{{${n}}}` }),
        message: `${opts.title ? `${opts.title}\n` : ''}${missing.length > 1 ? `${t('app.run.step', { n: i + 1, total: missing.length })} ` : ''}${t('app.run.typedInto', { tab: tabTitle(tab) })}`,
        input: '',
        placeholder: n,
        confirm: i === missing.length - 1 ? t('common.actions.run') : t('common.actions.next'),
      });
      if (v === null) return false;
      vars[n] = v;
    }
    try {
      text = renderCommand(command, vars);
    } catch (e) {
      store.error(t('app.run.notRun'), e);
      return false;
    }
  }
  text = stripControls(text);
  if (!text.trim()) return false;
  const host = store.hostById(tab.hostId);
  if (host && store.envOf(host) === 'production') {
    const ok = await store.ask({
      title: t('app.run.prodTitle'),
      // the command is shown exactly as it will be typed: never through t(), which reads tags
      message: `${t('app.run.prodMessage', { tab: tabTitle(tab), host: host.label })}\n\n${text}`,
      confirm: t('app.run.sendIt'),
      danger: true,
    });
    if (ok === null) return false;
  }
  // the tab may have closed while a dialog was open
  const live = store.tabs.find((t) => t.id === tab.id);
  if (!isLiveTerminal(live)) {
    store.toast('info', t('app.run.closed'), t('app.run.nothingSent'));
    return false;
  }
  try {
    await api.terminalWrite(live.sessionId!, normalizeCommand(text));
    store.activate(live.id);
    return true;
  } catch (e) {
    store.error(t('app.run.sendFailed'), e);
    return false;
  }
}
