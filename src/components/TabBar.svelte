<script lang="ts">
  import Icon from './Icon.svelte';
  import { api } from '../lib/api';
  import { store, SECTIONS, type Tab } from '../lib/state.svelte';
  import type * as T from '../lib/types';
  import { tick } from 'svelte';
  import { fadeOut, flip } from '../lib/motion';
  import { binding, pretty } from '../lib/keys';

  let dragId = $state<string | null>(null);
  /** Tabs hidden past either edge of the strip: shows the edge fades and the list button. */
  let over = $state({ left: false, right: false });

  // One accent bar that slides to the active tab, instead of each tab drawing its own.
  let bar: HTMLDivElement | undefined = $state();
  let ind = $state({ x: 0, w: 0, shown: false, moving: false });

  function measure() {
    // by id: a closing tab keeps its "on" class while it fades out
    const id = store.activeTabId;
    const el = id ? bar?.querySelector<HTMLElement>(`.tab[data-id="${CSS.escape(id)}"]`) : null;
    if (!el) {
      ind = { ...ind, shown: false };
      return;
    }
    // first placement snaps; after that it glides
    ind = { x: el.offsetLeft, w: el.offsetWidth, shown: true, moving: ind.shown };
    reveal(el);
    edges();
  }

  /** Keeps the active tab on screen when there are more tabs than room. */
  function reveal(el: HTMLElement) {
    if (!bar) return;
    const pad = 24;
    const left = el.offsetLeft;
    const right = left + el.offsetWidth;
    if (left < bar.scrollLeft + pad) bar.scrollTo({ left: Math.max(0, left - pad), behavior: ind.moving ? 'smooth' : 'auto' });
    else if (right > bar.scrollLeft + bar.clientWidth - pad) bar.scrollTo({ left: right - bar.clientWidth + pad, behavior: ind.moving ? 'smooth' : 'auto' });
  }

  function edges() {
    if (!bar) return;
    const max = bar.scrollWidth - bar.clientWidth;
    const next = { left: bar.scrollLeft > 1, right: bar.scrollLeft < max - 1 };
    if (next.left !== over.left || next.right !== over.right) over = next;
  }

  /** A mouse wheel scrolls the strip sideways. */
  function wheel(e: WheelEvent) {
    if (!bar || Math.abs(e.deltaX) > Math.abs(e.deltaY) || bar.scrollWidth <= bar.clientWidth) return;
    bar.scrollLeft += e.deltaY;
    e.preventDefault();
  }

  $effect(() => {
    // re-measure when the active tab, the tab set or a title (width) changes
    void store.activeTabId;
    void store.tabs.map((t) => t.id + t.title).join();
    tick().then(measure);
  });

  // the tab in front has been seen
  $effect(() => {
    const t = store.activeTab;
    if (t && (t.unread || t.rang)) {
      t.unread = false;
      t.rang = false;
    }
  });

  $effect(() => {
    if (!bar) return;
    const ro = new ResizeObserver(() => measure());
    ro.observe(bar);
    const el = bar;
    el.addEventListener('wheel', wheel, { passive: false });
    return () => {
      ro.disconnect();
      el.removeEventListener('wheel', wheel);
    };
  });

  function icon(t: Tab): string {
    switch (t.kind) {
      case 'terminal':
      case 'local':
        return 'term';
      case 'sftp':
        return 'folder';
      case 'editor':
        return 'fileCode';
      case 'grid':
        return 'cast';
      default:
        return SECTIONS.find((s) => s.id === t.section)?.icon ?? 'grid';
    }
  }

  function close(t: Tab) {
    store.requestClose([t.id]);
  }

  function menu(e: MouseEvent, t: Tab) {
    store.openMenu(e, [
      ...(t.kind === 'terminal' ? [
        { label: t.companion ? 'Hide files' : 'Show files beside', icon: 'split', run: () => (t.companion = !t.companion) },
        { label: 'New session', icon: 'copy', run: () => store.connect(t.hostId!, { fresh: true }) },
        { label: t.split ? 'Close the split' : 'Split', icon: 'split', kbd: pretty(binding(store.settings, 'splitTerminal')), run: () => (t.split = !t.split) },
        { label: 'Open SFTP', icon: 'folder', run: () => store.openSftp(t.hostId!) },
      ] : []),
      ...(t.kind === 'local' ? [{ label: 'New local terminal', icon: 'term', run: () => store.openLocal({ cwd: t.path }) }] : []),
      { separator: true },
      { label: 'Close', icon: 'x', kbd: pretty(binding(store.settings, 'closeTab')), run: () => close(t) },
      { label: 'Close others', run: () => store.requestClose(store.tabs.filter((x) => x.id !== t.id).map((x) => x.id)) },
      { label: 'Close all', run: () => store.requestClose(store.tabs.map((x) => x.id)) },
      { label: 'Reopen closed tab', icon: 'refresh', kbd: pretty(binding(store.settings, 'reopenTab')), run: () => store.reopenTab() },
    ]);
  }

  async function plusMenu(e: MouseEvent) {
    // the button's box, read before the await (currentTarget is gone after it)
    const at = { clientX: e.clientX, clientY: e.clientY, preventDefault: () => {}, stopPropagation: () => {} } as MouseEvent;
    e.preventDefault();
    e.stopPropagation();
    const [shells, workspaces] = await Promise.all([api.shellsList().catch(() => [] as string[]), api.workspacesList().catch(() => [] as T.Workspace[])]);
    const sorted = [...workspaces].sort((a, b) => b.updatedAt - a.updatedAt).slice(0, 8);
    store.openMenu(at, [
      { header: 'New tab' },
      { label: 'Local terminal', icon: 'term', kbd: pretty(binding(store.settings, 'newLocal')), run: () => store.openLocal() },
      ...shells.slice(0, 6).map((s) => ({ label: `Local · ${s.split('/').pop()}`, icon: 'term', run: () => store.openLocal({ shell: s, title: s.split('/').pop() }) })),
      { separator: true },
      { label: 'Connect to a host…', icon: 'search', kbd: pretty(binding(store.settings, 'palette')), run: () => (store.paletteOpen = true) },
      { label: 'New host…', icon: 'plus', run: () => store.newHost() },
      { separator: true },
      { header: 'Workspaces' },
      ...sorted.map((w) => ({ label: w.name, icon: 'grid', run: () => store.openWorkspace(w) })),
      { label: 'Save open tabs as a workspace…', icon: 'download', disabled: !store.tabs.length, run: () => store.saveWorkspaceAs() },
    ]);
  }

  /** Every open tab, for when they don't all fit. */
  function listMenu(e: MouseEvent) {
    store.openMenuBelow(e, [
      { header: `${store.tabs.length} open tabs` },
      ...store.tabs.map((t) => ({
        label: (t.id === store.activeTabId ? '• ' : '') + t.title,
        icon: icon(t),
        run: () => store.activate(t.id),
      })),
      { separator: true },
      { label: 'Close all tabs', icon: 'x', run: () => store.requestClose(store.tabs.map((x) => x.id)) },
    ]);
  }

  function drop(target: string) {
    const id = dragId;
    dragId = null;
    if (!id || id === target) return;
    const tabs = [...store.tabs];
    const from = tabs.findIndex((t) => t.id === id);
    const to = tabs.findIndex((t) => t.id === target);
    if (from < 0 || to < 0) return;
    const [m] = tabs.splice(from, 1);
    tabs.splice(to, 0, m);
    store.tabs = tabs;
  }
</script>

<div class="strip" class:fl={over.left} class:fr={over.right}>
<div class="tabs" role="tablist" bind:this={bar} onscroll={edges}>
  <span class="ind" class:shown={ind.shown} class:moving={ind.moving} style="transform: translateX({ind.x}px); width: {ind.w}px"></span>
  {#each store.tabs as t (t.id)}
    {@const h = store.hostById(t.hostId)}
    {@const prod = store.envOf(h) === 'production'}
    {@const st = h ? store.conn[h.id]?.state : undefined}
    <div
      class="tab"
      data-id={t.id}
      class:on={t.id === store.activeTabId}
      class:exited={t.exited}
      role="tab"
      tabindex="0"
      aria-selected={t.id === store.activeTabId}
      draggable="true"
      ondragstart={() => (dragId = t.id)}
      ondragend={() => (dragId = null)}
      ondragover={(e) => {
        if (dragId) e.preventDefault();
      }}
      ondrop={() => drop(t.id)}
      onclick={() => store.activate(t.id)}
      onkeydown={(e) => e.key === 'Enter' && store.activate(t.id)}
      onauxclick={(e) => { if (e.button === 1) close(t); }}
      oncontextmenu={(e) => menu(e, t)}
      title={h ? `${h.user ? h.user + '@' : ''}${h.address}` : t.title}
      animate:flip
      out:fadeOut
    >
      {#if prod}<span class="envbar"></span>{:else}<Icon name={icon(t)} size={14} />{/if}
      <span class="ellipsis">{t.title}</span>
      {#if st === 'connecting' || st === 'authenticating' || (t.sessionId && store.termState[t.sessionId] === 'reconnecting')}<span class="spinner small"></span>{/if}
      {#if t.kind === 'local' && store.agents.find((a) => a.sessionId === t.sessionId)}
        {@const a = store.agents.find((x) => x.sessionId === t.sessionId)!}
        <span class="agent {a.state}" title="{a.displayName}: {a.state}"><Icon name="spark" size={11} /></span>
      {/if}
      {#if t.exited}
        <span class="ended" title="Session ended"></span>
      {:else if t.rang && t.id !== store.activeTabId}
        <span class="rang" title="The bell rang"><Icon name="bell" size={11} /></span>
      {:else if t.unread && t.id !== store.activeTabId}
        <span class="unread" title="New output"></span>
      {/if}
      <button class="x" onclick={(e) => { e.stopPropagation(); close(t); }} aria-label="Close tab"><Icon name="x" size={11} /></button>
    </div>
  {/each}
  <button class="plus" onclick={plusMenu} aria-label="New tab" title="New tab"><Icon name="plus" size={15} /></button>
</div>
{#if over.right || over.left}
  <button class="plus list" onclick={listMenu} aria-label="All tabs" title="All {store.tabs.length} tabs"><span class="count">{store.tabs.length}</span><Icon name="chevd" size={13} /></button>
{/if}
</div>

<style>
  .strip { position: relative; height: 38px; flex: none; display: flex; background: var(--chrome); border-bottom: 1px solid var(--line); }
  /* fades at an edge that hides more tabs */
  .strip::before { content: ''; position: absolute; top: 0; bottom: 0; left: 0; width: 28px; pointer-events: none; z-index: 2; opacity: 0; transition: opacity var(--t-fast); background: linear-gradient(to right, var(--chrome), transparent); }
  .strip.fl::before { opacity: 1; }
  .tabs { position: relative; height: 38px; flex: 1; min-width: 0; display: flex; align-items: stretch; overflow-x: auto; overflow-y: hidden; scrollbar-width: none; }
  .ind { position: absolute; left: 0; top: 0; height: 2px; background: var(--accent); z-index: 1; opacity: 0; pointer-events: none; transition: opacity var(--t-fast); }
  .ind.shown { opacity: 1; }
  .ind.moving { transition: transform var(--t-slow) var(--ease-out), width var(--t-slow) var(--ease-out), opacity var(--t-fast); }
  .tabs::-webkit-scrollbar { display: none; }
  .tab { display: flex; align-items: center; gap: 8px; padding: 0 8px 0 14px; color: var(--muted); border-right: 1px solid var(--line); white-space: nowrap; position: relative; font-size: 12.5px; max-width: 230px; min-width: 0; cursor: default; flex: none; background: var(--chrome); transition: color var(--t-fast) var(--ease-out), background-color var(--t-base) var(--ease-out), opacity var(--t-base); animation: tabin var(--t-slow) var(--ease-out); }
  @keyframes tabin { from { opacity: 0; transform: translateY(5px); } }
  .tab:hover { color: var(--fg); }
  .tab.on { color: var(--fg); background: var(--bg); }
  .tab.exited { opacity: 0.6; }
  .envbar { width: 3px; height: 14px; border-radius: 2px; background: var(--accent); flex: none; }
  .x { width: 18px; height: 18px; border-radius: 4px; display: grid; place-items: center; background: none; border: none; color: var(--muted); cursor: pointer; opacity: 0; flex: none; transition: opacity var(--t-fast), background-color var(--t-fast), color var(--t-fast); }
  .tab:hover .x, .tab.on .x { opacity: 0.7; }
  .x:hover { opacity: 1 !important; background: color-mix(in srgb, var(--fg) 10%, transparent); color: var(--fg); }
  /* stays at the right edge when the tabs scroll */
  .plus { position: sticky; right: 0; z-index: 2; padding: 0 12px; background: var(--chrome); border: none; color: var(--muted); cursor: pointer; flex: none; transition: color var(--t-fast); }
  .plus:hover { color: var(--fg); }
  .plus::before { content: ''; position: absolute; top: 0; bottom: 0; right: 100%; width: 28px; pointer-events: none; opacity: 0; transition: opacity var(--t-fast); background: linear-gradient(to left, var(--chrome), transparent); }
  .strip.fr .plus::before { opacity: 1; }
  .plus.list { position: static; display: flex; align-items: center; gap: 3px; padding: 0 9px 0 10px; border-left: 1px solid var(--line); }
  .plus.list::before { display: none; }
  .count { font-size: 11px; font-variant-numeric: tabular-nums; }
  .spinner.small { width: 11px; height: 11px; border-width: 1.5px; }
  .unread { width: 6px; height: 6px; border-radius: 50%; background: var(--info); flex: none; animation: wm-badge var(--t-base) var(--ease-spring); }
  .rang { display: grid; place-items: center; color: var(--warn); animation: wm-badge var(--t-base) var(--ease-spring); }
  .ended { width: 7px; height: 7px; border-radius: 50%; border: 1.5px solid var(--muted); flex: none; }
  .agent { display: grid; place-items: center; color: var(--muted); }
  .agent.working { color: var(--accent); }
  .agent.waiting { color: var(--warn); }
  .agent.finished { color: var(--ok); }
</style>
