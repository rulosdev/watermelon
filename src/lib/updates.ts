// Updates: the toast when one is ready (or out, for installs from a .deb or .rpm) and the
// restart that installs it. Checking and downloading happen in the backend (updates.rs).

import { api, onUpdate, openUrl } from './api';
import { t } from './i18n.svelte';
import { openWork } from './profiles';
import { store } from './state.svelte';
import type { UpdateStatus } from './types';

/** The version the last toast was about: one toast per version and run. */
let toasted: string | null = null;

function changed(s: UpdateStatus): void {
  store.update = s;
  if (!s.version || toasted === s.version) return;
  if (s.state === 'ready') {
    toasted = s.version;
    store.toast('info', t('app.update.ready', { version: s.version }), t('app.update.readyBody'), {
      label: t('app.update.restart'),
      run: () => void restartToUpdate(),
    });
  } else if (s.state === 'available' && s.url) {
    toasted = s.version;
    const url = s.url;
    store.toast('info', t('app.update.available', { version: s.version }), t('app.update.availableBody'), {
      label: t('app.update.openPage'),
      run: () => void openReleasePage(url),
    });
  }
}

/** Follows the backend's update status from now on. */
export async function watchUpdates(): Promise<void> {
  await onUpdate(changed);
  changed(await api.updateStatus());
}

/** "Check now": resolves once the check (and a download) is done. */
export async function checkForUpdates(): Promise<void> {
  try {
    changed(await api.updateCheck());
  } catch (e) {
    store.error(t('app.update.checkFailed'), e);
  }
}

export async function openReleasePage(url: string): Promise<void> {
  try {
    await openUrl(url);
  } catch (e) {
    store.error(t('app.update.openFailed'), e);
  }
}

/** Installs the update that is ready and restarts into it, once the user agrees to what
 *  the restart closes. */
export async function restartToUpdate(): Promise<void> {
  const dirty = store.tabs.filter((x) => store.isDirty(x)).length;
  // the commands stay out of t(): shown exactly as typed
  const running = store.runningIn(store.tabs);
  const work = openWork();
  if (dirty || running.length || work) {
    const lines = [
      `${t('app.update.restartMessage')}${work}`,
      ...(dirty ? [t('app.update.unsaved', { count: dirty })] : []),
      ...(running.length ? [`${t('app.quit.stillRunning')}\n${running.slice(0, 4).join('\n')}`] : []),
    ];
    const title = t('app.update.restartTitle', { version: store.update?.version ?? '' });
    if (!(await store.confirm(title, lines.join('\n\n'), t('app.update.restart'), dirty > 0 || running.length > 0))) return;
  }
  try {
    await api.updateInstall();
  } catch (e) {
    store.error(t('app.update.installFailed'), e);
  }
}
