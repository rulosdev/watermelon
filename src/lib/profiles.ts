// Profile actions shared by the lock screen and Settings. Switching restarts Watermelon
// into the other profile (see profile_switch), so each one confirms what will close.

import { api, errorMessage } from './api';
import { clearProfileStorage, store } from './state.svelte';
import type { ProfileInfo } from './types';

/** These run from the lock screen too, where ordinary toasts wait for the unlock. */
function fail(title: string, e: unknown): void {
  if (store.unlocked) store.error(title, e);
  else store.toastNow('error', title, errorMessage(e));
}

/** What a restart would interrupt, for the confirmation text. */
function openWork(): string {
  const terminals = store.tabs.filter((t) => t.kind === 'terminal' || t.kind === 'local' || t.kind === 'grid').length;
  const tunnels = Object.values(store.tunnelStatus).filter((t) => t.status === 'running').length;
  const transfers = store.transfers.filter((t) => t.state === 'running' || t.state === 'queued').length;
  const parts = [
    terminals && `${terminals} terminal${terminals > 1 ? 's' : ''}`,
    tunnels && `${tunnels} tunnel${tunnels > 1 ? 's' : ''}`,
    transfers && `${transfers} transfer${transfers > 1 ? 's' : ''}`,
  ].filter(Boolean);
  return parts.length ? ` ${parts.join(', ')} will close.` : '';
}

export async function switchProfile(p: ProfileInfo): Promise<void> {
  if (p.active) return;
  const ok = await store.confirm(`Open “${p.name}”?`, `Watermelon restarts into this profile.${openWork()}`, 'Switch');
  if (!ok) return;
  try {
    await api.profileSwitch(p.id);
  } catch (e) {
    fail('Could not switch profiles', e);
  }
}

export async function newProfile(): Promise<ProfileInfo | null> {
  const name = await store.ask({
    title: 'New profile',
    message: 'A profile is a separate vault with its own master password, hosts and settings. Handy to keep work and personal servers apart.',
    input: '',
    placeholder: 'Work',
    confirm: 'Create',
  });
  if (!name?.trim()) return null;
  try {
    const p = await api.profileCreate(name.trim());
    if (await store.confirm(`Open “${p.name}” now?`, `Watermelon restarts into it so you can create its vault.${openWork()}`, 'Open it', false)) {
      await api.profileSwitch(p.id);
    }
    return p;
  } catch (e) {
    fail('Could not create the profile', e);
    return null;
  }
}

export async function renameProfile(p: ProfileInfo): Promise<ProfileInfo | null> {
  const name = await store.ask({ title: 'Rename profile', input: p.name, confirm: 'Rename' });
  if (!name?.trim() || name.trim() === p.name) return null;
  try {
    return await api.profileRename(p.id, name.trim());
  } catch (e) {
    fail('Could not rename the profile', e);
    return null;
  }
}

export async function removeProfile(p: ProfileInfo): Promise<boolean> {
  const name = await store.ask({
    title: `Remove “${p.name}”?`,
    message: 'Its vault and settings move to the trash. Empty the trash only if you are sure you will never need this vault again.',
    typeToConfirm: p.name,
    confirm: 'Move to trash',
    danger: true,
  });
  if (name === null) return false;
  try {
    await api.profileRemove(p.id);
    clearProfileStorage(p.id);
    store.toastNow('success', `“${p.name}” is in the trash`);
    return true;
  } catch (e) {
    fail('Could not remove the profile', e);
    return false;
  }
}
