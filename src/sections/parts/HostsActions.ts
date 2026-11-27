// Host actions shared by the Hosts table, the sidebar and the command palette: one row
// menu, copy helpers, bulk saves, delete with a full undo, and drag & drop payloads.

import { api, copyText } from '../../lib/api';
import { pretty } from '../../lib/keys';
import { store, type MenuItem } from '../../lib/state.svelte';
import type * as T from '../../lib/types';
import { deepCopy, folderPath, plural, sshCommand, userAtHost, effectivePort } from './HostsUtil';

/** Drag payloads between the Hosts table and the sidebar tree. */
export const DRAG_HOSTS = 'application/x-wm-hosts';
export const DRAG_FOLDER = 'application/x-wm-folder';

export function dragHasHosts(e: DragEvent): boolean {
  return !!e.dataTransfer && [...e.dataTransfer.types].includes(DRAG_HOSTS);
}

export function dragHasFolder(e: DragEvent): boolean {
  return !!e.dataTransfer && [...e.dataTransfer.types].includes(DRAG_FOLDER);
}

export function startHostDrag(e: DragEvent, ids: string[]): void {
  if (!e.dataTransfer) return;
  e.dataTransfer.effectAllowed = 'move';
  e.dataTransfer.setData(DRAG_HOSTS, JSON.stringify(ids));
  const first = store.hostById(ids[0]);
  e.dataTransfer.setData('text/plain', ids.length === 1 && first ? userAtHost(store.library, first) : `${ids.length} hosts`);
}

export function droppedHosts(e: DragEvent): string[] {
  try {
    const raw = e.dataTransfer?.getData(DRAG_HOSTS);
    const ids = raw ? (JSON.parse(raw) as unknown) : [];
    return Array.isArray(ids) ? ids.filter((x): x is string => typeof x === 'string') : [];
  } catch {
    return [];
  }
}

// ------------------------------------------------------------ copy

export async function copySshCommand(h: T.Host): Promise<void> {
  try {
    // throws when a user or address isn't safe on a command line
    const cmd = sshCommand(store.library, h);
    await copyText(cmd);
    store.toast('success', 'SSH command copied', cmd);
  } catch (e) {
    store.error('Could not copy', e);
  }
}

export async function copyAddress(h: T.Host): Promise<void> {
  const text = userAtHost(store.library, h);
  const port = effectivePort(store.library, h);
  try {
    await copyText(text);
    store.toast('success', 'Address copied', `${text}${port !== 22 ? ` · port ${port}` : ''}`);
  } catch (e) {
    store.error('Could not copy', e);
  }
}

// ------------------------------------------------------------ saving

/** Applies `change` to copies of the hosts and saves them in one vault write.
 *  Returns how many were saved (0 when it failed). */
export async function saveHosts(hosts: T.Host[], change: (h: T.Host) => void, failTitle = 'Hosts not saved'): Promise<number> {
  if (!hosts.length) return 0;
  const copies = hosts.map((h) => {
    const c = deepCopy(h);
    change(c);
    return c;
  });
  try {
    const saved = await api.hostsSaveMany(copies);
    return saved.length;
  } catch (e) {
    store.error(failTitle, e);
    return 0;
  }
}

/** Puts hosts back as they were (for Undo after a bulk change). */
async function restoreHosts(snaps: T.Host[]): Promise<void> {
  try {
    await api.hostsSaveMany(snaps);
  } catch (e) {
    store.error('Not undone', e);
  }
}

/** Saves a bulk change and offers to undo it. */
export async function changeHosts(hosts: T.Host[], change: (h: T.Host) => void, done: (n: number) => string, failTitle?: string): Promise<number> {
  const snaps = hosts.map((h) => deepCopy(h));
  const n = await saveHosts(hosts, change, failTitle);
  if (n) store.toast('success', done(n), undefined, { label: 'Undo', run: () => restoreHosts(snaps) });
  return n;
}

export function setFavorite(hosts: T.Host[], fav: boolean): Promise<number> {
  return changeHosts(hosts, (h) => (h.favorite = fav), (n) => (n === 1 ? `${hosts[0].label} ${fav ? 'added to' : 'removed from'} favorites` : `${n} hosts ${fav ? 'added to' : 'removed from'} favorites`));
}

export function setArchived(hosts: T.Host[], archived: boolean): Promise<number> {
  return changeHosts(hosts, (h) => (h.archived = archived), (n) => (n === 1 ? `${hosts[0].label} ${archived ? 'archived' : 'restored from the archive'}` : `${n} hosts ${archived ? 'archived' : 'restored from the archive'}`));
}

export function moveHosts(hosts: T.Host[], folderId: string | null, folderName?: string): Promise<number> {
  const moving = hosts.filter((h) => (h.folderId ?? null) !== folderId);
  if (!moving.length) return Promise.resolve(0);
  const name = folderId ? (folderName ?? folderPath(store.library, folderId)) || 'the new folder' : 'no folder';
  return changeHosts(moving, (h) => (h.folderId = folderId), (n) => `Moved ${n === 1 ? moving[0].label : plural(n, 'host')} to ${name}`, 'Hosts not moved');
}

// ------------------------------------------------------------ delete

/** Deletes hosts in one go. Undo brings back everything the backend removed with them
 *  (tunnels, jump-chain references, saved secrets, history) for 2 minutes. */
export async function deleteHosts(ids: string[]): Promise<boolean> {
  const hosts = ids.map((id) => store.hostById(id)).filter((h): h is T.Host => !!h);
  if (!hosts.length) return false;
  try {
    const token = await api.hostsDeleteMany(hosts.map((h) => h.id));
    store.toast('success', hosts.length === 1 ? `Deleted ${hosts[0].label}` : `Deleted ${hosts.length} hosts`, 'Tunnels, saved passwords and history went with them.', {
      label: 'Undo',
      run: async () => {
        try {
          const n = await api.hostsRestore(token);
          store.toast('success', n === 1 ? 'Host restored' : `${n} hosts restored`);
        } catch (e) {
          store.error('Not restored', e);
        }
      },
    });
    return true;
  } catch (e) {
    store.error(hosts.length === 1 ? `${hosts[0].label} not deleted` : 'Hosts not deleted', e);
    return false;
  }
}

/** Asks first (typing the name for production hosts), then deletes. */
export async function confirmDeleteHosts(ids: string[]): Promise<boolean> {
  const hosts = ids.map((id) => store.hostById(id)).filter((h): h is T.Host => !!h);
  if (!hosts.length) return false;
  const prod = hosts.filter((h) => store.envOf(h) === 'production');
  const one = hosts.length === 1;
  const names = hosts.slice(0, 6).map((h) => h.label).join(', ') + (hosts.length > 6 ? ` and ${hosts.length - 6} more` : '');
  const ok = await store.ask({
    title: one ? `Delete ${hosts[0].label}?` : `Delete ${hosts.length} hosts?`,
    message: `${one ? '' : `${names}.\n\n`}Their saved tunnels, saved password and command history are removed too. You can undo right after.${prod.length ? `\n\n${one ? 'This is a production host.' : `${prod.length} of them are production hosts.`}` : ''}`,
    confirm: one ? 'Delete host' : `Delete ${hosts.length} hosts`,
    danger: true,
    typeToConfirm: prod.length ? (one ? hosts[0].label : `delete ${hosts.length} hosts`) : undefined,
  });
  if (ok === null) return false;
  return deleteHosts(hosts.map((h) => h.id));
}

// ------------------------------------------------------------ other actions

export async function duplicateHost(h: T.Host): Promise<void> {
  try {
    const copy = await api.hostDuplicate(h.id);
    if (!store.hostEditor) store.hostEditor = { host: copy, isNew: false };
    else store.toast('success', `Duplicated as ${copy.label}`);
  } catch (e) {
    store.error('Could not duplicate the host', e);
  }
}

export function newTunnelThrough(h: T.Host): void {
  store.openSection('tunnels', { path: `new:${h.id}` });
}

export async function disconnect(h: T.Host): Promise<void> {
  try {
    await api.connectionClose(h.id);
  } catch (e) {
    store.error(`Could not disconnect ${h.label}`, e);
  }
}

/** The one context menu for a host, wherever it is shown. `onDelete` lets a page use its
 *  own confirmation dialog. */
export function hostMenu(h: T.Host, opts: { onDelete?: (ids: string[]) => void; header?: boolean } = {}): MenuItem[] {
  const connected = store.conn[h.id]?.state === 'connected';
  const items: MenuItem[] = [];
  if (opts.header !== false) items.push({ header: h.label });
  items.push(
    { label: 'Connect', icon: 'term', kbd: 'Enter', run: () => store.connect(h.id) },
    { label: 'New session', icon: 'plus', kbd: pretty('Ctrl+Click'), run: () => store.connect(h.id, { fresh: true }) },
    { label: 'Connect with files beside', icon: 'split', kbd: pretty('Shift+Enter'), run: () => store.connect(h.id, { companion: true }) },
    { label: 'Open SFTP', icon: 'folder', run: () => store.openSftp(h.id) },
    { label: 'Server stats', icon: 'chart', run: () => store.openSection('stats', { statsHost: h.id }) },
    { label: 'New tunnel through this host…', icon: 'tunnel', run: () => newTunnelThrough(h) },
    { separator: true },
    { label: 'Edit…', icon: 'edit', disabled: !!store.hostEditor, run: () => store.editHost(h.id) },
    { label: 'Duplicate', icon: 'copy', run: () => duplicateHost(h) },
    { label: 'Copy SSH command', icon: 'term', run: () => copySshCommand(h) },
    { label: 'Copy address', icon: 'link', run: () => copyAddress(h) },
    { label: h.favorite ? 'Remove from favorites' : 'Add to favorites', icon: 'star', run: () => setFavorite([h], !h.favorite) },
    h.archived
      ? { label: 'Restore from archive', icon: 'archive', run: () => setArchived([h], false) }
      : { label: 'Archive', icon: 'archive', run: () => setArchived([h], true) },
  );
  if (connected) items.push({ separator: true }, { label: 'Disconnect', icon: 'logout', run: () => disconnect(h) });
  items.push(
    { separator: true },
    { label: 'Delete…', icon: 'trash', danger: true, kbd: 'Del', run: () => (opts.onDelete ? opts.onDelete([h.id]) : confirmDeleteHosts([h.id])) },
  );
  return items;
}
