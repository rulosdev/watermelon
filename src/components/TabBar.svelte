<script lang="ts">
  import Icon from './Icon.svelte';
  import { api } from '../lib/api';
  import { store, SECTIONS, type Tab } from '../lib/state.svelte';

  let dragId = $state<string | null>(null);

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

  async function close(t: Tab) {
    if (t.title.startsWith('● ') && !(await store.confirm('Close without saving?', `${t.title.slice(2)} has unsaved changes.`, 'Close anyway', true))) return;
    store.closeTab(t.id);
  }

  function menu(e: MouseEvent, t: Tab) {
    store.openMenu(e, [
      ...(t.kind === 'terminal' ? [
        { label: t.companion ? 'Hide files' : 'Show files beside', icon: 'split', run: () => (t.companion = !t.companion) },
        { label: 'Duplicate', icon: 'copy', run: () => store.connect(t.hostId!) },
        { label: 'Open SFTP', icon: 'folder', run: () => store.openSftp(t.hostId!) },
      ] : []),
      ...(t.kind === 'local' ? [{ label: 'New local terminal', icon: 'term', run: () => store.openLocal({ cwd: t.path }) }] : []),
      { label: 'Close', icon: 'x', run: () => close(t) },
      { label: 'Close others', run: () => store.tabs.filter((x) => x.id !== t.id).forEach((x) => store.closeTab(x.id)) },
      { label: 'Close all', run: () => [...store.tabs].forEach((x) => store.closeTab(x.id)) },
    ]);
  }

  async function plusMenu(e: MouseEvent) {
    const shells = await api.shellsList().catch(() => [] as string[]);
    store.openMenu(e, [
      { header: 'New tab' },
      { label: 'Local terminal', icon: 'term', kbd: 'Ctrl Shift T', run: () => store.openLocal() },
      ...shells.slice(0, 6).map((s) => ({ label: `Local · ${s.split('/').pop()}`, icon: 'term', run: () => store.openLocal({ shell: s, title: s.split('/').pop() }) })),
      { separator: true },
      { label: 'Connect to a host…', icon: 'search', kbd: 'Ctrl K', run: () => (store.paletteOpen = true) },
      { label: 'New host…', icon: 'plus', run: () => store.newHost() },
    ]);
  }

  function drop(target: string) {
    if (!dragId || dragId === target) return;
    const tabs = [...store.tabs];
    const from = tabs.findIndex((t) => t.id === dragId);
    const to = tabs.findIndex((t) => t.id === target);
    const [m] = tabs.splice(from, 1);
    tabs.splice(to, 0, m);
    store.tabs = tabs;
    dragId = null;
  }
</script>

<div class="tabs" role="tablist">
  {#each store.tabs as t (t.id)}
    {@const h = store.hostById(t.hostId)}
    {@const prod = store.envOf(h) === 'production'}
    {@const st = h ? store.conn[h.id]?.state : undefined}
    <div
      class="tab"
      class:on={t.id === store.activeTabId}
      class:exited={t.exited}
      role="tab"
      tabindex="0"
      aria-selected={t.id === store.activeTabId}
      draggable="true"
      ondragstart={() => (dragId = t.id)}
      ondragover={(e) => e.preventDefault()}
      ondrop={() => drop(t.id)}
      onclick={() => store.activate(t.id)}
      onkeydown={(e) => e.key === 'Enter' && store.activate(t.id)}
      onauxclick={(e) => { if (e.button === 1) close(t); }}
      oncontextmenu={(e) => menu(e, t)}
      title={h ? `${h.user ? h.user + '@' : ''}${h.address}` : t.title}
    >
      {#if prod}<span class="envbar"></span>{:else}<Icon name={icon(t)} size={14} />{/if}
      <span class="ellipsis">{t.title}</span>
      {#if st === 'connecting' || st === 'authenticating' || (t.sessionId && store.termState[t.sessionId] === 'reconnecting')}<span class="spinner small"></span>{/if}
      {#if t.kind === 'local' && store.agents.find((a) => a.sessionId === t.sessionId)}
        {@const a = store.agents.find((x) => x.sessionId === t.sessionId)!}
        <span class="agent {a.state}" title="{a.displayName}: {a.state}"><Icon name="spark" size={11} /></span>
      {/if}
      <button class="x" onclick={(e) => { e.stopPropagation(); close(t); }} aria-label="Close tab"><Icon name="x" size={11} /></button>
    </div>
  {/each}
  <button class="plus" onclick={plusMenu} aria-label="New tab"><Icon name="plus" size={15} /></button>
</div>

<style>
  .tabs { height: 38px; flex: none; display: flex; align-items: stretch; background: var(--chrome); border-bottom: 1px solid var(--line); overflow-x: auto; overflow-y: hidden; scrollbar-width: none; }
  .tabs::-webkit-scrollbar { display: none; }
  .tab { display: flex; align-items: center; gap: 8px; padding: 0 8px 0 14px; color: var(--muted); border-right: 1px solid var(--line); white-space: nowrap; position: relative; font-size: 12.5px; max-width: 230px; min-width: 0; cursor: default; flex: none; }
  .tab:hover { color: var(--fg); }
  .tab.on { color: var(--fg); background: var(--bg); }
  .tab.on::after { content: ''; position: absolute; left: 0; right: 0; top: 0; height: 2px; background: var(--accent); }
  .tab.exited { opacity: 0.6; }
  .envbar { width: 3px; height: 14px; border-radius: 2px; background: var(--accent); flex: none; }
  .x { width: 18px; height: 18px; border-radius: 4px; display: grid; place-items: center; background: none; border: none; color: var(--muted); cursor: pointer; opacity: 0; flex: none; }
  .tab:hover .x, .tab.on .x { opacity: 0.7; }
  .x:hover { opacity: 1 !important; background: color-mix(in srgb, var(--fg) 10%, transparent); color: var(--fg); }
  .plus { padding: 0 12px; background: none; border: none; color: var(--muted); cursor: pointer; flex: none; }
  .plus:hover { color: var(--fg); }
  .spinner.small { width: 11px; height: 11px; border-width: 1.5px; }
  .agent { display: grid; place-items: center; color: var(--muted); }
  .agent.working { color: var(--accent); }
  .agent.waiting { color: var(--warn); }
  .agent.finished { color: var(--ok); }
</style>
