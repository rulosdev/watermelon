// Host actions shared by the Hosts table, the sidebar and the command palette: one row
// menu, copy helpers, bulk saves, delete with a full undo, and drag & drop payloads.

import { api, copyText } from '../../lib/api';
import { t } from '../../lib/i18n.svelte';
import { pretty } from '../../lib/keys';
import { store, type MenuItem } from '../../lib/state.svelte';
import type * as T from '../../lib/types';
import { deepCopy, folderPath, sshCommand, userAtHost, effectivePort } from './HostsUtil';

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
  e.dataTransfer.setData('text/plain', ids.length === 1 && first ? userAtHost(store.library, first) : t('common.count.hosts', { count: ids.length }));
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
    store.toast('success', t('hosts.copy.sshCopied'), cmd);
  } catch (e) {
    store.error(t('hosts.copy.failed'), e);
  }
}

export async function copyAddress(h: T.Host): Promise<void> {
  const text = userAtHost(store.library, h);
  const port = effectivePort(store.library, h);
  try {
    await copyText(text);
    store.toast('success', t('hosts.copy.addressCopied'), port !== 22 ? t('hosts.copy.addressWithPort', { address: text, port: String(port) }) : text);
  } catch (e) {
    store.error(t('hosts.copy.failed'), e);
  }
}

// ------------------------------------------------------------ saving

/** Applies `change` to copies of the hosts and saves them in one vault write.
 *  Returns how many were saved (0 when it failed). */
export async function saveHosts(hosts: T.Host[], change: (h: T.Host) => void, failTitle?: string): Promise<number> {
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
    store.error(failTitle ?? t('hosts.bulk.notSaved'), e);
    return 0;
  }
}

/** Puts hosts back as they were (for Undo after a bulk change). */
async function restoreHosts(snaps: T.Host[]): Promise<void> {
  try {
    await api.hostsSaveMany(snaps);
  } catch (e) {
    store.error(t('hosts.bulk.notUndone'), e);
  }
}

/** Saves a bulk change and offers to undo it. */
export async function changeHosts(hosts: T.Host[], change: (h: T.Host) => void, done: (n: number) => string, failTitle?: string): Promise<number> {
  const snaps = hosts.map((h) => deepCopy(h));
  const n = await saveHosts(hosts, change, failTitle);
  if (n) store.toast('success', done(n), undefined, { label: t('common.actions.undo'), run: () => restoreHosts(snaps) });
  return n;
}

export function setFavorite(hosts: T.Host[], fav: boolean): Promise<number> {
  return changeHosts(hosts, (h) => (h.favorite = fav), (n) => t(fav ? 'hosts.bulk.favAdded' : 'hosts.bulk.favRemoved', { count: n, name: hosts[0].label }));
}

export function setArchived(hosts: T.Host[], archived: boolean): Promise<number> {
  return changeHosts(hosts, (h) => (h.archived = archived), (n) => t(archived ? 'hosts.bulk.archived' : 'hosts.bulk.unarchived', { count: n, name: hosts[0].label }));
}

export function moveHosts(hosts: T.Host[], folderId: string | null, folderName?: string): Promise<number> {
  const moving = hosts.filter((h) => (h.folderId ?? null) !== folderId);
  if (!moving.length) return Promise.resolve(0);
  const name = folderId ? (folderName ?? folderPath(store.library, folderId)) || null : null;
  return changeHosts(
    moving,
    (h) => (h.folderId = folderId),
    (n) =>
      folderId
        ? t('hosts.bulk.moved', { count: n, name: moving[0].label, folder: name ?? t('hosts.bulk.theNewFolder') })
        : t('hosts.bulk.movedNoFolder', { count: n, name: moving[0].label }),
    t('hosts.bulk.notMoved'),
  );
}

// ------------------------------------------------------------ delete

/** Deletes hosts in one go. Undo brings back everything the backend removed with them
 *  (tunnels, jump-chain references, saved secrets, history) for 2 minutes. */
export async function deleteHosts(ids: string[]): Promise<boolean> {
  const hosts = ids.map((id) => store.hostById(id)).filter((h): h is T.Host => !!h);
  if (!hosts.length) return false;
  try {
    const token = await api.hostsDeleteMany(hosts.map((h) => h.id));
    store.toast('success', t('hosts.delete.done', { count: hosts.length, name: hosts[0].label }), t('hosts.delete.doneBody'), {
      label: t('common.actions.undo'),
      undoesDelete: true,
      run: async () => {
        try {
          const n = await api.hostsRestore(token);
          store.toast('success', t('hosts.delete.restored', { count: n }));
        } catch (e) {
          store.error(t('hosts.delete.notRestored'), e);
        }
      },
    });
    return true;
  } catch (e) {
    store.error(t('hosts.delete.notDeleted', { count: hosts.length, name: hosts[0].label }), e);
    return false;
  }
}

/** Asks first (typing the name for production hosts), then deletes. */
export async function confirmDeleteHosts(ids: string[]): Promise<boolean> {
  const hosts = ids.map((id) => store.hostById(id)).filter((h): h is T.Host => !!h);
  if (!hosts.length) return false;
  const prod = hosts.filter((h) => store.envOf(h) === 'production');
  const one = hosts.length === 1;
  const list = hosts.slice(0, 6).map((h) => h.label).join(', ');
  const names = hosts.length > 6 ? t('hosts.delete.namesMore', { names: list, count: hosts.length - 6 }) : t('hosts.delete.names', { names: list });
  const paras = [t('hosts.delete.askBody')];
  if (!one) paras.unshift(names);
  if (prod.length) paras.push(one ? t('hosts.delete.prodOne') : t('hosts.delete.prodMany', { count: prod.length }));
  const ok = await store.ask({
    title: t('hosts.delete.title', { count: hosts.length, name: hosts[0].label }),
    message: paras.join('\n\n'),
    confirm: t('hosts.delete.confirm', { count: hosts.length }),
    danger: true,
    typeToConfirm: prod.length ? (one ? hosts[0].label : t('hosts.delete.typeMany', { count: hosts.length })) : undefined,
  });
  if (ok === null) return false;
  return deleteHosts(hosts.map((h) => h.id));
}

// ------------------------------------------------------------ other actions

export async function duplicateHost(h: T.Host): Promise<void> {
  try {
    const copy = await api.hostDuplicate(h.id);
    if (!store.hostEditor) store.hostEditor = { host: copy, isNew: false };
    else store.toast('success', t('hosts.menu.duplicated', { name: copy.label }));
  } catch (e) {
    store.error(t('hosts.menu.duplicateFailed'), e);
  }
}

export function newTunnelThrough(h: T.Host): void {
  store.openSection('tunnels', { path: `new:${h.id}` });
}

export async function disconnect(h: T.Host): Promise<void> {
  try {
    await api.connectionClose(h.id);
  } catch (e) {
    store.error(t('hosts.menu.disconnectFailed', { name: h.label }), e);
  }
}

/** The one context menu for a host, wherever it is shown. `onDelete` lets a page use its
 *  own confirmation dialog. */
export function hostMenu(h: T.Host, opts: { onDelete?: (ids: string[]) => void; header?: boolean } = {}): MenuItem[] {
  const connected = store.conn[h.id]?.state === 'connected';
  const items: MenuItem[] = [];
  if (opts.header !== false) items.push({ header: h.label });
  items.push(
    { label: t('common.actions.connect'), icon: 'term', kbd: 'Enter', run: () => store.connect(h.id) },
    { label: t('hosts.menu.newSession'), icon: 'plus', kbd: pretty('Ctrl+Click'), run: () => store.connect(h.id, { fresh: true }) },
    { label: t('hosts.menu.connectWithFiles'), icon: 'split', kbd: pretty('Shift+Enter'), run: () => store.connect(h.id, { companion: true }) },
    { label: t('hosts.menu.openSftp'), icon: 'folder', run: () => store.openSftp(h.id) },
    { label: t('hosts.menu.serverStats'), icon: 'chart', run: () => store.openSection('stats', { statsHost: h.id }) },
    { label: t('hosts.menu.newTunnel'), icon: 'tunnel', run: () => newTunnelThrough(h) },
    { separator: true },
    { label: t('hosts.menu.edit'), icon: 'edit', disabled: !!store.hostEditor, run: () => store.editHost(h.id) },
    { label: t('common.actions.duplicate'), icon: 'copy', run: () => duplicateHost(h) },
    { label: t('hosts.menu.copySsh'), icon: 'term', run: () => copySshCommand(h) },
    { label: t('hosts.menu.copyAddress'), icon: 'link', run: () => copyAddress(h) },
    { label: h.favorite ? t('hosts.menu.removeFavorite') : t('hosts.menu.addFavorite'), icon: 'star', run: () => setFavorite([h], !h.favorite) },
    h.archived
      ? { label: t('hosts.menu.unarchive'), icon: 'archive', run: () => setArchived([h], false) }
      : { label: t('hosts.menu.archive'), icon: 'archive', run: () => setArchived([h], true) },
  );
  if (connected) items.push({ separator: true }, { label: t('common.actions.disconnect'), icon: 'logout', run: () => disconnect(h) });
  items.push(
    { separator: true },
    { label: t('hosts.menu.delete'), icon: 'trash', danger: true, kbd: 'Del', run: () => (opts.onDelete ? opts.onDelete([h.id]) : confirmDeleteHosts([h.id])) },
  );
  return items;
}
