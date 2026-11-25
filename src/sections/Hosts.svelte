<script lang="ts">
  // Host manager: filter, chips, sortable table, multi-select bulk actions, folders, import/export.
  import { SvelteSet } from 'svelte/reactivity';
  import Icon from '../components/Icon.svelte';
  import Modal from '../components/Modal.svelte';
  import { api, copyText, pickFile } from '../lib/api';
  import { fmtAgo, store, type MenuItem } from '../lib/state.svelte';
  import type * as T from '../lib/types';
  import HostsConfirm from './parts/HostsConfirm.svelte';
  import HostsFolders from './parts/HostsFolders.svelte';
  import HostsFolderEditor from './parts/HostsFolderEditor.svelte';
  import WelcomeImport from './parts/WelcomeImport.svelte';
  import {
    ENV_BADGE,
    ENV_LABEL,
    authSummary,
    deepCopy,
    effectiveUser,
    folderById,
    folderPath,
    folderTree,
    hostAddress,
    hostMatches,
    hostsInFolder,
    plural,
    statusClass,
    statusText,
  } from './parts/HostsUtil';

  type SortKey = 'label' | 'address' | 'user' | 'auth' | 'folder' | 'lastUsed' | 'tags';
  type Chip = { id: string; label: string; n: number; icon?: string; folder?: T.Folder; env?: T.Environment };

  let query = $state('');
  let chip = $state('all');
  let sortKey = $state<SortKey>('label');
  let sortAsc = $state(true);
  const selected = new SvelteSet<string>();
  let cursor = $state<string | null>(null);
  let anchor: string | null = null;

  let filterEl: HTMLInputElement | undefined = $state();
  let tableEl: HTMLTableElement | undefined = $state();

  let showImport = $state(false);
  let showFolders = $state(false);
  let folderEdit = $state<{ folder: T.Folder | null; parentId: string | null } | null>(null);
  let confirmDelete = $state<string[] | null>(null);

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

  const chips = $derived.by((): Chip[] => {
    const out: Chip[] = [{ id: 'all', label: 'All', n: active.length }];
    const folderNames = new Set(topFolders.map((f) => f.name.toLowerCase()));
    for (const env of ['production', 'staging', 'dev'] as const) {
      const n = active.filter((h) => store.envOf(h) === env).length;
      if (n && !folderNames.has(ENV_LABEL[env].toLowerCase())) out.push({ id: `env:${env}`, label: ENV_LABEL[env], n, env });
    }
    for (const f of topFolders) out.push({ id: `folder:${f.id}`, label: f.name, n: hostsInFolder(lib, f.id).length, icon: 'folder', folder: f });
    out.push({ id: 'fav', label: 'Favorites', n: active.filter((h) => h.favorite).length, icon: 'star' });
    out.push({ id: 'recent', label: 'Recently used', n: recent.length, icon: 'history' });
    if (archived.length) out.push({ id: 'archived', label: 'Archived', n: archived.length, icon: 'archive' });
    return out;
  });
  const effChip = $derived(chips.some((c) => c.id === chip) ? chip : 'all');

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
    if (query.trim()) list = list.filter((h) => hostMatches(lib, h, query));
    const dir = sortAsc ? 1 : -1;
    return [...list].sort((a, b) => {
      const x = sortValue(a, sortKey);
      const y = sortValue(b, sortKey);
      if (x < y) return -dir;
      if (x > y) return dir;
      return a.label.localeCompare(b.label);
    });
  });

  const selectedHosts = $derived(lib.hosts.filter((h) => selected.has(h.id)));
  const allVisibleSelected = $derived(visible.length > 0 && visible.every((h) => selected.has(h.id)));

  // drop selections for hosts that no longer exist
  $effect(() => {
    const ids = new Set(lib.hosts.map((h) => h.id));
    for (const id of [...selected]) if (!ids.has(id)) selected.delete(id);
  });

  function pickChip(id: string) {
    chip = id;
    if (id === 'recent') {
      sortKey = 'lastUsed';
      sortAsc = false;
    }
  }

  function sortBy(k: SortKey) {
    if (sortKey === k) sortAsc = !sortAsc;
    else {
      sortKey = k;
      sortAsc = k !== 'lastUsed';
    }
  }

  function ariaSort(k: SortKey): 'ascending' | 'descending' | 'none' {
    return sortKey === k ? (sortAsc ? 'ascending' : 'descending') : 'none';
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
      store.connect(h.id, { companion: e.shiftKey });
    } else if (e.key === 'ArrowDown') {
      e.preventDefault();
      focusRow(visible[i + 1]?.id);
      if (e.shiftKey && visible[i + 1]) selected.add(visible[i + 1].id);
    } else if (e.key === 'ArrowUp') {
      e.preventDefault();
      if (i === 0) filterEl?.focus();
      else focusRow(visible[i - 1]?.id);
      if (e.shiftKey && visible[i - 1]) selected.add(visible[i - 1].id);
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
    if (document.querySelector('.overlay') || store.menu) return;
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
      store.connect(visible[0].id);
    }
  }

  // ------------------------------------------------------------ actions

  function menuAt(el: HTMLElement, items: MenuItem[]) {
    const r = el.getBoundingClientRect();
    store.menu = { x: r.left, y: r.bottom + 4, items };
  }

  async function saveMany(hosts: T.Host[], change: (h: T.Host) => void): Promise<number> {
    let ok = 0;
    for (const h of hosts) {
      const copy = deepCopy(h);
      change(copy);
      try {
        await api.hostSave(copy);
        ok++;
      } catch (e) {
        store.error(`${h.label} not saved`, e);
      }
    }
    return ok;
  }

  async function setFavorite(hosts: T.Host[], fav: boolean) {
    const n = await saveMany(hosts, (h) => (h.favorite = fav));
    if (n > 1) store.toast('success', fav ? `${n} hosts added to favorites` : `${n} hosts removed from favorites`);
  }

  async function moveTo(hosts: T.Host[], folderId: string | null) {
    const n = await saveMany(hosts, (h) => (h.folderId = folderId));
    if (n) store.toast('success', `Moved ${plural(n, 'host')} to ${folderId ? folderPath(lib, folderId) : 'no folder'}`);
  }

  function moveMenu(hosts: T.Host[]): MenuItem[] {
    return [
      { header: 'Move to folder' },
      { label: 'No folder', icon: 'minus', run: () => moveTo(hosts, null) },
      ...folderTree(lib).map(({ folder, depth }) => ({
        label: `${' '.repeat(depth)}${folder.name}`,
        icon: 'folder',
        run: () => moveTo(hosts, folder.id),
      })),
      { separator: true },
      { label: 'New folder…', icon: 'plus', run: () => (folderEdit = { folder: null, parentId: null }) },
    ];
  }

  async function duplicate(h: T.Host) {
    try {
      const copy = await api.hostDuplicate(h.id);
      store.hostEditor = { host: copy, isNew: false };
    } catch (e) {
      store.error('Could not duplicate the host', e);
    }
  }

  async function copyAddress(h: T.Host) {
    const u = effectiveUser(lib, h).user;
    try {
      await copyText(`${u ? `${u}@` : ''}${h.address}`);
      store.toast('success', 'Address copied', `${u ? `${u}@` : ''}${h.address}${h.port !== 22 ? ` · port ${h.port}` : ''}`);
    } catch (e) {
      store.error('Could not copy', e);
    }
  }

  function rowMenu(h: T.Host): MenuItem[] {
    return [
      { header: h.label },
      { label: 'Connect', icon: 'term', kbd: 'Enter', run: () => store.connect(h.id) },
      { label: 'Connect with files beside', icon: 'split', kbd: 'Shift Enter', run: () => store.connect(h.id, { companion: true }) },
      { label: 'Open SFTP', icon: 'folder', run: () => store.openSftp(h.id) },
      { label: 'Server stats', icon: 'chart', run: () => store.openSection('stats', { statsHost: h.id }) },
      { separator: true },
      { label: 'Edit…', icon: 'edit', run: () => store.editHost(h.id) },
      { label: 'Duplicate', icon: 'copy', run: () => duplicate(h) },
      { label: 'Copy address', icon: 'link', run: () => copyAddress(h) },
      { label: h.favorite ? 'Remove from favorites' : 'Add to favorites', icon: 'star', run: () => setFavorite([h], !h.favorite) },
      ...(h.archived ? [{ label: 'Restore from archive', icon: 'archive', run: () => saveMany([h], (x) => (x.archived = false)) }] : []),
      { separator: true },
      { label: 'Delete…', icon: 'trash', danger: true, kbd: 'Del', run: () => (confirmDelete = [h.id]) },
    ];
  }

  function folderChipMenu(f: T.Folder): MenuItem[] {
    return [
      { header: f.name },
      { label: 'New host in this folder', icon: 'plus', run: () => store.newHost({ folderId: f.id }) },
      { label: 'Rename and edit defaults…', icon: 'edit', run: () => (folderEdit = { folder: f, parentId: f.parentId }) },
      { label: 'New subfolder…', icon: 'folder', run: () => (folderEdit = { folder: null, parentId: f.id }) },
      { separator: true },
      { label: 'Manage folders…', icon: 'layers', run: () => (showFolders = true) },
    ];
  }

  function newHost() {
    const c = effChip;
    store.newHost(c.startsWith('folder:') ? { folderId: c.slice(7) } : {});
  }

  function connectMany(hosts: T.Host[]) {
    for (const h of hosts) store.connect(h.id);
  }

  async function doDelete(ids: string[]) {
    const snaps = lib.hosts.filter((h) => ids.includes(h.id)).map((h) => deepCopy(h));
    let ok = 0;
    for (const h of snaps) {
      try {
        await api.hostDelete(h.id);
        selected.delete(h.id);
        ok++;
      } catch (e) {
        store.error(`${h.label} not deleted`, e);
      }
    }
    confirmDelete = null;
    if (!ok) return;
    store.toast('success', ok === 1 ? `Deleted ${snaps[0].label}` : `Deleted ${ok} hosts`, undefined, {
      label: 'Undo',
      run: async () => {
        for (const h of snaps) await api.hostSave(h).catch((e) => store.error(`${h.label} not restored`, e));
      },
    });
  }

  async function exportHosts() {
    const path = await pickFile({ save: true, title: 'Export hosts', defaultPath: 'watermelon-hosts.json', filters: [{ name: 'JSON', extensions: ['json'] }, { name: 'CSV', extensions: ['csv'] }] });
    if (!path) return;
    try {
      const n = await api.hostsExportFile(path);
      store.toast('success', `Exported ${plural(n, 'host')}`, 'Keys, key paths and passwords are left out of the file.');
    } catch (e) {
      store.error('Export failed', e);
    }
  }

  async function importFile() {
    const path = await pickFile({ title: 'Import hosts', filters: [{ name: 'Hosts (JSON or CSV)', extensions: ['json', 'csv'] }] });
    if (!path) return;
    try {
      const n = await api.hostsImportFile(path);
      store.toast('success', n ? `Imported ${plural(n, 'host')}` : 'No new hosts in that file', 'Hosts that already exist were skipped.');
    } catch (e) {
      store.error('Import failed', e);
    }
  }

  function importMenu(e: MouseEvent) {
    menuAt(e.currentTarget as HTMLElement, [
      { label: 'From ~/.ssh/config and other apps…', icon: 'file', run: () => (showImport = true) },
      { label: 'From a file (JSON or CSV)…', icon: 'import', run: importFile },
    ]);
  }

  const delHosts = $derived(confirmDelete ? lib.hosts.filter((h) => confirmDelete!.includes(h.id)) : []);
  const delProd = $derived(delHosts.filter((h) => store.envOf(h) === 'production'));
</script>

<svelte:window onkeydown={windowKey} />

<div class="page">
  <div class="page-h">
    <h1>Hosts</h1>
    <span class="sub">{plural(active.length, 'host')} · {plural(lib.folders.length, 'folder')}</span>
    <div class="acts">
      <div class="search">
        <Icon name="search" size={14} />
        <input bind:this={filterEl} bind:value={query} placeholder="Filter hosts" aria-label="Filter hosts" onkeydown={filterKey} />
        {#if query}
          <button class="iconbtn sm" onclick={() => { query = ''; filterEl?.focus(); }} aria-label="Clear filter"><Icon name="x" size={12} /></button>
        {:else}
          <span class="kbd">/</span>
        {/if}
      </div>
      <button class="btn" onclick={importMenu}><Icon name="download" size={15} />Import<Icon name="chevd" size={12} /></button>
      <button class="btn" onclick={exportHosts} disabled={!lib.hosts.length}><Icon name="upload" size={15} />Export</button>
      <button class="btn" onclick={() => (showFolders = true)}><Icon name="folder" size={15} />Folders</button>
      <button class="btn pri" onclick={newHost}><Icon name="plus" size={15} />New host</button>
    </div>
  </div>

  {#if !lib.hosts.length}
    <div class="card grow">
      <div class="empty">
        <Icon name="server" size={30} class="acc" />
        <h3>No hosts yet</h3>
        <p>Add a server by hand, or bring in the hosts you already have in ~/.ssh/config. Nothing leaves this computer.</p>
        <div class="row">
          <button class="btn pri" onclick={() => store.newHost()}><Icon name="plus" size={15} />New host</button>
          <button class="btn" onclick={() => (showImport = true)}><Icon name="download" size={15} />Import from ~/.ssh/config</button>
        </div>
      </div>
    </div>
  {:else}
    <div class="chips" role="tablist" aria-label="Host groups">
      {#each chips as c (c.id)}
        <button
          class:on={effChip === c.id}
          role="tab"
          aria-selected={effChip === c.id}
          onclick={() => pickChip(c.id)}
          oncontextmenu={(e) => c.folder && store.openMenu(e, folderChipMenu(c.folder))}
        >
          {#if c.env}<span class="envdot {c.env}"></span>{:else if c.icon && c.id !== 'all'}<Icon name={c.icon} size={12} />{/if}
          {c.label}{#if c.n || c.id === 'all'}<span class="n">{c.n}</span>{/if}
        </button>
      {/each}
    </div>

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
                <button class="check" class:on={allVisibleSelected} role="checkbox" aria-checked={allVisibleSelected} aria-label="Select all visible hosts" onclick={toggleAllVisible}></button>
              </th>
              {#each [['label', 'Name'], ['address', 'Address'], ['user', 'User'], ['auth', 'Auth'], ['folder', 'Folder'], ['lastUsed', 'Last used'], ['tags', 'Tags']] as [k, label] (k)}
                <th aria-sort={ariaSort(k as SortKey)}>
                  <button class="sorth" class:on={sortKey === k} onclick={() => sortBy(k as SortKey)}>
                    {label}{#if sortKey === k}<Icon name={sortAsc ? 'up' : 'down'} size={11} />{/if}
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
              <tr
                data-id={h.id}
                tabindex="0"
                class:sel={selected.has(h.id)}
                class:cur={cursor === h.id}
                aria-selected={selected.has(h.id)}
                onclick={(e) => rowClick(e, h)}
                ondblclick={() => store.connect(h.id)}
                onkeydown={(e) => rowKey(e, h)}
                oncontextmenu={(e) => store.openMenu(e, rowMenu(h))}
                onfocus={() => (cursor = h.id)}
              >
                <td>
                  <button
                    class="check"
                    class:on={selected.has(h.id)}
                    role="checkbox"
                    aria-checked={selected.has(h.id)}
                    aria-label="Select {h.label}"
                    tabindex="-1"
                    onclick={(e) => { e.stopPropagation(); toggle(h.id); }}
                    ondblclick={(e) => e.stopPropagation()}
                  ></button>
                </td>
                <td>
                  <span class="nm">
                    <span class="dot {statusClass(st)}" title={store.conn[h.id]?.message ?? statusText(st)}></span>
                    {#if h.color}<span class="hc" style="background:{h.color}"></span>{/if}
                    <span class="ellipsis">{h.label}</span>
                    {#if env !== 'none'}<span class="badge {env}">{ENV_BADGE[env]}</span>{/if}
                    {#if h.favorite}<Icon name="star" size={12} class="acc" />{/if}
                  </span>
                </td>
                <td class="mono">{hostAddress(h)}</td>
                <td class:inh={u.inherited} title={u.inherited ? 'From the folder defaults' : undefined}>{u.user || '—'}</td>
                <td><span class="row" class:inh={a.inherited}><Icon name={a.icon} size={13} /><span class="ellipsis">{a.text}</span></span></td>
                <td>{folderPath(lib, h.folderId) || '—'}</td>
                <td>{fmtAgo(h.lastUsed)}</td>
                <td>
                  <span class="tags">
                    {#each h.tags.slice(0, 3) as t (t)}<span class="tagc">{t}</span>{/each}
                    {#if h.tags.length > 3}<span class="mut">+{h.tags.length - 3}</span>{/if}
                  </span>
                </td>
              </tr>
            {/each}
          </tbody>
        </table>
        {#if !visible.length}
          <div class="empty">
            <Icon name="search" size={22} />
            {#if query}
              <h3>No hosts match “{query}”</h3>
              <p>Search looks at names, addresses, users, tags, notes and folders.</p>
              <button class="btn sm" onclick={() => (query = '')}>Clear filter</button>
            {:else if effChip === 'fav'}
              <h3>No favorites yet</h3>
              <p>Right-click a host and choose “Add to favorites” to keep it here.</p>
            {:else if effChip === 'recent'}
              <h3>Nothing used recently</h3>
              <p>Hosts you connect to show up here.</p>
            {:else}
              <h3>Nothing here</h3>
              <button class="btn sm" onclick={newHost}><Icon name="plus" size={13} />New host</button>
            {/if}
          </div>
        {/if}
      </div>
    </div>

    {#if selected.size}
      {@const allFav = selectedHosts.every((h) => h.favorite)}
      <div class="bulk" role="toolbar" aria-label="Selected hosts">
        <b>{selected.size} selected</b>
        <button class="btn pri" onclick={() => connectMany(selectedHosts)}><Icon name="term" size={15} />Connect</button>
        <button class="btn" onclick={() => store.openGrid(selectedHosts.map((h) => h.id), `Broadcast · ${selectedHosts.length}`)} disabled={selectedHosts.length < 2} title="Open the hosts side by side and type into all of them">
          <Icon name="grid" size={15} />Broadcast grid
        </button>
        <button class="btn" onclick={() => selectedHosts.forEach((h) => store.openSftp(h.id))}><Icon name="folder" size={15} />Open SFTP</button>
        <button class="btn ghost" onclick={() => store.openSection('snippets', { members: selectedHosts.map((h) => h.id) })}><Icon name="bolt" size={15} />Run snippet</button>
        <button class="btn ghost" onclick={(e) => menuAt(e.currentTarget, moveMenu(selectedHosts))}><Icon name="layers" size={15} />Move to…</button>
        <button class="btn ghost" onclick={() => setFavorite(selectedHosts, !allFav)}><Icon name="star" size={15} />{allFav ? 'Unfavorite' : 'Favorite'}</button>
        <span class="grow"></span>
        <button class="btn ghost danger" onclick={() => (confirmDelete = [...selected])}><Icon name="trash" size={15} />Delete</button>
        <button class="iconbtn" onclick={() => selected.clear()} aria-label="Clear selection" title="Clear selection"><Icon name="x" size={14} /></button>
      </div>
    {/if}
  {/if}
</div>

{#if showImport}
  <Modal title="Import from ~/.ssh/config and other apps" icon="download" width={700} onclose={() => (showImport = false)}>
    <WelcomeImport
      onskip={() => (showImport = false)}
      skipLabel="Cancel"
      finishLabel="Done"
      onfinish={() => (showImport = false)}
    />
  </Modal>
{/if}

{#if showFolders}
  <HostsFolders onclose={() => (showFolders = false)} />
{/if}

{#if folderEdit}
  <HostsFolderEditor folder={folderEdit.folder} parentId={folderEdit.parentId} onclose={() => (folderEdit = null)} />
{/if}

{#if confirmDelete && delHosts.length}
  <HostsConfirm
    title={delHosts.length === 1 ? `Delete ${delHosts[0].label}?` : `Delete ${delHosts.length} hosts?`}
    confirmLabel={delHosts.length === 1 ? 'Delete host' : `Delete ${delHosts.length} hosts`}
    typeToConfirm={delProd.length ? (delHosts.length === 1 ? delProd[0].label : `delete ${delHosts.length} hosts`) : null}
    onconfirm={() => doDelete(delHosts.map((h) => h.id))}
    oncancel={() => (confirmDelete = null)}
  >
    <ul class="dl">
      {#each delHosts.slice(0, 8) as h (h.id)}
        {@const env = store.envOf(h)}
        <li><Icon name="server" size={13} /><b>{h.label}</b><span class="mono mut">{hostAddress(h)}</span>{#if env !== 'none'}<span class="badge {env}">{ENV_BADGE[env]}</span>{/if}</li>
      {/each}
      {#if delHosts.length > 8}<li class="mut">and {delHosts.length - 8} more</li>{/if}
    </ul>
    <p>Their saved tunnels, saved password and command history are removed too. Hosts that jump through them lose that hop.</p>
    {#if delProd.length}<p><b>{delProd.length === 1 ? 'This is a production host.' : `${delProd.length} of them are production hosts.`}</b></p>{/if}
  </HostsConfirm>
{/if}

<style>
  .search { display: flex; align-items: center; gap: 7px; height: 30px; width: 230px; padding: 0 6px 0 9px; border-radius: var(--rad-s); background: var(--inp); border: 1px solid var(--line); color: var(--muted); }
  .search:focus-within { border-color: var(--accent); box-shadow: 0 0 0 3px var(--soft); }
  .search input { flex: 1; min-width: 0; border: none; background: none; outline: none; font-size: 12.5px; color: var(--fg); user-select: text; -webkit-user-select: text; }
  .search input::placeholder { color: var(--faint); }
  .iconbtn.sm { width: 20px; height: 20px; }

  .chips button { display: inline-flex; align-items: center; gap: 6px; }
  .chips .n { font-size: 11px; opacity: 0.75; font-variant-numeric: tabular-nums; }
  .envdot { width: 7px; height: 7px; border-radius: 50%; background: var(--muted); }
  .envdot.production { background: var(--accent); }
  .envdot.staging { background: var(--warn); }
  .envdot.dev { background: var(--info); }

  .tblcard { flex: 1; min-height: 160px; }
  .tblcard > .scroll { display: flex; flex-direction: column; }
  table.tbl tbody tr { cursor: default; outline: none; }
  table.tbl tbody tr:focus-visible td { box-shadow: inset 0 1px 0 var(--accent), inset 0 -1px 0 var(--accent); }
  table.tbl tbody tr.cur td:first-child { box-shadow: inset 2px 0 0 var(--accent); }
  table.tbl th:first-child, table.tbl td:first-child { padding-right: 0; }
  .sorth { display: inline-flex; align-items: center; gap: 4px; background: none; border: none; cursor: pointer; font: inherit; color: inherit; text-transform: inherit; letter-spacing: inherit; padding: 0; }
  .sorth:hover, .sorth.on { color: var(--fg); }
  .nm { display: flex; align-items: center; gap: 8px; min-width: 0; color: var(--fg); font-weight: 550; }
  .hc { width: 3px; height: 14px; border-radius: 2px; flex: none; }
  .inh { font-style: italic; opacity: 0.8; }
  .tags { display: flex; gap: 4px; align-items: center; overflow: hidden; }

  .bulk { display: flex; align-items: center; gap: 8px; padding: 8px 10px 8px 14px; border-radius: var(--rad); background: var(--soft2); border: 1px solid color-mix(in srgb, var(--accent) 35%, transparent); flex: none; font-size: 12.5px; flex-wrap: wrap; }
  .bulk b { margin-right: 6px; }

  .dl { list-style: none; display: flex; flex-direction: column; gap: 6px; padding: 8px 10px; border: 1px solid var(--line); border-radius: var(--rad-s); background: var(--inp); max-height: 220px; overflow: auto; }
  .dl li { display: flex; align-items: center; gap: 8px; font-size: 12.5px; }
  .dl .mono { font-size: 11.5px; }
</style>
