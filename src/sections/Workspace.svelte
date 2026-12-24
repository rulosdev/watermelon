<script lang="ts">
  import { untrack } from 'svelte';
  import Terminal from '../components/Terminal.svelte';
  import FilePane from '../components/FilePane.svelte';
  import Icon from '../components/Icon.svelte';
  import { store, tabTitle, type Tab } from '../lib/state.svelte';
  import { t } from '../lib/i18n.svelte';
  import { binding, pretty } from '../lib/keys';
  import { slideIn, slideOut } from '../lib/motion';

  let { tab, active }: { tab: Tab; active: boolean } = $props();

  type TermApi = ReturnType<typeof Terminal>;

  const RATIO_KEY = 'wm.splitRatio';

  let cwd = $state<string | null>(null);
  let splitCwd = $state<string | null>(null);
  let paneWidth = $state(Number(localStorage.getItem('wm.companionWidth')) || 420);
  let ratio = $state(clampRatio(Number(localStorage.getItem(RATIO_KEY)) || 0.5));
  let dragging = $state<'files' | 'split' | null>(null);
  let focused = $state<'main' | 'split'>('main');
  let splitTab = $state<Tab | null>(null);
  let mainTerm = $state<TermApi>();
  let splitTerm = $state<TermApi>();
  let box: HTMLDivElement;
  let terms: HTMLDivElement;
  let splitSeq = 0;
  /** A split restored with the tab keeps the focus on the first terminal. */
  let userSplit = untrack(() => !tab.split);
  let hadCompanion = untrack(() => !!tab.companion);

  const host = $derived(store.hostById(tab.hostId));
  const production = $derived(store.envOf(host) === 'production');
  /** Production and split terminals get a bar on top for their tag and buttons. */
  const headed = $derived(production || !!splitTab);
  const splitKey = $derived(pretty(binding(store.settings, 'splitTerminal')));
  const filesKey = $derived(pretty(binding(store.settings, 'toggleFiles')));
  /** The file pane follows the terminal you are typing in. */
  const follow = $derived(splitTab && focused === 'split' ? splitCwd : cwd);

  function clampRatio(v: number, width = 1000): number {
    const min = Math.min(0.45, 240 / Math.max(width, 1));
    return Math.min(1 - min, Math.max(min, Number.isFinite(v) && v > 0 ? v : 0.5));
  }

  // The second terminal has its own session: on the same host, or a new local shell in
  // the folder the first one is in.
  $effect(() => {
    const on = !!tab.split && !tab.deferred;
    untrack(() => {
      if (on && !splitTab) {
        splitTab = {
          id: `${tab.id}-split-${++splitSeq}`,
          kind: tab.kind,
          title: tab.title,
          hostId: tab.hostId ?? null,
          path: tab.kind === 'local' ? (tab.cwd ?? tab.path ?? null) : null,
          shell: tab.shell ?? null,
        };
        if (userSplit) focused = 'split';
        userSplit = true;
      } else if (!on && splitTab) {
        splitTab = null;
        splitCwd = null;
        focused = 'main';
        userSplit = true;
      }
    });
  });

  function closeSplit() {
    store.updateTab(tab.id, { split: false });
  }

  function focusTerminal() {
    (splitTab && focused === 'split' ? splitTerm : mainTerm)?.focus();
  }

  // Hiding the file pane (its X, or the shortcut while typing in it) hands the keyboard
  // back to the terminal instead of leaving it nowhere.
  $effect(() => {
    const open = !!tab.companion;
    if (open === hadCompanion) return;
    hadCompanion = open;
    if (open || !untrack(() => active)) return;
    setTimeout(() => {
      const a = document.activeElement;
      if (!a || a === document.body || !a.isConnected || (box?.contains(a) && a.closest('.fpane'))) focusTerminal();
    }, 0);
  });

  function startDrag(kind: 'files' | 'split', e: PointerEvent) {
    e.preventDefault();
    dragging = kind;
    (e.currentTarget as HTMLElement).setPointerCapture(e.pointerId);
  }

  function onDrag(e: PointerEvent) {
    if (dragging === 'files') {
      const r = box.getBoundingClientRect();
      paneWidth = Math.min(Math.max(260, r.right - e.clientX), r.width - 300);
    } else if (dragging === 'split' && terms) {
      const r = terms.getBoundingClientRect();
      ratio = clampRatio((e.clientX - r.left) / r.width, r.width);
    }
  }

  function endDrag() {
    if (!dragging) return;
    try {
      if (dragging === 'files') localStorage.setItem('wm.companionWidth', String(Math.round(paneWidth)));
      else localStorage.setItem(RATIO_KEY, ratio.toFixed(3));
    } catch {
      /* storage full */
    }
    dragging = null;
  }

  function resetRatio() {
    ratio = 0.5;
    try {
      localStorage.setItem(RATIO_KEY, '0.5');
    } catch {
      /* storage full */
    }
  }
</script>

{#snippet filesButton()}
  <button class="filesbtn" aria-label={t('app.termView.filesBeside')} title={t('app.withShortcut', { label: t('app.termView.filesBeside'), key: filesKey })} onclick={() => (tab.companion = true)}>
    <Icon name="folder" size={14} />
  </button>
{/snippet}

<!-- The name, the production tag and the pane's buttons sit above the terminal, never over its text. -->
{#snippet paneHead(shown: Tab, second: boolean)}
  <div class="phead">
    {#if production}<span class="envtag">{t('app.termView.production')}</span>{/if}
    <span class="grow ellipsis">{tabTitle(shown)}</span>
    {#if !tab.companion && (second || !splitTab)}{@render filesButton()}{/if}
    {#if second}
      <button class="filesbtn" title={t('app.withShortcut', { label: t('app.termView.closeSplit'), key: splitKey })} aria-label={t('app.termView.closeSplit')} onclick={closeSplit}><Icon name="x" size={13} /></button>
    {/if}
  </div>
{/snippet}

<div class="ws" class:resizing={!!dragging} bind:this={box} onpointermove={onDrag} onpointerup={endDrag} onpointercancel={endDrag} role="presentation">
  <div class="terms" bind:this={terms}>
    <div
      class="tpane"
      class:prod={production}
      class:dim={!!splitTab && focused !== 'main'}
      style={splitTab ? `flex: 0 0 ${(ratio * 100).toFixed(2)}%` : undefined}
      onpointerdown={() => (focused = 'main')}
      onfocusin={() => (focused = 'main')}
      role="presentation"
    >
      {#if headed}{@render paneHead(tab, false)}{/if}
      <div class="tbody">
        {#if tab.deferred}
          <div class="deferred">
            <Icon name="term" size={28} />
            <b>{tabTitle(tab)}</b>
            <span class="mut">{t('app.termView.restored')}</span>
            <button class="btn pri" onclick={() => (tab.deferred = false)}><Icon name="bolt" size={14} />{tab.kind === 'local' ? t('app.termView.startShell') : t('common.actions.connect')}</button>
          </div>
        {:else}
          <Terminal
            bind:this={mainTerm}
            {tab}
            active={active && (!splitTab || focused === 'main')}
            {production}
            oncwd={(p) => {
              cwd = p;
              store.updateTab(tab.id, { cwd: p });
            }}
          />
        {/if}
        {#if !headed && !tab.companion}<div class="corner">{@render filesButton()}</div>{/if}
      </div>
    </div>
    {#if splitTab}
      <div class="divider" class:on={dragging === 'split'} onpointerdown={(e) => startDrag('split', e)} ondblclick={resetRatio} role="separator" aria-orientation="vertical" aria-label={t('app.termView.resizeSplit')} title={t('app.termView.resizeSplitTitle')}></div>
      <div
        class="tpane second"
        class:prod={production}
        class:dim={focused !== 'split'}
        onpointerdown={() => (focused = 'split')}
        onfocusin={() => (focused = 'split')}
        role="presentation"
        in:slideIn={{ x: 12 }}
      >
        {@render paneHead(splitTab, true)}
        <div class="tbody">
          <Terminal
            bind:this={splitTerm}
            tab={splitTab}
            owner={tab}
            active={active && focused === 'split'}
            {production}
            oncwd={(p) => (splitCwd = p)}
            onclosepane={closeSplit}
          />
        </div>
      </div>
    {/if}
  </div>
  {#if tab.companion}
    <div class="divider" class:on={dragging === 'files'} onpointerdown={(e) => startDrag('files', e)} role="separator" aria-orientation="vertical" aria-label={t('app.termView.resizeFiles')}></div>
    <div class="fpane" style="width:{paneWidth}px" in:slideIn out:slideOut>
      <div class="fhead">
        <Icon name="folder" size={14} />
        <span class="grow ellipsis">{tab.kind === 'local' ? t('app.thisComputer') : host?.label}</span>
        {#if follow}<span class="chip" title={t('app.termView.followsTitle')}><Icon name="sync" size={11} />{t('app.termView.follows')}</span>{/if}
        <button class="iconbtn" title={t('app.termView.openFullSftp')} onclick={() => tab.hostId && store.openSftp(tab.hostId, follow)} disabled={!tab.hostId}><Icon name="external" size={14} /></button>
        <button class="iconbtn" title={t('app.withShortcut', { label: t('common.actions.hide'), key: filesKey })} onclick={() => (tab.companion = false)}><Icon name="x" size={14} /></button>
      </div>
      <div class="fbody">
        <FilePane hostId={tab.kind === 'local' ? null : (tab.hostId ?? null)} {follow} compact {active} />
      </div>
    </div>
  {/if}
</div>

<style>
  .ws { position: absolute; inset: 0; display: flex; min-width: 0; }
  .ws.resizing { cursor: col-resize; user-select: none; -webkit-user-select: none; }
  .ws.resizing :global(.xterm) { pointer-events: none; }
  .terms { position: relative; flex: 1; min-width: 0; display: flex; }
  .tpane { position: relative; flex: 1; min-width: 0; display: flex; flex-direction: column; }
  .tbody { position: relative; flex: 1; min-height: 0; }
  .phead { height: 28px; flex: none; display: flex; align-items: center; gap: 6px; padding: 0 8px 0 12px; background: var(--chrome); border-bottom: 1px solid var(--line); color: var(--muted); font-size: 12px; }
  .tpane.prod .phead { box-shadow: inset 0 2px 0 var(--accent); }
  /* the terminal you are not typing in steps back a little */
  .tpane :global(.xterm) { transition: opacity var(--t-base) var(--ease-out); }
  .tpane.dim :global(.xterm) { opacity: 0.8; }
  .envtag { flex: none; font: 700 10px/1 var(--ui); letter-spacing: 0.1em; color: var(--accent); background: var(--soft); padding: 4px 7px; border-radius: 4px; }
  .filesbtn { flex: none; width: 24px; height: 22px; border-radius: 6px; border: 1px solid var(--line); background: var(--card); color: var(--muted); display: grid; place-items: center; cursor: pointer; opacity: 0.75; transition: opacity var(--t-fast) var(--ease-out), color var(--t-fast) var(--ease-out); }
  .filesbtn:hover { color: var(--fg); opacity: 1; }
  .corner { position: absolute; top: 6px; right: 10px; z-index: 3; }
  .divider { width: 5px; margin: 0 -2px; cursor: col-resize; z-index: 4; position: relative; flex: none; touch-action: none; }
  .divider::after { content: ''; position: absolute; left: 2px; top: 0; bottom: 0; width: 1px; background: var(--line); transition: background-color var(--t-fast) var(--ease-out); }
  .divider:hover::after, .divider.on::after { background: var(--accent); width: 2px; left: 1.5px; }
  .deferred { position: absolute; inset: 0; display: flex; flex-direction: column; align-items: center; justify-content: center; gap: 10px; background: var(--tbg); color: var(--muted); }
  .deferred b { color: var(--fg); font-size: 15px; }
  .fpane { flex: none; display: flex; flex-direction: column; min-width: 0; background: var(--bg); }
  .fhead { height: 34px; flex: none; display: flex; align-items: center; gap: 8px; padding: 0 8px 0 12px; border-bottom: 1px solid var(--line); color: var(--muted); font-size: 12.5px; }
  .fhead span.grow { color: var(--fg); font-weight: 600; }
  .fbody { flex: 1; min-height: 0; display: flex; flex-direction: column; position: relative; }
</style>
