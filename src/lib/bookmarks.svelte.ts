// Folder bookmarks for the file panes. A server's bookmarks live on its host record (so
// they sync with it); this computer's are kept in localStorage.

import { api } from './api';
import { t } from './i18n.svelte';
import { profileKey, store } from './state.svelte';

const LOCAL_KEY = profileKey('localBookmarks');

function readLocal(): string[] {
  try {
    const v: unknown = JSON.parse(localStorage.getItem(LOCAL_KEY) ?? '[]');
    return Array.isArray(v) ? v.filter((x): x is string => typeof x === 'string' && x.length > 0) : [];
  } catch {
    return [];
  }
}

const local = $state<{ list: string[] }>({ list: typeof localStorage === 'undefined' ? [] : readLocal() });

/** Reads this computer's bookmarks again (after "start over" moved them away with the
 *  old vault). */
export function reloadLocalBookmarks(): void {
  local.list = readLocal();
}

/** Bookmarked folders, in the order they were added. */
export function bookmarksOf(hostId: string | null): string[] {
  return hostId ? (store.hostById(hostId)?.bookmarks ?? []) : local.list;
}

export function isBookmarked(hostId: string | null, path: string): boolean {
  return !!path && bookmarksOf(hostId).includes(path);
}

/** Adds or removes `path`. Resolves to whether it is bookmarked afterwards. */
export async function toggleBookmark(hostId: string | null, path: string): Promise<boolean> {
  const before = bookmarksOf(hostId);
  const had = before.includes(path);
  const next = had ? before.filter((p) => p !== path) : [...before, path];
  if (!hostId) {
    local.list = next;
    try {
      localStorage.setItem(LOCAL_KEY, JSON.stringify(next));
    } catch {
      /* storage full */
    }
    return !had;
  }
  const h = store.hostById(hostId);
  if (!h) return had;
  // shown right away; put back if the vault write fails
  h.bookmarks = next;
  try {
    const saved = await api.hostSave({ ...$state.snapshot(h), bookmarks: next });
    const i = store.library.hosts.findIndex((x) => x.id === hostId);
    if (i >= 0) store.library.hosts[i] = saved;
    return !had;
  } catch (e) {
    const cur = store.hostById(hostId);
    if (cur) cur.bookmarks = before;
    store.error(t('app.bookmarks.saveFailed'), e);
    return had;
  }
}
