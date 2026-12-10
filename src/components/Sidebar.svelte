<script lang="ts">
  // Host tree (favorites, folders, loose hosts) with a field-search filter, keyboard
  // navigation, drag & drop for hosts and folders, and a compact icon rail.
  import Icon from './Icon.svelte';
  import { api } from '../lib/api';
  import { profileKey, store, SECTIONS, type MenuItem } from '../lib/state.svelte';
  import type { Folder, Host } from '../lib/types';
  import { reveal } from '../lib/motion';
  import { binding, pretty } from '../lib/keys';
  import { t, tParts } from '../lib/i18n.svelte';
  import HostsFolderEditor from '../sections/parts/HostsFolderEditor.svelte';
  import { DRAG_FOLDER, confirmDeleteHosts, dragHasFolder, dragHasHosts, droppedHosts, hostMenu, moveHosts, startHostDrag } from '../sections/parts/HostsActions';
  import { folderPath, folderSubtree, hostColor, hostScore, isEmptyQuery, matchesQuery, parseHostQuery, queryHint, safeColor, statusClass, userAtHost } from '../sections/parts/HostsUtil';

  let collapsed = $state<Record<string, boolean>>(loadCollapsed());
  let query = $state('');
  let filterEl: HTMLInputElement | undefined = $state();
  let treeEl: HTMLDivElement | undefined = $state();
  /** The row that keeps Tab focus in the tree (roving tabindex). */
  let focusKey = $state<string | null>(null);

  let dragFolder = $state<string | null>(null);
  let dropTarget = $state<string | null>(null);
  let expandTimer: ReturnType<typeof setTimeout> | undefined;
  let folderEdit = $state<{ folder: Folder | null; parentId: string | null } | null>(null);

  const compact = $derived(!!store.settings?.sidebarCollapsed);
  const lib = $derived(store.library);
  const byLabel = (a: Host, b: Host) => a.label.localeCompare(b.label);
  const byName = (a: Folder, b: Folder) => a.name.localeCompare(b.name);
  const visible = $derived(lib.hosts.filter((h) => !h.archived));
  const folderIds = $derived(new Set(lib.folders.map((f) => f.id)));
  const favorites = $derived(visible.filter((h) => h.favorite).sort(byLabel));
  const rootFolders = $derived(lib.folders.filter((f) => !f.parentId || !folderIds.has(f.parentId)).sort(byName));
  const loose = $derived(visible.filter((h) => !h.folderId || !folderIds.has(h.folderId)).sort(byLabel));

  /** folder id → subfolders, and folder id → hosts directly inside (each sorted once). */
  const childMap = $derived.by(() => {
    const m = new Map<string, Folder[]>();
    for (const f of lib.folders) if (f.parentId && folderIds.has(f.parentId)) m.set(f.parentId, [...(m.get(f.parentId) ?? []), f]);
    for (const list of m.values()) list.sort(byName);
    return m;
  });
  const hostMap = $derived.by(() => {
    const m = new Map<string, Host[]>();
    for (const h of visible) if (h.folderId && folderIds.has(h.folderId)) m.set(h.folderId, [...(m.get(h.folderId) ?? []), h]);
    for (const list of m.values()) list.sort(byLabel);
    return m;
  });
  /** folder id → hosts inside it and all its subfolders, counted in one pass. */
  const counts = $derived.by(() => {
    const parent = new Map(lib.folders.map((f) => [f.id, f.parentId]));
    const m = new Map<string, number>();
    for (const h of visible) {
      let f: string | null | undefined = h.folderId;
      for (let i = 0; f && folderIds.has(f) && i < 32; i++) {
        m.set(f, (m.get(f) ?? 0) + 1);
        f = parent.get(f);
      }
    }
    return m;
  });

  const children = (f: Folder) => childMap.get(f.id) ?? [];
  const hostsIn = (f: Folder) => hostMap.get(f.id) ?? [];

  // ------------------------------------------------------------ search

  const pq = $derived(parseHostQuery(query));
  const searching = $derived(!compact && !isEmptyQuery(pq));
  const results = $derived.by(() => {
    if (!searching) return [];
    const now = Date.now();
    const ctx = { connected: (h: Host) => store.conn[h.id]?.state === 'connected' };
    return visible
      .filter((h) => matchesQuery(lib, h, pq, ctx))
      .map((h) => ({ h, s: hostScore(lib, h, pq) + (h.favorite ? 6 : 0) + (h.lastUsed ? Math.max(0, 20 - (now - h.lastUsed) / 86_400_000) : 0) }))
      .sort((a, b) => b.s - a.s || byLabel(a.h, b.h))
      .slice(0, 80)
      .map((x) => x.h);
  });

  // ------------------------------------------------------------ keyboard navigation

  /** Keys of the rows on screen, in order; the first one takes Tab when nothing else has. */
  const navKeys = $derived.by(() => {
    const out: string[] = [];
    if (compact) {
      for (const h of favorites) out.push(`cfav:${h.id}`);
      for (const f of rootFolders) out.push(`cf:${f.id}`);
      for (const h of loose) out.push(`cl:${h.id}`);
      return out;
    }
    if (searching) return results.map((h) => `r:${h.id}`);
    for (const h of favorites) out.push(`fav:${h.id}`);
    const walk = (f: Folder, depth: number) => {
      out.push(`f:${f.id}`);
      if (collapsed[f.id] || depth > 30) return;
      for (const c of children(f)) walk(c, depth + 1);
      for (const h of hostsIn(f)) out.push(`h:${h.id}`);
    };
    for (const f of rootFolders) walk(f, 0);
    for (const h of loose) out.push(`h:${h.id}`);
    return out;
  });
  const rovingKey = $derived(focusKey && navKeys.includes(focusKey) ? focusKey : (navKeys[0] ?? null));
  const tabFor = (key: string) => (rovingKey === key ? 0 : -1);

  function navEls(): HTMLElement[] {
    return treeEl ? [...treeEl.querySelectorAll<HTMLElement>('[data-nav]')] : [];
  }

  function focusNav(el: HTMLElement | null | undefined) {
    if (!el) return;
    focusKey = el.dataset.nav ?? null;
    el.focus();
    el.scrollIntoView({ block: 'nearest' });
  }

  function rowKey(e: KeyboardEvent) {
    const cur = e.currentTarget as HTMLElement;
    const items = navEls();
    const i = items.indexOf(cur);
    const kind = cur.dataset.kind;
    const id = cur.dataset.id ?? '';
    switch (e.key) {
      case 'ArrowDown':
        focusNav(items[i + 1]);
        break;
      case 'ArrowUp':
        if (i <= 0 && !compact) filterEl?.focus();
        else focusNav(items[i - 1]);
        break;
      case 'Home':
        focusNav(items[0]);
        break;
      case 'End':
        focusNav(items[items.length - 1]);
        break;
      case 'ArrowRight':
        if (kind === 'folder' && !compact) {
          if (collapsed[id]) toggle(id);
          else if (items[i + 1]?.dataset.parent === `f:${id}`) focusNav(items[i + 1]);
        } else if (kind === 'folder') railFolderMenu(cur, id);
        else return;
        break;
      case 'ArrowLeft':
        if (kind === 'folder' && !compact && !collapsed[id]) toggle(id);
        else if (cur.dataset.parent) focusNav(treeEl?.querySelector<HTMLElement>(`[data-nav="${CSS.escape(cur.dataset.parent)}"]`));
        else return;
        break;
      case 'Enter':
      case ' ':
        if (kind === 'host') {
          if (e.key === ' ') return;
          store.connect(id, { fresh: e.ctrlKey || e.metaKey, companion: e.shiftKey });
        } else if (compact) railFolderMenu(cur, id);
        else toggle(id);
        break;
      case 'Delete':
        if (kind !== 'host') return;
        confirmDeleteHosts([id]);
        break;
      case 'ContextMenu':
      case 'F10':
        if (e.key === 'F10' && !e.shiftKey) return;
        menuAtEl(cur, kind === 'host' ? hostItems(id) : folderItems(id));
        break;
      default:
        return;
    }
    e.preventDefault();
    e.stopPropagation();
  }

  function filterKey(e: KeyboardEvent) {
    if (e.key === 'Escape') {
      if (query) query = '';
      else filterEl?.blur();
      e.stopPropagation();
    } else if (e.key === 'ArrowDown') {
      e.preventDefault();
      focusNav(navEls()[0]);
    } else if (e.key === 'Enter' && results.length) {
      e.preventDefault();
      store.connect(results[0].id, { fresh: e.ctrlKey || e.metaKey, companion: e.shiftKey });
    }
  }

  // ------------------------------------------------------------ actions

  function loadCollapsed(): Record<string, boolean> {
    try {
      return JSON.parse(localStorage.getItem(profileKey('collapsed')) ?? '{}');
    } catch {
      return {};
    }
  }

  function toggle(id: string, open?: boolean) {
    collapsed[id] = open === undefined ? !collapsed[id] : !open;
    localStorage.setItem(profileKey('collapsed'), JSON.stringify(collapsed));
  }

  function setCompact(on: boolean) {
    store.patchSettings((s) => (s.sidebarCollapsed = on));
  }

  function hostClick(e: MouseEvent, h: Host) {
    store.connect(h.id, { fresh: e.ctrlKey || e.metaKey, companion: e.shiftKey });
  }

  function hostAux(e: MouseEvent, h: Host) {
    if (e.button !== 1) return;
    e.preventDefault();
    store.connect(h.id, { fresh: true });
  }

  function latency(h: Host): string {
    const d = store.details[h.id];
    return store.conn[h.id]?.state === 'connected' && d?.latencyMs ? `${d.latencyMs} ms` : '';
  }

  function hostItems(id: string): MenuItem[] {
    const h = store.hostById(id);
    return h ? hostMenu(h) : [];
  }

  function allHostsUnder(f: Folder): Host[] {
    const ids = folderSubtree(lib, f.id);
    return visible.filter((h) => h.folderId && ids.has(h.folderId)).sort(byLabel);
  }

  function folderItems(id: string): MenuItem[] {
    const f = lib.folders.find((x) => x.id === id);
    if (!f) return [];
    const all = allHostsUnder(f);
    const nested = !!f.parentId && folderIds.has(f.parentId);
    return [
      { header: f.name },
      { label: t('app.sidebar.newHostHere'), icon: 'plus', run: () => store.newHost({ folderId: f.id }) },
      { label: t('app.sidebar.newSubfolder'), icon: 'folder', run: () => (folderEdit = { folder: null, parentId: f.id }) },
      { label: t('app.sidebar.editFolder'), icon: 'edit', run: () => (folderEdit = { folder: f, parentId: f.parentId }) },
      ...(nested ? [{ label: t('app.sidebar.moveTop'), icon: 'up', run: () => reparent(f.id, null) }] : []),
      { separator: true },
      { label: all.length ? t('app.sidebar.connectAllCount', { count: all.length }) : t('app.sidebar.connectAll'), icon: 'cast', disabled: !all.length, run: () => store.openGrid(all.map((h) => h.id), f.name) },
      { label: t('app.sidebar.showInHosts'), icon: 'server', run: () => store.openSection('hosts', { path: `folder:${f.id}` }) },
      { label: t('app.sidebar.manageFolders'), icon: 'layers', run: () => store.openSection('hosts', { path: 'folders' }) },
    ];
  }

  function menuAtEl(el: HTMLElement, items: MenuItem[]) {
    if (!items.length) return;
    const r = el.getBoundingClientRect();
    store.menu = compact ? { x: r.right + 6, y: r.top, items } : { x: r.left + 24, y: r.bottom + 2, items };
  }

  /** Compact rail: a folder opens a menu with its hosts. */
  function railFolderMenu(el: HTMLElement, id: string) {
    const f = lib.folders.find((x) => x.id === id);
    if (!f) return;
    const items: MenuItem[] = [{ header: `${f.name} · ${counts.get(f.id) ?? 0}` }];
    const add = (folder: Folder, depth: number) => {
      if (depth > 0) items.push({ header: folderPath(lib, folder.id) });
      for (const h of hostsIn(folder)) {
        if (items.length > 48) return;
        items.push({ label: h.label, icon: store.conn[h.id]?.state === 'connected' ? 'dot' : 'server', run: () => store.connect(h.id) });
      }
      for (const c of children(folder)) if (depth < 6) add(c, depth + 1);
    };
    add(f, 0);
    if (items.length === 1) items.push({ label: t('app.sidebar.noHostsYet'), icon: 'info', disabled: true });
    items.push({ separator: true }, ...folderItems(id).slice(1, 3), { label: t('app.expandSidebar'), icon: 'sidebar', run: () => setCompact(false) });
    menuAtEl(el, items);
  }

  /** "PA" for prod-api, "W02" for web-02: short enough for the rail. */
  function initials(label: string): string {
    const t = label.trim();
    if (!t) return '?';
    const digits = /(\d+)$/.exec(t)?.[1];
    const words = t.replace(/\d+$/, '').split(/[\s._\-/]+/).filter(Boolean);
    const first = (words[0]?.[0] ?? t[0]).toUpperCase();
    if (digits) return first + digits.slice(-2);
    return (first + (words[1]?.[0] ?? words[0]?.[1] ?? '')).toUpperCase();
  }

  // ------------------------------------------------------------ drag & drop

  function canReparent(dragId: string | null, target: string | null): boolean {
    if (!dragId) return false;
    const f = lib.folders.find((x) => x.id === dragId);
    if (!f) return false;
    if (target === null) return !!f.parentId && folderIds.has(f.parentId);
    return target !== dragId && !folderSubtree(lib, dragId).has(target) && f.parentId !== target;
  }

  function accepts(e: DragEvent, target: string | null): boolean {
    if (dragHasHosts(e)) return true;
    return dragHasFolder(e) && canReparent(dragFolder, target);
  }

  function over(e: DragEvent, target: string | null) {
    const ok = accepts(e, target);
    // only the innermost block under the pointer counts: a folder dropped on its own
    // parent must not fall through to the grandparent
    if (ok || dragHasFolder(e)) e.stopPropagation();
    if (!ok) {
      if (dropTarget === (target ?? 'root')) dropTarget = null;
      return;
    }
    e.preventDefault();
    if (e.dataTransfer) e.dataTransfer.dropEffect = 'move';
    const key = target ?? 'root';
    if (dropTarget !== key) {
      dropTarget = key;
      clearTimeout(expandTimer);
      // hovering a closed folder opens it, so a host can go deeper
      if (target && collapsed[target]) expandTimer = setTimeout(() => dropTarget === target && toggle(target, true), 650);
    }
  }

  function leave(e: DragEvent, target: string | null) {
    const to = e.relatedTarget as Node | null;
    if (to && (e.currentTarget as HTMLElement).contains(to)) return;
    if (dropTarget === (target ?? 'root')) {
      dropTarget = null;
      clearTimeout(expandTimer);
    }
  }

  function dragDone() {
    dragFolder = null;
    dropTarget = null;
    clearTimeout(expandTimer);
  }

  async function drop(e: DragEvent, target: string | null) {
    e.stopPropagation();
    if (!accepts(e, target)) return;
    e.preventDefault();
    const folderId = e.dataTransfer?.getData(DRAG_FOLDER) || dragFolder;
    const hostIds = droppedHosts(e);
    dragDone();
    if (hostIds.length) {
      const f = target ? lib.folders.find((x) => x.id === target) : undefined;
      await moveHosts(lib.hosts.filter((h) => hostIds.includes(h.id)), target, f?.name);
    } else if (folderId) {
      await reparent(folderId, target);
    }
  }

  function folderDragStart(e: DragEvent, f: Folder) {
    if (!e.dataTransfer) return;
    e.stopPropagation();
    e.dataTransfer.effectAllowed = 'move';
    e.dataTransfer.setData(DRAG_FOLDER, f.id);
    e.dataTransfer.setData('text/plain', f.name);
    dragFolder = f.id;
  }

  async function reparent(id: string, parentId: string | null) {
    const f = lib.folders.find((x) => x.id === id);
    if (!f || (f.parentId ?? null) === parentId) return;
    if (parentId && folderSubtree(lib, id).has(parentId)) {
      store.toast('warning', t('app.sidebar.cantNest', { folder: f.name }), t('app.sidebar.cantNestBody'));
      return;
    }
    const before = f.parentId;
    const to = parentId ? lib.folders.find((x) => x.id === parentId) : undefined;
    try {
      await api.folderSave({ ...$state.snapshot(f), parentId } as Folder);
      if (parentId) toggle(parentId, true);
      store.toast('success', to ? t('app.sidebar.movedInto', { folder: f.name, target: to.name }) : t('app.sidebar.movedTop', { folder: f.name }), undefined, {
        label: t('common.actions.undo'),
        run: () => {
          const now = store.library.folders.find((x) => x.id === id);
          if (now) api.folderSave({ ...$state.snapshot(now), parentId: before } as Folder).catch((er) => store.error(t('app.sidebar.notUndone'), er));
        },
      });
    } catch (er) {
      store.error(t('app.sidebar.notMoved'), er);
    }
  }
</script>

<!-- A translated hint: <b> in the message is the link, <code> a search token. -->
{#snippet withLink(k: string, onclick: () => void)}
  {#each tParts(k) as part, i (i)}{#if part.tag === 'b'}<button class="link" {onclick}>{part.text}</button>{:else if part.tag}<span class="mono">{part.text}</span>{:else}{part.text}{/if}{/each}
{/snippet}

{#snippet hostRow(h: Host, key: string, inset: number, parent: string | null)}
  {@const env = store.envOf(h)}
  {@const color = hostColor(lib, h)}
  {@const lat = latency(h)}
  <div
    class="host"
    class:on={store.activeTab?.hostId === h.id}
    style="padding-left:{8 + inset}px"
    role="treeitem"
    aria-selected={store.activeTab?.hostId === h.id}
    tabindex={tabFor(key)}
    data-nav={key}
    data-kind="host"
    data-id={h.id}
    data-parent={parent}
    draggable="true"
    ondragstart={(e) => startHostDrag(e, [h.id])}
    ondragend={dragDone}
    onclick={(e) => hostClick(e, h)}
    onauxclick={(e) => hostAux(e, h)}
    onmousedown={(e) => e.button === 1 && e.preventDefault()}
    onkeydown={rowKey}
    onfocus={() => (focusKey = key)}
    oncontextmenu={(e) => store.openMenu(e, hostMenu(h))}
    title={t('app.sidebar.hostTitle', { target: userAtHost(lib, h) })}
  >
    <span class="dot {statusClass(store.conn[h.id]?.state)}"></span>
    {#if color}<span class="hc" style="background:{color}"></span>{/if}
    <span class="grow ellipsis">{h.label}</span>
    {#if lat}<span class="lat">{lat}</span>{:else if env === 'production'}<span class="badge production">prod</span>{/if}
  </div>
{/snippet}

{#snippet folderNode(f: Folder, depth: number, parent: string | null)}
  {@const open = !collapsed[f.id]}
  <div
    class="fblock"
    class:drop={dropTarget === f.id}
    role="group"
    aria-label={f.name}
    ondragover={(e) => over(e, f.id)}
    ondragleave={(e) => leave(e, f.id)}
    ondrop={(e) => drop(e, f.id)}
  >
    <div
      class="fold"
      class:dragging={dragFolder === f.id}
      style="padding-left:{4 + depth * 14}px"
      role="treeitem"
      aria-selected="false"
      aria-expanded={open}
      tabindex={tabFor(`f:${f.id}`)}
      data-nav="f:{f.id}"
      data-kind="folder"
      data-id={f.id}
      data-parent={parent}
      draggable="true"
      ondragstart={(e) => folderDragStart(e, f)}
      ondragend={dragDone}
      onclick={() => toggle(f.id)}
      onkeydown={rowKey}
      onfocus={() => (focusKey = `f:${f.id}`)}
      oncontextmenu={(e) => store.openMenu(e, folderItems(f.id))}
    >
      <span class="chv" class:open><Icon name="chev" size={13} /></span>
      {#if safeColor(f.defaults.color)}<span class="fdot" style="background:{safeColor(f.defaults.color)}"></span>{/if}
      <span class="grow ellipsis">{f.name}</span>
      <span class="cnt">{counts.get(f.id) ?? 0}</span>
    </div>
    {#if open}
      <div class="branch" role="group" transition:reveal>
        {#each children(f) as c (c.id)}{@render folderNode(c, depth + 1, `f:${f.id}`)}{/each}
        {#each hostsIn(f) as h (h.id)}{@render hostRow(h, `h:${h.id}`, 18 + depth * 14, `f:${f.id}`)}{/each}
      </div>
    {/if}
  </div>
{/snippet}

{#snippet railHost(h: Host, key: string)}
  {@const color = hostColor(lib, h)}
  {@const env = store.envOf(h)}
  <div
    class="rh"
    class:on={store.activeTab?.hostId === h.id}
    class:prod={env === 'production'}
    style={color ? `--hc:${color}` : ''}
    role="treeitem"
    aria-selected={store.activeTab?.hostId === h.id}
    aria-label={h.label}
    tabindex={tabFor(key)}
    data-nav={key}
    data-kind="host"
    data-id={h.id}
    onclick={(e) => hostClick(e, h)}
    onauxclick={(e) => hostAux(e, h)}
    onmousedown={(e) => e.button === 1 && e.preventDefault()}
    onkeydown={rowKey}
    onfocus={() => (focusKey = key)}
    oncontextmenu={(e) => store.openMenu(e, hostMenu(h))}
    title="{h.label} · {userAtHost(lib, h)}{env !== 'none' ? ` · ${t(`common.env.${env}`)}` : ''}"
  >
    {initials(h.label)}
    <span class="dot {statusClass(store.conn[h.id]?.state)}"></span>
  </div>
{/snippet}

<aside class="side" class:compact>
  {#if compact}
    <div class="top">
      <button class="btn pri icon" title={t('app.withShortcut', { label: t('app.newHost'), key: pretty(binding(store.settings, 'newHost')) })} aria-label={t('app.newHost')} onclick={() => store.newHost()}><Icon name="plus" size={15} /></button>
      <button class="btn icon" title={t('app.withShortcut', { label: t('app.newLocal'), key: pretty(binding(store.settings, 'newLocal')) })} aria-label={t('app.newLocal')} onclick={() => store.openLocal()}><Icon name="term" size={15} /></button>
    </div>
    <div class="rail scroll" role="tree" aria-label={t('app.sections.hosts')} bind:this={treeEl}>
      {#each favorites as h (h.id)}{@render railHost(h, `cfav:${h.id}`)}{/each}
      {#if favorites.length && (rootFolders.length || loose.length)}<hr />{/if}
      {#each rootFolders as f (f.id)}
        <div
          class="rf"
          style={safeColor(f.defaults.color) ? `--hc:${safeColor(f.defaults.color)}` : ''}
          role="treeitem"
          aria-selected="false"
          aria-label="{f.name}, {t('common.count.hosts', { count: counts.get(f.id) ?? 0 })}"
          tabindex={tabFor(`cf:${f.id}`)}
          data-nav="cf:{f.id}"
          data-kind="folder"
          data-id={f.id}
          onclick={(e) => railFolderMenu(e.currentTarget, f.id)}
          onkeydown={rowKey}
          onfocus={() => (focusKey = `cf:${f.id}`)}
          oncontextmenu={(e) => store.openMenu(e, folderItems(f.id))}
          title="{f.name} · {t('common.count.hosts', { count: counts.get(f.id) ?? 0 })}"
        >
          <Icon name="folder" size={15} />
          <span class="ini">{initials(f.name).slice(0, 2)}</span>
        </div>
      {/each}
      {#each loose as h (h.id)}{@render railHost(h, `cl:${h.id}`)}{/each}
    </div>
    <button class="iconbtn expand" title={t('app.expandSidebar')} aria-label={t('app.expandSidebar')} onclick={() => setCompact(false)}><Icon name="sidebar" size={15} /></button>
  {:else}
    <div class="top">
      <button class="btn pri wide" onclick={() => store.newHost()} title={t('app.withShortcut', { label: t('app.newHost'), key: pretty(binding(store.settings, 'newHost')) })}><Icon name="plus" size={15} />{t('app.newHost')}</button>
      <button class="btn icon" title={t('app.withShortcut', { label: t('app.newLocal'), key: pretty(binding(store.settings, 'newLocal')) })} aria-label={t('app.newLocal')} onclick={() => store.openLocal()}><Icon name="term" size={15} /></button>
      <button class="btn icon" title={t('app.compactSidebar')} aria-label={t('app.compactSidebar')} onclick={() => setCompact(true)}><Icon name="sidebar" size={15} /></button>
    </div>
    {#if lib.hosts.length}
      <div class="filter" title={queryHint()}>
        <Icon name="search" size={13} />
        <input bind:this={filterEl} bind:value={query} placeholder={t('app.sidebar.filter')} aria-label={t('app.sidebar.filterAria', { hint: queryHint() })} spellcheck="false" onkeydown={filterKey} />
        {#if query}<button class="iconbtn sm" aria-label={t('app.sidebar.clearFilter')} onclick={() => { query = ''; filterEl?.focus(); }}><Icon name="x" size={11} /></button>{/if}
      </div>
    {/if}
    <div class="tree scroll" role="tree" aria-label={t('app.sections.hosts')} bind:this={treeEl}>
      {#if searching}
        <div class="sec">{t('app.sidebar.results')}<span class="secn">{results.length}</span></div>
        {#each results as h (h.id)}{@render hostRow(h, `r:${h.id}`, 0, null)}{/each}
        {#if !results.length}
          <div class="hint">{@render withLink('app.sidebar.noMatch', () => (query = ''))}</div>
        {/if}
      {:else}
        {#if favorites.length}
          <div class="sec">{t('app.sidebar.favorites')}</div>
          {#each favorites as h (h.id)}{@render hostRow(h, `fav:${h.id}`, 0, null)}{/each}
        {/if}
        {#if rootFolders.length || loose.length}
          <div class="sec">{t('app.sections.hosts')}</div>
        {/if}
        {#each rootFolders as f (f.id)}{@render folderNode(f, 0, null)}{/each}
        <div
          class="loose"
          class:drop={dropTarget === 'root'}
          class:armed={!!dragFolder}
          role="group"
          aria-label={t('app.sidebar.loose')}
          ondragover={(e) => over(e, null)}
          ondragleave={(e) => leave(e, null)}
          ondrop={(e) => drop(e, null)}
        >
          {#each loose as h (h.id)}{@render hostRow(h, `h:${h.id}`, 0, null)}{/each}
          {#if dropTarget === 'root'}<div class="droptip">{dragFolder ? t('app.sidebar.moveTop') : t('app.sidebar.moveOut')}</div>{/if}
        </div>
        {#if !lib.hosts.length}
          <div class="hint">{@render withLink('app.sidebar.empty', () => store.openSection('hosts', { path: 'import' }))}</div>
        {/if}
      {/if}
    </div>
  {/if}
  <div class="foot">
    {#each SECTIONS as s (s.id)}
      {@const badge = s.id === 'transfers' ? store.transfers.filter((t) => t.state === 'running' || t.state === 'queued').length : s.id === 'tunnels' ? Object.values(store.tunnelStatus).filter((t) => t.status === 'running').length : s.id === 'agents' ? store.agents.filter((a) => a.state === 'waiting').length : 0}
      {@const key = s.id === 'hosts' || s.id === 'transfers' || s.id === 'settings' ? pretty(binding(store.settings, s.id)) : ''}
      <button class="nav" class:on={store.activeTab?.kind === 'section' && store.activeTab.section === s.id} title={key ? t('app.withShortcut', { label: s.label, key }) : s.label} aria-label={s.label} onclick={() => store.openSection(s.id)}>
        <Icon name={s.icon} size={16} />
        {#if badge}<i class:warn={s.id === 'agents'}>{badge}</i>{/if}
      </button>
    {/each}
  </div>
</aside>

{#if folderEdit}
  <HostsFolderEditor folder={folderEdit.folder} parentId={folderEdit.parentId} onsaved={(f) => f.parentId && toggle(f.parentId, true)} onclose={() => (folderEdit = null)} />
{/if}

<style>
  .side { width: 240px; flex: none; background: var(--panel); border-right: 1px solid var(--line); display: flex; flex-direction: column; min-height: 0; }
  .top { display: flex; gap: 6px; padding: 12px 10px 6px; }
  .wide { flex: 1; }
  .filter { display: flex; align-items: center; gap: 6px; margin: 4px 10px 2px; height: 28px; padding: 0 5px 0 8px; border-radius: var(--rad-s); background: var(--inp); border: 1px solid var(--line); color: var(--muted); flex: none; transition: border-color var(--t-fast) var(--ease-out), box-shadow var(--t-base) var(--ease-out); }
  .filter:focus-within { border-color: var(--accent); box-shadow: 0 0 0 3px var(--soft); }
  .filter input { flex: 1; min-width: 0; border: none; background: none; outline: none; font-size: 12px; color: var(--fg); user-select: text; -webkit-user-select: text; }
  .filter input::placeholder { color: var(--faint); }
  .iconbtn.sm { width: 18px; height: 18px; }
  .tree { flex: 1; padding: 0 8px 10px; }
  .sec { display: flex; align-items: center; gap: 6px; font-size: 10.5px; font-weight: 650; letter-spacing: 0.08em; text-transform: uppercase; color: var(--muted); padding: 14px 8px 6px; }
  .secn { font-weight: 500; letter-spacing: 0; color: var(--faint); }
  .host { display: flex; align-items: center; gap: 8px; width: 100%; padding: 5px 8px; border-radius: 6px; white-space: nowrap; color: var(--fg); font-size: 13px; cursor: pointer; outline: none; transition: background-color var(--t-fast) var(--ease-out); }
  .host:hover { background: color-mix(in srgb, var(--fg) 5%, transparent); }
  .host.on { background: var(--soft); }
  .host:focus-visible, .fold:focus-visible { box-shadow: inset 0 0 0 1px var(--accent); }
  .hc { width: 3px; height: 13px; border-radius: 2px; flex: none; margin-left: -3px; }
  .lat { color: var(--muted); font-size: 11.5px; font-variant-numeric: tabular-nums; }
  .fblock { border-radius: 6px; transition: background-color var(--t-base) var(--ease-out), box-shadow var(--t-base) var(--ease-out); }
  .fblock.drop { background: var(--soft2); box-shadow: inset 0 0 0 1px color-mix(in srgb, var(--accent) 45%, transparent); }
  .fold { display: flex; align-items: center; gap: 7px; width: 100%; padding: 5px 4px; border-radius: 6px; color: var(--muted); font-weight: 550; font-size: 12.5px; cursor: pointer; outline: none; transition: color var(--t-fast), opacity var(--t-fast); }
  .fold:hover { color: var(--fg); }
  .fold.dragging { opacity: 0.45; }
  .chv { display: inline-grid; place-items: center; transition: transform var(--t-base) var(--ease-out); }
  .chv.open { transform: rotate(90deg); }
  .fdot { width: 8px; height: 8px; border-radius: 3px; flex: none; }
  .cnt { font-size: 11px; color: var(--faint); font-variant-numeric: tabular-nums; }
  .loose { min-height: 8px; border-radius: 6px; transition: background-color var(--t-base) var(--ease-out), box-shadow var(--t-base) var(--ease-out); }
  .loose.armed { min-height: 34px; }
  .loose.drop { background: var(--soft2); box-shadow: inset 0 0 0 1px color-mix(in srgb, var(--accent) 45%, transparent); }
  .droptip { font-size: 11.5px; color: var(--accent); padding: 7px 10px; animation: wm-fade var(--t-fast) var(--ease-out); }
  .hint { color: var(--muted); font-size: 12px; padding: 10px 8px; line-height: 1.5; }
  .hint .mono { font-size: 11px; }
  .link { background: none; border: none; color: var(--accent); cursor: pointer; padding: 0; font-size: 12px; }
  .foot { display: grid; grid-template-columns: repeat(10, minmax(0, 1fr)); gap: 0; padding: 8px 6px; border-top: 1px solid var(--line); }
  .nav { position: relative; width: 100%; height: 26px; display: grid; place-items: center; color: var(--muted); background: none; border: none; cursor: pointer; border-radius: 6px; transition: color var(--t-fast) var(--ease-out), transform var(--t-fast) var(--ease-out); }
  .nav:active { transform: scale(0.9); }
  .nav:hover { color: var(--fg); }
  .nav.on { color: var(--accent); }
  .nav i { position: absolute; top: -2px; right: -5px; min-width: 14px; height: 14px; padding: 0 3px; border-radius: 7px; background: var(--accent); color: var(--accent-fg); font: 700 9px/14px var(--ui); font-style: normal; text-align: center; animation: wm-badge var(--t-slow) var(--ease-spring); }
  .nav i.warn { background: var(--warn); color: #1b1b1b; }

  /* compact rail: hosts as initials, folders as tiles, sections stay as icons */
  .side.compact { width: 56px; }
  .compact .top { flex-direction: column; align-items: center; padding: 10px 0 6px; }
  .compact .top .btn { width: 32px; height: 30px; display: grid; place-items: center; padding: 0; }
  .rail { flex: 1; display: flex; flex-direction: column; align-items: center; gap: 6px; padding: 6px 0 10px; }
  .rail hr { width: 24px; border: none; border-top: 1px solid var(--line); margin: 2px 0; flex: none; }
  .rh, .rf { --hc: var(--muted); position: relative; flex: none; width: 34px; height: 34px; border-radius: 9px; display: grid; place-items: center; font: 650 11px/1 var(--ui); letter-spacing: 0.01em; cursor: pointer; outline: none; color: var(--fg); background: color-mix(in srgb, var(--hc) 18%, var(--card)); border: 1px solid color-mix(in srgb, var(--hc) 35%, var(--line)); transition: transform var(--t-fast) var(--ease-out), background-color var(--t-fast) var(--ease-out); }
  .rh:hover, .rf:hover { transform: scale(1.06); }
  .rh:active, .rf:active { transform: scale(0.95); }
  .rh:focus-visible, .rf:focus-visible { box-shadow: 0 0 0 2px var(--panel), 0 0 0 4px var(--accent); }
  .rh.on { background: var(--soft); border-color: var(--accent); }
  .rh.prod { box-shadow: inset 0 -2px 0 var(--accent); }
  .rh .dot { position: absolute; right: -2px; bottom: -2px; width: 8px; height: 8px; box-shadow: 0 0 0 2px var(--panel); }
  .rf { color: color-mix(in srgb, var(--hc) 70%, var(--fg)); }
  .rf .ini { position: absolute; right: 3px; bottom: 2px; font-size: 8.5px; font-weight: 750; color: var(--fg); }
  .expand { align-self: center; margin: 4px 0; }
  .compact .foot { grid-template-columns: 1fr; padding: 6px 8px; gap: 2px; }
  .compact .nav { height: 30px; }
  .compact .nav i { right: 0; }
</style>
