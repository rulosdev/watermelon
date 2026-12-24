// Profile actions shared by the lock screen and Settings, and the question before quitting.
// Switching restarts Watermelon into the other profile (see profile_switch), so each one
// confirms what will close.

import { api, errorMessage } from './api';
import { fmtList, t } from './i18n.svelte';
import { clearProfileStorage, store } from './state.svelte';
import type { ProfileInfo } from './types';

/** These run from the lock screen too, where ordinary toasts wait for the unlock. */
function fail(title: string, e: unknown): void {
  if (store.unlocked) store.error(title, e);
  else store.toastNow('error', title, errorMessage(e));
}

/** The tunnels and transfers that end with the app, counted ("2 tunnels"). A paused
 *  transfer counts: it can't go on after a restart. */
function liveWork(): string[] {
  const tunnels = Object.values(store.tunnelStatus).filter((t) => t.status === 'running').length;
  const transfers = store.transfers.filter((t) => t.state === 'running' || t.state === 'queued' || t.state === 'paused').length;
  return [
    tunnels && t('app.profiles.tunnels', { count: tunnels }),
    transfers && t('app.profiles.transfers', { count: transfers }),
  ].filter((x): x is string => !!x);
}

/** What a restart would interrupt, for the confirmation text (switching profiles,
 *  installing an update). */
export function openWork(): string {
  const terminals = store.tabs.filter((t) => t.kind === 'terminal' || t.kind === 'local' || t.kind === 'grid').length;
  const parts = [...(terminals ? [t('app.profiles.terminals', { count: terminals })] : []), ...liveWork()];
  return parts.length ? ` ${t('app.profiles.willClose', { list: fmtList(parts) })}` : '';
}

/** Asks before the window closes when that would lose or cut something: unsaved files,
 *  running programs, tunnels and transfers. True when it can close. */
export async function confirmQuit(): Promise<boolean> {
  const dirty = store.tabs.filter((x) => store.isDirty(x));
  const running = store.runningIn(store.tabs);
  const live = liveWork();
  if (!dirty.length && !running.length && !live.length) return true;
  const lines = [
    ...(dirty.length ? [t('app.close.unsavedMessage', { count: dirty.length, names: fmtList(dirty.map((d) => d.title.slice(2))) })] : []),
    // the commands stay out of t(): shown exactly as typed
    ...(running.length ? [`${t('app.quit.stillRunning')}\n${running.slice(0, 4).join('\n')}${running.length > 4 ? `\n${t('app.close.more', { count: running.length - 4 })}` : ''}`] : []),
    ...(live.length ? [t('app.quit.stops', { list: fmtList(live) })] : []),
  ];
  const title = dirty.length ? t('app.quit.unsavedTitle', { count: dirty.length }) : running.length ? t('app.quit.runningTitle') : t('app.quit.liveTitle');
  return store.confirm(title, lines.join('\n\n'), t('app.quit.anyway'), true);
}

export async function switchProfile(p: ProfileInfo): Promise<void> {
  if (p.active) return;
  const ok = await store.confirm(t('app.profiles.switchTitle', { name: p.name }), `${t('app.profiles.switchMessage')}${openWork()}`, t('app.profiles.switch'));
  if (!ok) return;
  try {
    await api.profileSwitch(p.id);
  } catch (e) {
    fail(t('app.profiles.switchFailed'), e);
  }
}

export async function newProfile(): Promise<ProfileInfo | null> {
  const name = await store.ask({
    title: t('app.profiles.new'),
    message: t('app.profiles.newMessage'),
    input: '',
    placeholder: t('app.profiles.newPlaceholder'),
    confirm: t('common.actions.create'),
  });
  if (!name?.trim()) return null;
  try {
    const p = await api.profileCreate(name.trim());
    if (await store.confirm(t('app.profiles.openNowTitle', { name: p.name }), `${t('app.profiles.openNowMessage')}${openWork()}`, t('app.profiles.openIt'), false)) {
      await api.profileSwitch(p.id);
    }
    return p;
  } catch (e) {
    fail(t('app.profiles.createFailed'), e);
    return null;
  }
}

export async function renameProfile(p: ProfileInfo): Promise<ProfileInfo | null> {
  const name = await store.ask({ title: t('app.profiles.renameTitle'), input: p.name, confirm: t('common.actions.rename') });
  if (!name?.trim() || name.trim() === p.name) return null;
  try {
    return await api.profileRename(p.id, name.trim());
  } catch (e) {
    fail(t('app.profiles.renameFailed'), e);
    return null;
  }
}

export async function removeProfile(p: ProfileInfo): Promise<boolean> {
  const name = await store.ask({
    title: t('app.profiles.removeTitle', { name: p.name }),
    message: t('app.profiles.removeMessage'),
    typeToConfirm: p.name,
    confirm: t('app.profiles.moveToTrash'),
    danger: true,
  });
  if (name === null) return false;
  try {
    await api.profileRemove(p.id);
    clearProfileStorage(p.id);
    store.toastNow('success', t('app.profiles.inTrash', { name: p.name }));
    return true;
  } catch (e) {
    fail(t('app.profiles.removeFailed'), e);
    return false;
  }
}
