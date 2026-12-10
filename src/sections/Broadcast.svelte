<script lang="ts">
  import Terminal from '../components/Terminal.svelte';
  import Icon from '../components/Icon.svelte';
  import { api } from '../lib/api';
  import { untrack } from 'svelte';
  import { store, tabTitle, type Tab } from '../lib/state.svelte';
  import { t } from '../lib/i18n.svelte';

  let { tab, active }: { tab: Tab; active: boolean } = $props();
  // the grid is built once from the members the tab was opened with
  const initial = untrack(() => ({ id: tab.id, members: tab.members ?? [] }));

  type TermApi = ReturnType<typeof Terminal>;

  // one pseudo-tab per pane so each terminal keeps its own session
  let panes = $state<Tab[]>(
    initial.members.map((m, i) => {
      const h = store.hostById(m);
      return m === 'local' || !h
        ? { id: `${initial.id}-p${i}`, kind: 'local' as const, title: 'Local' }
        : { id: `${initial.id}-p${i}`, kind: 'terminal' as const, hostId: m, title: h.label };
    }),
  );
  let on = $state<Record<string, boolean>>(Object.fromEntries(initial.members.map((_, i) => [`${initial.id}-p${i}`, true])));
  let enabled = $state(true);
  /** The pane you are typing in: only it takes the keyboard when the grid is shown. */
  let focused = $state<string | null>(untrack(() => panes[0]?.id ?? null));
  const refs: Record<string, TermApi | undefined> = {};

  const ended = (p: Tab) => !!p.exited || (!!p.sessionId && !!store.exitedSessions[p.sessionId]);
  const targets = $derived(panes.filter((p) => on[p.id] && p.sessionId && !ended(p)));
  const prodCount = $derived(targets.filter((p) => store.envOf(store.hostById(p.hostId)) === 'production').length);
  const cols = $derived(panes.length <= 1 ? 1 : panes.length <= 4 ? 2 : 3);

  /** Keys typed in `source` (the terminal never hands over its own replies to a program:
   *  each pane answers its own). */
  function fanout(source: Tab, data: string): boolean {
    if (!enabled || !on[source.id]) return false;
    for (const p of targets) api.terminalWrite(p.sessionId!, data).catch(() => {});
    return true;
  }

  /** Whether every pane a paste from `source` reaches takes it as one block: one without
   *  bracketed paste runs it line by line, so the source pane always asks first. */
  function allBracketed(source: Tab): boolean {
    const reach = enabled && on[source.id] ? targets : [source];
    return reach.every((p) => refs[p.id]?.bracketed() ?? false);
  }

  /** Pastes go to every pane through the sanitizing paste path, each with its own
   *  bracketed-paste mode, never as raw keystrokes. */
  function fanoutPaste(source: Tab, text: string): boolean {
    if (!enabled || !on[source.id]) return false;
    for (const p of targets) refs[p.id]?.pasteDirect(text);
    return true;
  }

  function newPaneId(): string {
    return `${tab.id}-p${panes.length}-${Date.now()}`;
  }

  function addPane(e: MouseEvent) {
    const add = (p: Tab) => {
      panes = [...panes, p];
      on[p.id] = true;
      focused = p.id;
    };
    store.openMenuBelow(e, [
      { header: t('terminal.broadcast.addPaneMenu') },
      { label: t('terminal.broadcast.localTerminal'), icon: 'term', run: () => add({ id: newPaneId(), kind: 'local', title: 'Local' }) },
      ...store.library.hosts
        .filter((h) => !h.archived)
        .slice(0, 30)
        .map((h) => ({ label: h.label, icon: 'server', run: () => add({ id: newPaneId(), kind: 'terminal', hostId: h.id, title: h.label }) })),
    ]);
  }

  function remove(p: Tab) {
    const i = panes.findIndex((x) => x.id === p.id);
    panes = panes.filter((x) => x.id !== p.id);
    delete on[p.id];
    if (focused === p.id) {
      focused = panes[Math.min(i, panes.length - 1)]?.id ?? null;
      const next = focused;
      if (next) setTimeout(() => refs[next]?.focus(), 0);
    }
  }
</script>

{#if tab.deferred}
  <div class="deferred-grid">
    <Icon name="cast" size={28} />
    <b>{tabTitle(tab)}</b>
    <span class="mut">{t('terminal.broadcast.restored', { count: panes.length })}</span>
    <button class="btn pri" onclick={() => (tab.deferred = false)}><Icon name="bolt" size={14} />{t('terminal.broadcast.connectAll')}</button>
  </div>
{:else}
<div class="grid-wrap">
  <div class="bc" class:off={!enabled}>
    <Icon name="cast" size={15} />
    {#if enabled}
      <span>{prodCount ? t('terminal.broadcast.onProduction', { count: targets.length, prod: prodCount }) : t('terminal.broadcast.on', { count: targets.length })}</span>
    {:else}
      <span>{t('terminal.broadcast.off')}</span>
    {/if}
    <span class="grow"></span>
    <button class="btn sm" onclick={addPane}><Icon name="plus" size={13} />{t('terminal.broadcast.addPane')}</button>
    <button class="btn sm {enabled ? '' : 'pri'}" onclick={() => (enabled = !enabled)}>{enabled ? t('terminal.broadcast.stop') : t('terminal.broadcast.start')}</button>
  </div>
  <div class="panes" style="grid-template-columns: repeat({cols}, minmax(0, 1fr))">
    {#each panes as p, i (p.id)}
      {@const h = store.hostById(p.hostId)}
      {@const prod = store.envOf(h) === 'production'}
      {@const dead = ended(p)}
      <div
        class="pane"
        class:bcast={enabled && on[p.id] && !dead}
        class:focus={focused === p.id}
        class:dead
        style="--i: {i}"
        onpointerdown={() => (focused = p.id)}
        onfocusin={() => (focused = p.id)}
        role="presentation"
      >
        <div class="ph">
          {#if prod}<span class="badge production">prod</span>{/if}
          <span class="ellipsis">{tabTitle(p)}</span>
          {#if dead}<span class="chip off">{t('terminal.broadcast.ended')}</span>{/if}
          <span class="grow"></span>
          <button class="iconbtn" class:on={on[p.id]} title={on[p.id] ? t('terminal.broadcast.included') : t('terminal.broadcast.excluded')} aria-pressed={!!on[p.id]} onclick={() => (on[p.id] = !on[p.id])}><Icon name="cast" size={13} /></button>
          <button class="iconbtn" title={t('terminal.broadcast.removePane')} onclick={() => remove(p)}><Icon name="x" size={13} /></button>
        </div>
        <div class="pt">
          <Terminal
            bind:this={refs[p.id]}
            tab={p}
            owner={tab}
            active={active && focused === p.id}
            production={prod || (enabled && !!on[p.id] && prodCount > 0)}
            oninput={(d) => fanout(p, d)}
            onpaste={(t) => fanoutPaste(p, t)}
            bracketedTargets={() => allBracketed(p)}
            onclosepane={() => remove(p)}
          />
        </div>
      </div>
    {/each}
  </div>
</div>
{/if}

<style>
  .deferred-grid { position: absolute; inset: 0; display: flex; flex-direction: column; align-items: center; justify-content: center; gap: 10px; color: var(--muted); }
  .deferred-grid b { color: var(--fg); font-size: 15px; }
  .grid-wrap { position: absolute; inset: 0; display: flex; flex-direction: column; gap: 6px; padding: 6px; }
  .bc { display: flex; align-items: center; gap: 10px; padding: 7px 12px; border-radius: 8px; background: var(--accent); color: var(--accent-fg); font-weight: 600; font-size: 12.5px; flex: none; }
  .bc.off { background: var(--card); color: var(--muted); border: 1px solid var(--line); font-weight: 500; }
  .bc .btn { color: inherit; border-color: color-mix(in srgb, currentColor 40%, transparent); }
  .panes { flex: 1; min-height: 0; display: grid; grid-auto-rows: minmax(0, 1fr); gap: 6px; }
  .pane { display: flex; flex-direction: column; border: 1px solid var(--line); border-radius: 8px; overflow: hidden; min-height: 0; background: var(--tbg); transition: border-color var(--t-base) var(--ease-out), box-shadow var(--t-base) var(--ease-out); }
  /* panes arrive one after another when the grid opens (not on later tab switches) */
  :global(.view.fresh) .pane { animation: wm-pop var(--t-slow) var(--ease-out) backwards; animation-delay: calc(var(--stagger) * var(--i)); }
  .pane.bcast { border-color: color-mix(in srgb, var(--accent) 75%, transparent); box-shadow: 0 0 0 1px color-mix(in srgb, var(--accent) 30%, transparent); }
  .pane.focus .ph { background: color-mix(in srgb, var(--accent) 9%, var(--panel)); }
  .pane.focus .ph > .ellipsis { font-weight: 650; }
  .pane.dead .ph > .ellipsis { color: var(--muted); }
  .ph { height: 30px; flex: none; display: flex; align-items: center; gap: 8px; padding: 0 6px 0 10px; font-size: 12px; border-bottom: 1px solid var(--line); background: var(--panel); transition: background-color var(--t-base) var(--ease-out); }
  .pt { position: relative; flex: 1; min-height: 0; }
</style>
