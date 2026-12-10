<script lang="ts">
  // Host manager: field search, chips, sortable table, multi-select bulk actions, drag & drop
  // into folders, import/export.
  import { SvelteSet } from 'svelte/reactivity';
  import Icon from '../components/Icon.svelte';
  import Modal from '../components/Modal.svelte';
  import { api, pickFile } from '../lib/api';
  import { t, tParts } from '../lib/i18n.svelte';
  import { fmtAgo, store, type MenuItem } from '../lib/state.svelte';
  import type * as T from '../lib/types';
  import HostsConfirm from './parts/HostsConfirm.svelte';
  import HostsFolders from './parts/HostsFolders.svelte';
  import HostsFolderEditor from './parts/HostsFolderEditor.svelte';
  import WelcomeImport from './parts/WelcomeImport.svelte';
  import {
    changeHosts,
    deleteHosts,
    dragHasHosts,
    droppedHosts,
    hostMenu,
    moveHosts,
    setArchived,
    setFavorite,
    startHostDrag,
  } from './parts/HostsActions';
  import {
    ENV_BADGE,
    ENV_LABEL,
    authSummary,
    effectiveUser,
    folderById,
    folderPath,
    folderTree,
    hostAddress,
    hostColor,
    hostsInFolder,
    importDetail,
    isEmptyQuery,
    matchesQuery,
    parseHostQuery,
    queryHint,
    safeColor,
    statusClass,
    statusText,
  } from './parts/HostsUtil';

  type SortKey = 'label' | 'address' | 'user' | 'auth' | 'folder' | 'lastUsed' | 'tags';
  type Sort = { key: SortKey; asc: boolean };
  type Chip = { id: string; label: string; n: number; icon?: string; folder?: T.Folder; env?: T.Environment };

  let query = $state('');
  let chip = $state('all');
  let generalSort = $state<Sort>({ key: 'label', asc: true });
  let recentSort = $state<Sort>({ key: 'lastUsed', asc: false });
  const selected = new SvelteSet<string>();
  let cursor = $state<string | null>(null);
  let anchor: string | null = null;
  /** Where the last row menu opened, so a follow-up menu ("Move to…") opens there too. */
  let lastMenu = { x: 0, y: 0 };

  let filterEl: HTMLInputElement | undefined = $state();
  let tableEl: HTMLTableElement | undefined = $state();

  let showImport = $state(false);
  let showFolders = $state(false);
  let folderEdit = $state<{ folder: T.Folder | null; parentId: string | null; moveIn?: string[] } | null>(null);
  let confirmDelete = $state<string[] | null>(null);

  /** Rows being dragged, and the drop target under the pointer. */
  let dragIds = $state<string[]>([]);
  const dragCount = $derived(dragIds.length);
  let dropOn = $state<string | null>(null);

  const lib = $derived(store.library);
  const active = $derived(lib.hosts.filter((h) => !h.archived));
  const archived = $derived(lib.hosts.filter((h) => h.archived));
  const recent = $derived(
    active
      .filter((h) => h.lastUsed)
      .sort((a, b) => (b.lastUsed ?? 0) - (a.lastUsed ?? 0))
      .slice(0, 12),
  );
  const topFolders = $derived(lib.folders.filter((f) => !f.parentId || !folderById(lib, f.parentId)).sort((a, b) => a.name.localeCompare(b.name)));
  const tree = $derived(folderTree(lib));

  const chips = $derived.by((): Chip[] => {
    const out: Chip[] = [{ id: 'all', label: t('hosts.list.chipAll'), n: active.length }];
    const folderNames = new Set(topFolders.map((f) => f.name.toLowerCase()));
    for (const env of ['production', 'staging', 'dev'] as const) {
      const n = active.filter((h) => store.envOf(h) === env).length;
      if (n && !folderNames.has(ENV_LABEL[env].toLowerCase())) out.push({ id: `env:${env}`, label: ENV_LABEL[env], n, env });
    }
    for (const f of topFolders) out.push({ id: `folder:${f.id}`, label: f.name, n: hostsInFolder(lib, f.id).length, icon: 'folder', folder: f });
    out.push({ id: 'fav', label: t('hosts.list.chipFavorites'), n: active.filter((h) => h.favorite).length, icon: 'star' });
    out.push({ id: 'recent', label: t('hosts.list.chipRecent'), n: recent.length, icon: 'history' });
    if (archived.length) out.push({ id: 'archived', label: t('hosts.list.chipArchived'), n: archived.length, icon: 'archive' });
    return out;
  });
  const effChip = $derived(chips.some((c) => c.id === chip) ? chip : chip.startsWith('folder:') && folderById(lib, chip.slice(7)) ? chip : 'all');
  const chipFolder = $derived(effChip.startsWith('folder:') ? folderById(lib, effChip.slice(7)) : undefined);
  const sort = $derived(effChip === 'recent' ? recentSort : generalSort);

  const pq = $derived(parseHostQuery(query));
  const searching = $derived(!isEmptyQuery(pq));
  const ctx = { connected: (h: T.Host) => store.conn[h.id]?.state === 'connected' };

  function sortValue(h: T.Host, k: SortKey): string | number {
    switch (k) {
      case 'label':
        return h.label.toLowerCase();
      case 'address':
        return h.address.toLowerCase();
      case 'user':
        return effectiveUser(lib, h).user.toLowerCase();
      case 'auth':
        return authSummary(lib, store.keys, h).text.toLowerCase();
      case 'folder':
        return folderPath(lib, h.folderId).toLowerCase() || '￿';
      case 'lastUsed':
        return h.lastUsed ?? 0;
      case 'tags':
        return h.tags.join(' ').toLowerCase() || '￿';
    }
  }

  const visible = $derived.by(() => {
    const c = effChip;
    let list: T.Host[];
    if (c === 'archived') list = archived;
    else if (c === 'fav') list = active.filter((h) => h.favorite);
    else if (c === 'recent') list = recent;
    else if (c.startsWith('env:')) list = active.filter((h) => store.envOf(h) === c.slice(4));
    else if (c.startsWith('folder:')) list = hostsInFolder(lib, c.slice(7));
    else list = active;
    if (searching) list = list.filter((h) => matchesQuery(lib, h, pq, ctx));
    const { key, asc } = sort;
    const dir = asc ? 1 : -1;
    return [...list].sort((a, b) => {
      const x = sortValue(a, key);
      const y = sortValue(b, key);
      if (x < y) return -dir;
      if (x > y) return dir;
      return a.label.localeCompare(b.label);
    });
  });

  const visibleIds = $derived(new Set(visible.map((h) => h.id)));
  const selectedHosts = $derived(lib.hosts.filter((h) => selected.has(h.id)));
  const hiddenSelected = $derived(selectedHosts.filter((h) => !visibleIds.has(h.id)).length);
  const allVisibleSelected = $derived(visible.length > 0 && visible.every((h) => selected.has(h.id)));

  // drop selections for hosts that no longer exist
  $effect(() => {
    const ids = new Set(lib.hosts.map((h) => h.id));
    for (const id of [...selected]) if (!ids.has(id)) selected.delete(id);
  });

  // other parts of the app open this page with a purpose: { path: 'import' | 'folders' | 'folder:<id>' }
  $effect(() => {
    const tab = store.tabs.find((t) => t.kind === 'section' && t.section === 'hosts');
    const want = tab?.path;
    if (!tab || !want) return;
    tab.path = null;
    if (want === 'import') showImport = true;
    else if (want === 'folders') showFolders = true;
    else if (want.startsWith('folder:')) pickChip(want);
  });

  function pickChip(id: string) {
    chip = id;
    // the recent list always opens newest first
    if (id === 'recent') recentSort = { key: 'lastUsed', asc: false };
  }

  function sortBy(k: SortKey) {
    const next: Sort = sort.key === k ? { key: k, asc: !sort.asc } : { key: k, asc: k !== 'lastUsed' };
    if (effChip === 'recent') recentSort = next;
    else generalSort = next;
  }

  function ariaSort(k: SortKey): 'ascending' | 'descending' | 'none' {
    return sort.key === k ? (sort.asc ? 'ascending' : 'descending') : 'none';
  }

  // ------------------------------------------------------------ selection & keyboard

  function toggle(id: string) {
    if (selected.has(id)) selected.delete(id);
    else selected.add(id);
    anchor = id;
  }

  function toggleAllVisible() {
    if (allVisibleSelected) for (const h of visible) selected.delete(h.id);
    else for (const h of visible) selected.add(h.id);
  }

  function rowClick(e: MouseEvent, h: T.Host) {
    cursor = h.id;
    if (e.ctrlKey || e.metaKey) {
      toggle(h.id);
    } else if (e.shiftKey && anchor) {
      const ids = visible.map((x) => x.id);
      const a = ids.indexOf(anchor);
      const b = ids.indexOf(h.id);
      if (a >= 0 && b >= 0) for (const id of ids.slice(Math.min(a, b), Math.max(a, b) + 1)) selected.add(id);
    } else {
      anchor = h.id;
    }
  }

  function focusRow(id: string | undefined) {
    if (!id) return;
    cursor = id;
    const el = tableEl?.querySelector<HTMLElement>(`tr[data-id="${CSS.escape(id)}"]`);
    el?.focus();
    el?.scrollIntoView({ block: 'nearest' });
  }

  function rowKey(e: KeyboardEvent, h: T.Host) {
    const i = visible.findIndex((x) => x.id === h.id);
    if (e.key === 'Enter') {
      e.preventDefault();
      store.connect(h.id, { companion: e.shiftKey, fresh: e.ctrlKey || e.metaKey });
    } else if (e.key === 'ArrowDown') {
      e.preventDefault();
      focusRow(visible[i + 1]?.id);
      if (e.shiftKey && visible[i + 1]) selected.add(visible[i + 1].id);
    } else if (e.key === 'ArrowUp') {
      e.preventDefault();
      if (i === 0) filterEl?.focus();
      else focusRow(visible[i - 1]?.id);
      if (e.shiftKey && visible[i - 1]) selected.add(visible[i - 1].id);
    } else if (e.key === 'Home' || e.key === 'End') {
      e.preventDefault();
      focusRow((e.key === 'Home' ? visible[0] : visible[visible.length - 1])?.id);
    } else if (e.key === ' ') {
      e.preventDefault();
      toggle(h.id);
    } else if (e.key === 'Delete') {
      e.preventDefault();
      confirmDelete = selected.has(h.id) && selected.size > 1 ? [...selected] : [h.id];
    } else if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === 'a') {
      e.preventDefault();
      for (const x of visible) selected.add(x.id);
    } else if (e.key === 'ContextMenu' || (e.shiftKey && e.key === 'F10')) {
      e.preventDefault();
      const r = (e.currentTarget as HTMLElement).getBoundingClientRect();
      lastMenu = { x: r.left + 40, y: r.bottom };
      store.menu = { x: r.left + 40, y: r.bottom, items: rowMenu(h) };
    } else if (e.key === 'Escape' && selected.size) {
      selected.clear();
    }
  }

  function isEditable(t: EventTarget | null): boolean {
    const el = t as HTMLElement | null;
    return !!el && (el.tagName === 'INPUT' || el.tagName === 'TEXTAREA' || el.tagName === 'SELECT' || el.isContentEditable);
  }

  function windowKey(e: KeyboardEvent) {
    if (e.key !== '/' || e.ctrlKey || e.metaKey || e.altKey) return;
    if (!filterEl || filterEl.offsetParent === null || isEditable(e.target)) return;
    if (document.querySelector('.overlay') || store.menu || store.paletteOpen) return;
    if ((e.target as HTMLElement | null)?.closest?.('.xterm')) return;
    e.preventDefault();
    filterEl.focus();
    filterEl.select();
  }

  function filterKey(e: KeyboardEvent) {
    if (e.key === 'Escape') {
      if (query) query = '';
      else filterEl?.blur();
    } else if (e.key === 'ArrowDown') {
      e.preventDefault();
      focusRow(visible[0]?.id);
    } else if (e.key === 'Enter' && visible.length) {
      e.preventDefault();
      store.connect(visible[0].id, { fresh: e.ctrlKey || e.metaKey });
    }
  }

  // ------------------------------------------------------------ drag & drop into folders

  function rowDragStart(e: DragEvent, h: T.Host) {
    const ids = selected.has(h.id) ? selectedHosts.map((x) => x.id) : [h.id];
    startHostDrag(e, ids);
    dragIds = ids;
  }

  function dragEnd() {
    dragIds = [];
    dropOn = null;
  }

  function dropKey(folderId: string | null): string {
    return folderId ?? '(none)';
  }

  function over(e: DragEvent, folderId: string | null) {
    if (!dragHasHosts(e)) return;
    e.preventDefault();
    if (e.dataTransfer) e.dataTransfer.dropEffect = 'move';
    dropOn = dropKey(folderId);
  }

  function leave(e: DragEvent, folderId: string | null) {
    const to = e.relatedTarget as Node | null;
    if (to && (e.currentTarget as HTMLElement).contains(to)) return;
    if (dropOn === dropKey(folderId)) dropOn = null;
  }

  async function drop(e: DragEvent, folderId: string | null, name?: string) {
    if (!dragHasHosts(e)) return;
    e.preventDefault();
    const ids = droppedHosts(e);
    dragEnd();
    const hosts = lib.hosts.filter((h) => ids.includes(h.id));
    await moveHosts(hosts, folderId, name);
  }

  // ------------------------------------------------------------ actions

  function menuAt(el: HTMLElement, items: MenuItem[]) {
    const r = el.getBoundingClientRect();
    store.menu = { x: r.left, y: r.bottom + 4, items };
  }

  const indent = (depth: number) => '   '.repeat(depth);

  function moveMenu(hosts: T.Host[]): MenuItem[] {
    const allIn = (id: string | null) => hosts.every((h) => (h.folderId ?? null) === id);
    return [
      { header: t('hosts.bulk.moveTo', { count: hosts.length, name: hosts[0].label }) },
      { label: t('hosts.bulk.noFolder'), icon: 'minus', disabled: allIn(null), run: () => moveHosts(hosts, null) },
      ...tree.map(({ folder, depth }) => ({
        label: `${indent(depth)}${folder.name}`,
        icon: 'folder',
        disabled: allIn(folder.id),
        run: () => moveHosts(hosts, folder.id),
      })),
      { separator: true },
      { label: t('hosts.bulk.newFolder'), icon: 'plus', run: () => (folderEdit = { folder: null, parentId: null, moveIn: hosts.map((h) => h.id) }) },
    ];
  }

  function envMenu(hosts: T.Host[]): MenuItem[] {
    const set = (env: T.Environment) =>
      changeHosts(hosts, (h) => (h.environment = env), (n) => (env === 'none' ? t('hosts.bulk.envFollowFolder', { count: n }) : t('hosts.bulk.envSet', { count: n, env: ENV_LABEL[env] })));
    return [
      { header: t('hosts.bulk.environment') },
      ...(['production', 'staging', 'dev'] as const).map((env) => ({ label: ENV_LABEL[env], icon: env === 'production' ? 'shieldAlert' : 'dot', disabled: hosts.every((h) => h.environment === env), run: () => set(env) })),
      { label: t('hosts.bulk.envNone'), icon: 'minus', disabled: hosts.every((h) => h.environment === 'none'), run: () => set('none') },
    ];
  }

  async function addTag(hosts: T.Host[]) {
    const known = [...new Set(lib.hosts.flatMap((h) => h.tags))].sort();
    const typed = await store.ask({
      title: t('hosts.bulk.addTagTitle', { count: hosts.length, name: hosts[0].label }),
      message: known.length ? t('hosts.bulk.tagsInUse', { tags: `${known.slice(0, 14).join(', ')}${known.length > 14 ? '…' : ''}` }) : undefined,
      input: '',
      placeholder: 'web',
      confirm: t('hosts.bulk.addTagConfirm'),
    });
    const tag = typed?.trim().replace(/\s+/g, '-');
    if (!tag) return;
    await changeHosts(
      hosts.filter((h) => !h.tags.includes(tag)),
      (h) => (h.tags = [...h.tags, tag]),
      (n) => t('hosts.bulk.tagged', { count: n, tag }),
    );
  }

  function tagMenu(hosts: T.Host[]): MenuItem[] {
    const present = [...new Set(hosts.flatMap((h) => h.tags))].sort();
    const items: MenuItem[] = [{ label: t('hosts.bulk.addTag'), icon: 'plus', run: () => addTag(hosts) }];
    if (present.length) {
      items.push({ separator: true }, { header: t('hosts.bulk.removeTag') });
      for (const tag of present) {
        const n = hosts.filter((h) => h.tags.includes(tag)).length;
        items.push({
          label: `${tag}  ·  ${n}`,
          icon: 'x',
          run: () =>
            changeHosts(
              hosts.filter((h) => h.tags.includes(tag)),
              (h) => (h.tags = h.tags.filter((x) => x !== tag)),
              (c) => t('hosts.bulk.untagged', { count: c, tag }),
            ),
        });
      }
    }
    return items;
  }

  function identityMenu(hosts: T.Host[]): MenuItem[] {
    const set = (id: string | null, name: string) =>
      changeHosts(
        hosts,
        (h) => {
          h.auth.identityId = id;
          if (id) h.auth.keyId = null;
        },
        (n) => (id ? t('hosts.bulk.signInAs', { count: n, name }) : t('hosts.bulk.ownUserKey', { count: n })),
      );
    return [
      { header: t('hosts.bulk.signInWith') },
      ...lib.identities.map((i) => ({ label: `${i.name}${i.user ? ` · ${i.user}` : ''}`, icon: 'user', disabled: hosts.every((h) => h.auth.identityId === i.id), run: () => set(i.id, i.name) })),
      ...(lib.identities.length ? [] : [{ label: t('hosts.bulk.noIdentities'), icon: 'info', disabled: true }]),
      { label: t('hosts.bulk.noIdentity'), icon: 'minus', disabled: hosts.every((h) => !h.auth.identityId), run: () => set(null, '') },
      { separator: true },
      { label: t('hosts.bulk.manageIdentities'), icon: 'external', run: () => store.openSection('keys') },
    ];
  }

  async function archiveMany(hosts: T.Host[], on: boolean) {
    const n = await setArchived(hosts, on);
    if (n && effChip !== 'archived') for (const h of hosts) selected.delete(h.id);
    if (n && effChip === 'archived' && !on) for (const h of hosts) selected.delete(h.id);
  }

  function rowMenu(h: T.Host): MenuItem[] {
    const items = hostMenu(h, { onDelete: (ids) => (confirmDelete = ids) });
    // a selection of several gets its bulk actions on top
    if (selected.has(h.id) && selected.size > 1) {
      const hosts = selectedHosts;
      return [
        { header: t('common.count.selected', { count: hosts.length }) },
        { label: t('hosts.bulk.connectTo', { count: hosts.length }), icon: 'term', run: () => connectMany(hosts) },
        { label: t('hosts.bulk.moveToMenu'), icon: 'layers', run: () => setTimeout(() => (store.menu = { x: lastMenu.x, y: lastMenu.y, items: moveMenu(hosts) }), 0) },
        { label: t('hosts.bulk.deleteN', { count: hosts.length }), icon: 'trash', danger: true, run: () => (confirmDelete = hosts.map((x) => x.id)) },
        { separator: true },
        ...items,
      ];
    }
    return items;
  }

  function openRowMenu(e: MouseEvent, h: T.Host) {
    lastMenu = { x: e.clientX, y: e.clientY };
    store.openMenu(e, rowMenu(h));
  }

  function folderChipMenu(f: T.Folder): MenuItem[] {
    return [
      { header: f.name },
      { label: t('hosts.list.folderNewHost'), icon: 'plus', run: () => store.newHost({ folderId: f.id }) },
      { label: t('hosts.list.folderEdit'), icon: 'edit', run: () => (folderEdit = { folder: f, parentId: f.parentId }) },
      { label: t('hosts.list.folderNewSub'), icon: 'folder', run: () => (folderEdit = { folder: null, parentId: f.id }) },
      ...(selected.size ? [{ label: t('hosts.list.folderMoveHere', { count: selected.size }), icon: 'layers', run: () => moveHosts(selectedHosts, f.id) }] : []),
      { separator: true },
      { label: t('hosts.list.manageFolders'), icon: 'layers', run: () => (showFolders = true) },
    ];
  }

  function newHost() {
    store.newHost(chipFolder ? { folderId: chipFolder.id } : {});
  }

  /** `titleKey` names a plural message with {count}: how many hosts. */
  async function manyOk(hosts: T.Host[], titleKey: string): Promise<boolean> {
    if (hosts.length <= 10) return true;
    const prod = hosts.filter((h) => store.envOf(h) === 'production').length;
    return store.confirm(
      t(titleKey, { count: hosts.length }),
      prod ? t('hosts.bulk.manyBodyProd', { count: prod }) : t('hosts.bulk.manyBody'),
      t('hosts.bulk.manyConfirm', { count: hosts.length }),
    );
  }

  async function connectMany(hosts: T.Host[]) {
    if (!(await manyOk(hosts, 'hosts.bulk.manyTerminals'))) return;
    for (const h of hosts) store.connect(h.id);
  }

  async function sftpMany(hosts: T.Host[]) {
    if (!(await manyOk(hosts, 'hosts.bulk.manySftp'))) return;
    for (const h of hosts) store.openSftp(h.id);
  }

  async function doDelete(ids: string[]) {
    if (await deleteHosts(ids)) for (const id of ids) selected.delete(id);
    confirmDelete = null;
  }

  async function exportHosts() {
    const path = await pickFile({ save: true, title: t('hosts.list.exportTitle'), defaultPath: 'watermelon-hosts.json', filters: [{ name: 'JSON', extensions: ['json'] }, { name: 'CSV', extensions: ['csv'] }] });
    if (!path) return;
    try {
      const n = await api.hostsExportFile(path);
      store.toast('success', t('hosts.list.exported', { count: n }), t('hosts.list.exportedBody'));
    } catch (e) {
      store.error(t('hosts.list.exportFailed'), e);
    }
  }

  async function importFile() {
    const path = await pickFile({ title: t('hosts.list.importTitle'), filters: [{ name: t('hosts.list.importFilter'), extensions: ['json', 'csv'] }] });
    if (!path) return;
    try {
      const r = await api.hostsImportFile(path);
      store.toast(r.hostsAdded ? 'success' : 'info', r.hostsAdded ? t('hosts.list.imported', { count: r.hostsAdded }) : t('hosts.list.importedNone'), importDetail(r) || undefined);
    } catch (e) {
      store.error(t('hosts.list.importFailed'), e);
    }
  }

  function importMenu(e: MouseEvent) {
    menuAt(e.currentTarget as HTMLElement, [
      { label: t('hosts.list.importFromConfig'), icon: 'file', run: () => (showImport = true) },
      { label: t('hosts.list.importFromFile'), icon: 'import', run: importFile },
    ]);
  }

  function clearSearch() {
    query = '';
    filterEl?.focus();
  }

  const delHosts = $derived(confirmDelete ? lib.hosts.filter((h) => confirmDelete!.includes(h.id)) : []);
  const delProd = $derived(delHosts.filter((h) => store.envOf(h) === 'production'));
</script>

<svelte:window onkeydown={windowKey} />

<div class="page">
  <div class="page-h">
    <h1>{t('hosts.list.title')}</h1>
    <span class="sub">{t('common.count.hosts', { count: active.length })} · {t('common.count.folders', { count: lib.folders.length })}</span>
    <div class="acts">
      <div class="search" title={queryHint()}>
        <Icon name="search" size={14} />
        <input bind:this={filterEl} bind:value={query} placeholder={t('hosts.list.filterPlaceholder')} aria-label={t('hosts.list.filterAria', { hint: queryHint() })} onkeydown={filterKey} spellcheck="false" />
        {#if query}
          <button class="iconbtn sm" onclick={clearSearch} aria-label={t('hosts.list.clearFilter')}><Icon name="x" size={12} /></button>
        {:else}
          <span class="kbd">/</span>
        {/if}
      </div>
      <button class="btn" onclick={importMenu}><Icon name="download" size={15} />{t('common.actions.import')}<Icon name="chevd" size={12} /></button>
      <button class="btn" onclick={exportHosts} disabled={!lib.hosts.length}><Icon name="upload" size={15} />{t('common.actions.export')}</button>
      <button class="btn" onclick={() => (showFolders = true)}><Icon name="folder" size={15} />{t('hosts.list.folders')}</button>
      <button class="btn pri" onclick={newHost}><Icon name="plus" size={15} />{t('hosts.list.newHost')}</button>
    </div>
  </div>

  {#if !lib.hosts.length}
    <div class="card grow">
      <div class="empty">
        <Icon name="server" size={30} class="acc" />
        <h3>{t('hosts.list.emptyTitle')}</h3>
        <p>{t('hosts.list.emptyBody')}</p>
        <div class="row">
          <button class="btn pri" onclick={() => store.newHost()}><Icon name="plus" size={15} />{t('hosts.list.newHost')}</button>
          <button class="btn" onclick={() => (showImport = true)}><Icon name="download" size={15} />{t('hosts.list.importFromConfigButton')}</button>
        </div>
      </div>
    </div>
  {:else}
    <div class="chips" role="tablist" aria-label={t('hosts.list.groupsAria')}>
      {#each chips as c (c.id)}
        {@const fid = c.folder?.id ?? null}
        <button
          class:on={effChip === c.id}
          class:drop={!!c.folder && dropOn === fid}
          role="tab"
          aria-selected={effChip === c.id}
          onclick={() => pickChip(c.id)}
          oncontextmenu={(e) => c.folder && store.openMenu(e, folderChipMenu(c.folder))}
          ondragover={(e) => c.folder && over(e, fid)}
          ondragleave={(e) => c.folder && leave(e, fid)}
          ondrop={(e) => c.folder && drop(e, fid, c.folder.name)}
        >
          {#if c.env}<span class="envdot {c.env}"></span>{:else if c.folder && safeColor(c.folder.defaults.color)}<span class="fdot" style="background:{safeColor(c.folder.defaults.color)}"></span>{:else if c.icon && c.id !== 'all'}<Icon name={c.icon} size={12} />{/if}
          {c.label}{#if c.n || c.id === 'all'}<span class="n">{c.n}</span>{/if}
        </button>
      {/each}
      {#if chipFolder && !topFolders.some((f) => f.id === chipFolder.id)}
        <button class="on" role="tab" aria-selected="true"><Icon name="folder" size={12} />{folderPath(lib, chipFolder.id)}</button>
      {/if}
    </div>

    {#if dragCount}
      <div class="dropbar" role="group" aria-label={t('hosts.list.dropAria')}>
        <span class="mut">{t('hosts.list.dropMove', { count: dragCount })}</span>
        <button class="dz" class:drop={dropOn === dropKey(null)} ondragover={(e) => over(e, null)} ondragleave={(e) => leave(e, null)} ondrop={(e) => drop(e, null)}>
          <Icon name="minus" size={12} />{t('hosts.bulk.noFolder')}
        </button>
        {#each tree as { folder: f, depth } (f.id)}
          <button class="dz" class:drop={dropOn === f.id} ondragover={(e) => over(e, f.id)} ondragleave={(e) => leave(e, f.id)} ondrop={(e) => drop(e, f.id, f.name)} title={folderPath(lib, f.id)}>
            {#if safeColor(f.defaults.color)}<span class="fdot" style="background:{safeColor(f.defaults.color)}"></span>{:else}<Icon name="folder" size={12} />{/if}{depth ? `${folderById(lib, f.parentId)?.name} / ` : ''}{f.name}
          </button>
        {/each}
      </div>
    {/if}

    <div class="card tblcard">
      <div class="scroll grow">
        <table class="tbl" bind:this={tableEl}>
          <colgroup>
            <col style="width:38px" />
            <col style="width:25%" />
            <col style="width:16%" />
            <col style="width:10%" />
            <col style="width:13%" />
            <col style="width:12%" />
            <col style="width:10%" />
            <col />
          </colgroup>
          <thead>
            <tr>
              <th>
                <button class="check" class:on={allVisibleSelected} role="checkbox" aria-checked={allVisibleSelected} aria-label={t('hosts.list.selectAll')} onclick={toggleAllVisible}></button>
              </th>
              {#each [['label', t('hosts.list.colName')], ['address', t('hosts.list.colAddress')], ['user', t('hosts.list.colUser')], ['auth', t('hosts.list.colAuth')], ['folder', t('hosts.list.colFolder')], ['lastUsed', t('hosts.list.colLastUsed')], ['tags', t('hosts.list.colTags')]] as [k, label] (k)}
                <th aria-sort={ariaSort(k as SortKey)}>
                  <button class="sorth" class:on={sort.key === k} onclick={() => sortBy(k as SortKey)}>
                    {label}{#if sort.key === k}<Icon name={sort.asc ? 'up' : 'down'} size={11} />{/if}
                  </button>
                </th>
              {/each}
            </tr>
          </thead>
          <tbody>
            {#each visible as h (h.id)}
              {@const env = store.envOf(h)}
              {@const st = store.conn[h.id]?.state}
              {@const u = effectiveUser(lib, h)}
              {@const a = authSummary(lib, store.keys, h)}
              {@const color = hostColor(lib, h)}
              <tr
                data-id={h.id}
                tabindex="0"
                draggable="true"
                class:sel={selected.has(h.id)}
                class:cur={cursor === h.id}
                class:dragging={dragIds.includes(h.id)}
                aria-selected={selected.has(h.id)}
                onclick={(e) => rowClick(e, h)}
                ondblclick={() => store.connect(h.id)}
                onauxclick={(e) => { if (e.button === 1) { e.preventDefault(); store.connect(h.id, { fresh: true }); } }}
                onkeydown={(e) => rowKey(e, h)}
                oncontextmenu={(e) => openRowMenu(e, h)}
                onfocus={() => (cursor = h.id)}
                ondragstart={(e) => { cursor = h.id; rowDragStart(e, h); }}
                ondragend={dragEnd}
              >
                <td>
                  <button
                    class="check"
                    class:on={selected.has(h.id)}
                    role="checkbox"
                    aria-checked={selected.has(h.id)}
                    aria-label={t('hosts.list.selectRow', { name: h.label })}
                    tabindex="-1"
                    onclick={(e) => { e.stopPropagation(); toggle(h.id); }}
                    ondblclick={(e) => e.stopPropagation()}
                  ></button>
                </td>
                <td>
                  <span class="nm">
                    <span class="dot {statusClass(st)}" title={store.conn[h.id]?.message ?? statusText(st)}></span>
                    {#if color}<span class="hc" style="background:{color}" title={h.color ? undefined : t('hosts.list.folderColor')}></span>{/if}
                    <span class="ellipsis">{h.label}</span>
                    {#if env !== 'none'}<span class="badge {env}">{ENV_BADGE[env]}</span>{/if}
                    {#if h.favorite}<Icon name="star" size={12} class="acc" />{/if}
                  </span>
                </td>
                <td class="mono">{hostAddress(h, lib)}</td>
                <td class:inh={u.inherited} title={u.from === 'identity' ? t('hosts.list.fromIdentity', { name: u.source }) : u.from === 'folder' ? t('hosts.list.fromFolder', { name: u.source }) : undefined}>{u.user || '—'}</td>
                <td><span class="row" class:inh={a.inherited}><Icon name={a.icon} size={13} /><span class="ellipsis">{a.text}</span></span></td>
                <td>{folderPath(lib, h.folderId) || '—'}</td>
                <td>{fmtAgo(h.lastUsed)}</td>
                <td title={h.tags.length ? h.tags.join(', ') : undefined}>
                  <span class="tags">
                    {#each h.tags.slice(0, 3) as tag (tag)}<span class="tagc">{tag}</span>{/each}
                    {#if h.tags.length > 3}<span class="mut">+{h.tags.length - 3}</span>{/if}
                  </span>
                </td>
              </tr>
            {/each}
          </tbody>
        </table>
        {#if !visible.length}
          <div class="empty">
            {#if searching}
              <Icon name="search" size={22} />
              <h3>{effChip !== 'all' ? t('hosts.list.noMatchIn', { query: query.trim(), group: chips.find((c) => c.id === effChip)?.label ?? t('hosts.list.thisGroup') }) : t('hosts.list.noMatch', { query: query.trim() })}</h3>
              <p>{#each tParts('hosts.list.searchHelp') as part, i (i)}{#if part.tag}<span class="mono">{part.text}</span>{:else}{part.text}{/if}{/each}</p>
              <div class="row">
                <button class="btn sm" onclick={clearSearch}>{t('hosts.list.clearFilter')}</button>
                {#if effChip !== 'all'}<button class="btn sm" onclick={() => pickChip('all')}>{t('hosts.list.searchAll')}</button>{/if}
              </div>
            {:else if effChip === 'fav'}
              <Icon name="star" size={22} class="acc" />
              <h3>{t('hosts.list.noFavTitle')}</h3>
              <p>{t('hosts.list.noFavBody')}</p>
              <button class="btn sm" onclick={() => pickChip('all')}>{t('hosts.list.showAll')}</button>
            {:else if effChip === 'recent'}
              <Icon name="history" size={22} />
              <h3>{t('hosts.list.noRecentTitle')}</h3>
              <p>{t('hosts.list.noRecentBody')}</p>
              <button class="btn sm" onclick={() => pickChip('all')}>{t('hosts.list.showAll')}</button>
            {:else if chipFolder}
              <Icon name="folder" size={22} />
              <h3>{t('hosts.list.folderEmptyTitle', { name: chipFolder.name })}</h3>
              <p>{t('hosts.list.folderEmptyBody', { name: chipFolder.name })}</p>
              <div class="row">
                <button class="btn sm pri" onclick={newHost}><Icon name="plus" size={13} />{t('hosts.list.newHostIn', { name: chipFolder.name })}</button>
                <button class="btn sm" onclick={() => pickChip('all')}>{t('hosts.list.showAll')}</button>
              </div>
            {:else}
              <Icon name="server" size={22} />
              <h3>{t('hosts.list.nothingHere')}</h3>
              <button class="btn sm" onclick={newHost}><Icon name="plus" size={13} />{t('hosts.list.newHost')}</button>
            {/if}
          </div>
        {/if}
      </div>
    </div>

    {#if selected.size}
      {@const allFav = selectedHosts.every((h) => h.favorite)}
      {@const allArchived = selectedHosts.every((h) => h.archived)}
      <div class="bulk" role="toolbar" aria-label={t('hosts.bulk.toolbarAria')}>
        <b>{t('common.count.selected', { count: selected.size })}{#if hiddenSelected}<span class="hid" title={t('hosts.bulk.hiddenTitle')}> {t('hosts.bulk.hidden', { count: hiddenSelected })}</span>{/if}</b>
        <button class="btn pri" onclick={() => connectMany(selectedHosts)}><Icon name="term" size={15} />{t('common.actions.connect')}</button>
        <button class="btn" onclick={() => store.openGrid(selectedHosts.map((h) => h.id), t('hosts.bulk.broadcastTab', { count: selectedHosts.length }))} disabled={selectedHosts.length < 2} title={t('hosts.bulk.broadcastTitle')}>
          <Icon name="grid" size={15} />{t('hosts.bulk.broadcast')}
        </button>
        <button class="btn" onclick={() => sftpMany(selectedHosts)}><Icon name="folder" size={15} />{t('hosts.menu.openSftp')}</button>
        <button class="btn ghost" onclick={() => store.openSection('snippets', { members: selectedHosts.map((h) => h.id) })}><Icon name="bolt" size={15} />{t('hosts.bulk.runSnippet')}</button>
        <span class="sep"></span>
        <button class="btn ghost" onclick={(e) => menuAt(e.currentTarget, moveMenu(selectedHosts))}><Icon name="layers" size={15} />{t('hosts.bulk.moveToButton')}<Icon name="chevd" size={11} /></button>
        <button class="btn ghost" onclick={(e) => menuAt(e.currentTarget, envMenu(selectedHosts))}><Icon name="shieldAlert" size={15} />{t('hosts.bulk.environment')}<Icon name="chevd" size={11} /></button>
        <button class="btn ghost" onclick={(e) => menuAt(e.currentTarget, tagMenu(selectedHosts))}><Icon name="filter" size={15} />{t('hosts.bulk.tags')}<Icon name="chevd" size={11} /></button>
        <button class="btn ghost" onclick={(e) => menuAt(e.currentTarget, identityMenu(selectedHosts))}><Icon name="user" size={15} />{t('hosts.bulk.identity')}<Icon name="chevd" size={11} /></button>
        <button class="btn ghost" onclick={() => setFavorite(selectedHosts, !allFav)}><Icon name="star" size={15} />{allFav ? t('hosts.bulk.unfavorite') : t('hosts.bulk.favorite')}</button>
        <button class="btn ghost" onclick={() => archiveMany(selectedHosts, !allArchived)}><Icon name="archive" size={15} />{allArchived ? t('hosts.bulk.unarchive') : t('hosts.bulk.archive')}</button>
        <span class="grow"></span>
        <button class="btn ghost danger" onclick={() => (confirmDelete = [...selected])}><Icon name="trash" size={15} />{t('common.actions.delete')}</button>
        <button class="iconbtn" onclick={() => selected.clear()} aria-label={t('hosts.bulk.clearSelection')} title={t('hosts.bulk.clearSelection')}><Icon name="x" size={14} /></button>
      </div>
    {/if}
  {/if}
</div>

{#if showImport}
  <Modal title={t('hosts.list.importModalTitle')} icon="download" width={700} onclose={() => (showImport = false)}>
    <WelcomeImport
      onskip={() => (showImport = false)}
      skipLabel={t('common.actions.cancel')}
      finishLabel={t('common.actions.done')}
      onfinish={() => (showImport = false)}
    />
  </Modal>
{/if}

{#if showFolders}
  <HostsFolders onclose={() => (showFolders = false)} />
{/if}

{#if folderEdit}
  {@const fe = folderEdit}
  <HostsFolderEditor
    folder={fe.folder}
    parentId={fe.parentId}
    onsaved={(f) => { if (fe.moveIn?.length) moveHosts(lib.hosts.filter((h) => fe.moveIn!.includes(h.id)), f.id, f.name); }}
    onclose={() => (folderEdit = null)}
  />
{/if}

{#if confirmDelete && delHosts.length}
  <HostsConfirm
    title={t('hosts.delete.title', { count: delHosts.length, name: delHosts[0].label })}
    confirmLabel={t('hosts.delete.confirm', { count: delHosts.length })}
    typeToConfirm={delProd.length ? (delHosts.length === 1 ? delProd[0].label : t('hosts.delete.typeMany', { count: delHosts.length })) : null}
    onconfirm={() => doDelete(delHosts.map((h) => h.id))}
    oncancel={() => (confirmDelete = null)}
  >
    <ul class="dl">
      {#each delHosts.slice(0, 8) as h (h.id)}
        {@const env = store.envOf(h)}
        <li><Icon name="server" size={13} /><b>{h.label}</b><span class="mono mut">{hostAddress(h, lib)}</span>{#if env !== 'none'}<span class="badge {env}">{ENV_BADGE[env]}</span>{/if}</li>
      {/each}
      {#if delHosts.length > 8}<li class="mut">{t('hosts.delete.andMore', { count: delHosts.length - 8 })}</li>{/if}
    </ul>
    <p>{t('hosts.delete.dialogBody')}</p>
    {#if delProd.length}<p><b>{delHosts.length === 1 ? t('hosts.delete.prodOne') : t('hosts.delete.prodMany', { count: delProd.length })}</b></p>{/if}
  </HostsConfirm>
{/if}

<style>
  /* shrinks first, so longer button labels (Spanish) still fit the narrowest window */
  .page-h .acts { flex-wrap: nowrap; }
  .search { display: flex; align-items: center; gap: 7px; height: 30px; flex: 0 1 270px; min-width: 150px; padding: 0 6px 0 9px; border-radius: var(--rad-s); background: var(--inp); border: 1px solid var(--line); color: var(--muted); }
  .search:focus-within { border-color: var(--accent); box-shadow: 0 0 0 3px var(--soft); }
  .search input { flex: 1; min-width: 0; border: none; background: none; outline: none; font-size: 12.5px; color: var(--fg); user-select: text; -webkit-user-select: text; }
  .search input::placeholder { color: var(--faint); }
  .iconbtn.sm { width: 20px; height: 20px; }

  .chips button { display: inline-flex; align-items: center; gap: 6px; }
  .chips .n { font-size: 11px; opacity: 0.75; font-variant-numeric: tabular-nums; }
  .chips button.drop, .dz.drop { border-color: var(--accent); background: var(--soft); color: var(--fg); transform: scale(1.04); }
  .chips button { transition: background-color var(--t-base) var(--ease-out), color var(--t-fast), border-color var(--t-base), transform var(--t-fast) var(--ease-out); }
  .envdot { width: 7px; height: 7px; border-radius: 50%; background: var(--muted); }
  .envdot.production { background: var(--accent); }
  .envdot.staging { background: var(--warn); }
  .envdot.dev { background: var(--info); }
  .fdot { width: 8px; height: 8px; border-radius: 3px; flex: none; }

  .dropbar { display: flex; align-items: center; gap: 6px; flex-wrap: wrap; flex: none; padding: 8px 10px; border-radius: var(--rad); border: 1px dashed color-mix(in srgb, var(--accent) 45%, var(--line)); background: var(--soft2); font-size: 12px; animation: wm-rise var(--t-base) var(--ease-out); }
  .dz { display: inline-flex; align-items: center; gap: 6px; padding: 4px 10px; border-radius: 999px; border: 1px solid var(--line); background: var(--card); color: var(--fg); font-size: 12px; cursor: copy; transition: background-color var(--t-fast) var(--ease-out), border-color var(--t-fast), transform var(--t-fast) var(--ease-out); }

  .tblcard { flex: 1; min-height: 160px; }
  .tblcard > .scroll { display: flex; flex-direction: column; }
  table.tbl tbody tr { cursor: default; outline: none; }
  table.tbl tbody tr.dragging { opacity: 0.5; }
  table.tbl tbody tr:focus-visible td { box-shadow: inset 0 1px 0 var(--accent), inset 0 -1px 0 var(--accent); }
  table.tbl tbody tr.cur td:first-child { box-shadow: inset 2px 0 0 var(--accent); }
  table.tbl th:first-child, table.tbl td:first-child { padding-right: 0; }
  .sorth { display: inline-flex; align-items: center; gap: 4px; background: none; border: none; cursor: pointer; font: inherit; color: inherit; text-transform: inherit; letter-spacing: inherit; padding: 0; }
  .sorth:hover, .sorth.on { color: var(--fg); }
  .nm { display: flex; align-items: center; gap: 8px; min-width: 0; color: var(--fg); font-weight: 550; }
  .hc { width: 3px; height: 14px; border-radius: 2px; flex: none; }
  .inh { font-style: italic; opacity: 0.8; }
  .tags { display: flex; gap: 4px; align-items: center; overflow: hidden; }

  .bulk { display: flex; align-items: center; gap: 6px; padding: 8px 10px 8px 14px; border-radius: var(--rad); background: var(--soft2); border: 1px solid color-mix(in srgb, var(--accent) 35%, transparent); flex: none; font-size: 12.5px; flex-wrap: wrap; animation: wm-rise var(--t-base) var(--ease-out); }
  .bulk b { margin-right: 6px; white-space: nowrap; }
  .bulk .hid { font-weight: 450; color: var(--muted); }
  .bulk .sep { width: 1px; height: 18px; background: var(--line); margin: 0 2px; }

  .dl { list-style: none; display: flex; flex-direction: column; gap: 6px; padding: 8px 10px; border: 1px solid var(--line); border-radius: var(--rad-s); background: var(--inp); max-height: 220px; overflow: auto; }
  .dl li { display: flex; align-items: center; gap: 8px; font-size: 12.5px; }
  .dl .mono { font-size: 11.5px; }
</style>
