<script lang="ts">
  import Icon from './Icon.svelte';
  import { api, copyText } from '../lib/api';
  import { store, SECTIONS, type MenuItem } from '../lib/state.svelte';
  import type { Folder, Host } from '../lib/types';
  import { reveal } from '../lib/motion';

  let collapsed = $state<Record<string, boolean>>(JSON.parse(localStorage.getItem('wm.collapsed') ?? '{}'));
  let dragHost = $state<string | null>(null);
  let dropTarget = $state<string | null>(null);

  const lib = $derived(store.library);
  const visible = $derived(lib.hosts.filter((h) => !h.archived));
  const favorites = $derived(visible.filter((h) => h.favorite));
  const rootFolders = $derived(lib.folders.filter((f) => !f.parentId || !lib.folders.some((x) => x.id === f.parentId)).sort((a, b) => a.name.localeCompare(b.name)));
  const loose = $derived(visible.filter((h) => !h.folderId || !lib.folders.some((f) => f.id === h.folderId)).sort((a, b) => a.label.localeCompare(b.label)));

  function toggle(id: string) {
    collapsed[id] = !collapsed[id];
    localStorage.setItem('wm.collapsed', JSON.stringify(collapsed));
  }

  function children(f: Folder) {
    return lib.folders.filter((x) => x.parentId === f.id).sort((a, b) => a.name.localeCompare(b.name));
  }
  function hostsIn(f: Folder) {
    return visible.filter((h) => h.folderId === f.id).sort((a, b) => a.label.localeCompare(b.label));
  }
  function count(f: Folder): number {
    return hostsIn(f).length + children(f).reduce((n, c) => n + count(c), 0);
  }

  function status(h: Host): string {
    const s = store.conn[h.id]?.state;
    if (s === 'connected') return '';
    if (s === 'connecting' || s === 'authenticating' || s === 'reconnecting') return 'warn';
    if (s === 'failed') return 'bad';
    return 'off';
  }

  function latency(h: Host): string {
    const d = store.details[h.id];
    return store.conn[h.id]?.state === 'connected' && d?.latencyMs ? `${d.latencyMs} ms` : '';
  }

  function hostMenu(e: MouseEvent, h: Host) {
    const items: MenuItem[] = [
      { label: 'Connect', icon: 'term', run: () => store.connect(h.id) },
      { label: 'Connect with files beside', icon: 'split', run: () => store.connect(h.id, { companion: true }) },
      { label: 'Open SFTP', icon: 'folder', run: () => store.openSftp(h.id) },
      { label: 'Server stats', icon: 'chart', run: () => store.openSection('stats', { statsHost: h.id }) },
      { separator: true },
      { label: 'Edit…', icon: 'edit', run: () => store.editHost(h.id) },
      { label: 'Duplicate', icon: 'copy', run: () => api.hostDuplicate(h.id).catch((er) => store.error('Could not duplicate', er)) },
      { label: h.favorite ? 'Remove from favorites' : 'Add to favorites', icon: 'star', run: () => api.hostSave({ ...h, favorite: !h.favorite }).catch((er) => store.error('Could not save', er)) },
      { label: 'Copy address', icon: 'copy', run: () => copyText(`${h.user ? h.user + '@' : ''}${h.address}${h.port !== 22 ? ':' + h.port : ''}`) },
    ];
    if (store.conn[h.id]?.state === 'connected') items.push({ separator: true }, { label: 'Disconnect', icon: 'logout', run: () => api.connectionClose(h.id) });
    store.openMenu(e, items);
  }

  function folderMenu(e: MouseEvent, f: Folder) {
    store.openMenu(e, [
      { label: 'New host here', icon: 'plus', run: () => store.newHost({ folderId: f.id }) },
      { label: 'Connect to all (broadcast)', icon: 'cast', run: () => store.openGrid(hostsIn(f).map((h) => h.id), f.name), disabled: !hostsIn(f).length },
      { separator: true },
      { label: 'Manage folders…', icon: 'folder', run: () => store.openSection('hosts') },
    ]);
  }

  async function dropOn(folderId: string | null) {
    const id = dragHost;
    dragHost = null;
    dropTarget = null;
    if (!id) return;
    const h = store.hostById(id);
    if (!h || h.folderId === folderId) return;
    await api.hostSave({ ...h, folderId }).catch((er) => store.error('Could not move the host', er));
  }
</script>

{#snippet hostRow(h: Host, inset: number)}
  {@const env = store.envOf(h)}
  {@const active = store.activeTab?.hostId === h.id}
  <button
    class="host"
    class:on={active}
    style="padding-left:{8 + inset}px"
    draggable="true"
    ondragstart={(e) => { dragHost = h.id; e.dataTransfer?.setData('text/plain', h.address); }}
    ondragend={() => { dragHost = null; dropTarget = null; }}
    onclick={() => store.connect(h.id)}
    oncontextmenu={(e) => hostMenu(e, h)}
    title="{h.user ? h.user + '@' : ''}{h.address}"
  >
    <span class="dot {status(h)}"></span>
    <span class="grow ellipsis">{h.label}</span>
    {#if latency(h)}<span class="lat">{latency(h)}</span>{:else if env === 'production'}<span class="badge production">prod</span>{/if}
  </button>
{/snippet}

{#snippet folderTree(f: Folder, depth: number)}
  <div
    class="fold"
    class:drop={dropTarget === f.id}
    role="treeitem"
    tabindex="-1"
    aria-selected="false"
    aria-expanded={!collapsed[f.id]}
    style="padding-left:{6 + depth * 14}px"
    ondragover={(e) => { if (dragHost) { e.preventDefault(); dropTarget = f.id; } }}
    ondragleave={() => { if (dropTarget === f.id) dropTarget = null; }}
    ondrop={(e) => { e.preventDefault(); dropOn(f.id); }}
    oncontextmenu={(e) => folderMenu(e, f)}
  >
    <button class="foldbtn" onclick={() => toggle(f.id)}>
      <span class="chv" class:open={!collapsed[f.id]}><Icon name="chev" size={13} /></span>
      <span class="grow ellipsis">{f.name}</span>
      <span class="cnt">{count(f)}</span>
    </button>
  </div>
  {#if !collapsed[f.id]}
    <div class="branch" transition:reveal>
      {#each children(f) as c (c.id)}{@render folderTree(c, depth + 1)}{/each}
      {#each hostsIn(f) as h (h.id)}{@render hostRow(h, 18 + depth * 14)}{/each}
    </div>
  {/if}
{/snippet}

<aside class="side">
  <div class="top">
    <button class="btn pri wide" onclick={() => store.newHost()}><Icon name="plus" size={15} />New host</button>
    <button class="btn icon" title="New local terminal" onclick={() => store.openLocal()}><Icon name="term" size={15} /></button>
  </div>
  <div class="tree scroll" role="tree" aria-label="Hosts">
    {#if favorites.length}
      <div class="sec">Favorites</div>
      {#each favorites as h (h.id)}{@render hostRow(h, 0)}{/each}
    {/if}
    {#if rootFolders.length || loose.length}
      <div class="sec">Hosts</div>
    {/if}
    {#each rootFolders as f (f.id)}{@render folderTree(f, 0)}{/each}
    <div
      class="loose"
      class:drop={dropTarget === 'root'}
      role="group"
      ondragover={(e) => { if (dragHost) { e.preventDefault(); dropTarget = 'root'; } }}
      ondrop={(e) => { e.preventDefault(); dropOn(null); }}
    >
      {#each loose as h (h.id)}{@render hostRow(h, 0)}{/each}
    </div>
    {#if !lib.hosts.length}
      <div class="hint">No hosts yet. Add one, or import your ~/.ssh/config from <button class="link" onclick={() => store.openSection('hosts')}>Hosts</button>.</div>
    {/if}
  </div>
  <div class="foot">
    {#each SECTIONS as s (s.id)}
      {@const badge = s.id === 'transfers' ? store.transfers.filter((t) => t.state === 'running' || t.state === 'queued').length : s.id === 'tunnels' ? Object.values(store.tunnelStatus).filter((t) => t.status === 'running').length : s.id === 'agents' ? store.agents.filter((a) => a.state === 'waiting').length : 0}
      <button class="nav" class:on={store.activeTab?.kind === 'section' && store.activeTab.section === s.id} title={s.label} onclick={() => store.openSection(s.id)}>
        <Icon name={s.icon} size={16} />
        {#if badge}<i class:warn={s.id === 'agents'}>{badge}</i>{/if}
      </button>
    {/each}
  </div>
</aside>

<style>
  .side { width: 240px; flex: none; background: var(--panel); border-right: 1px solid var(--line); display: flex; flex-direction: column; min-height: 0; }
  .top { display: flex; gap: 6px; padding: 12px 10px 6px; }
  .wide { flex: 1; }
  .tree { flex: 1; padding: 0 8px 10px; }
  .sec { font-size: 10.5px; font-weight: 650; letter-spacing: 0.08em; text-transform: uppercase; color: var(--muted); padding: 14px 8px 6px; }
  .host { display: flex; align-items: center; gap: 9px; width: 100%; padding: 5px 8px; border-radius: 6px; white-space: nowrap; color: var(--fg); font-size: 13px; background: none; border: none; cursor: pointer; text-align: left; transition: background-color var(--t-fast) var(--ease-out); }
  .host:hover { background: color-mix(in srgb, var(--fg) 5%, transparent); }
  .host.on { background: var(--soft); }
  .lat { color: var(--muted); font-size: 11.5px; font-variant-numeric: tabular-nums; }
  .fold { border-radius: 6px; transition: background-color var(--t-base) var(--ease-out); }
  .chv { display: inline-grid; place-items: center; transition: transform var(--t-base) var(--ease-out); }
  .chv.open { transform: rotate(90deg); }
  .fold.drop, .loose.drop { background: var(--soft); }
  .foldbtn { display: flex; align-items: center; gap: 7px; width: 100%; padding: 5px 4px; color: var(--muted); font-weight: 550; font-size: 12.5px; background: none; border: none; cursor: pointer; text-align: left; transition: color var(--t-fast); }
  .foldbtn:hover { color: var(--fg); }
  .cnt { font-size: 11px; color: var(--faint); }
  .loose { min-height: 8px; border-radius: 6px; transition: background-color var(--t-base) var(--ease-out); }
  .hint { color: var(--muted); font-size: 12px; padding: 10px 8px; }
  .link { background: none; border: none; color: var(--accent); cursor: pointer; padding: 0; font-size: 12px; }
  .foot { display: grid; grid-template-columns: repeat(10, minmax(0, 1fr)); gap: 0; padding: 8px 6px; border-top: 1px solid var(--line); }
  .nav { position: relative; width: 100%; height: 26px; display: grid; place-items: center; color: var(--muted); background: none; border: none; cursor: pointer; border-radius: 6px; transition: color var(--t-fast) var(--ease-out), transform var(--t-fast) var(--ease-out); }
  .nav:active { transform: scale(0.9); }
  .nav:hover { color: var(--fg); }
  .nav.on { color: var(--accent); }
  .nav i { position: absolute; top: -2px; right: -5px; min-width: 14px; height: 14px; padding: 0 3px; border-radius: 7px; background: var(--accent); color: var(--accent-fg); font: 700 9px/14px var(--ui); font-style: normal; text-align: center; animation: wm-badge var(--t-slow) var(--ease-spring); }
  .nav i.warn { background: var(--warn); color: #1b1b1b; }
</style>
