<script lang="ts">
  import Terminal from '../components/Terminal.svelte';
  import FilePane from '../components/FilePane.svelte';
  import Icon from '../components/Icon.svelte';
  import { store, type Tab } from '../lib/state.svelte';
  import { slideIn, slideOut } from '../lib/motion';

  let { tab, active }: { tab: Tab; active: boolean } = $props();

  let cwd = $state<string | null>(null);
  let paneWidth = $state(Number(localStorage.getItem('wm.companionWidth')) || 420);
  let dragging = $state(false);
  let box: HTMLDivElement;

  const host = $derived(store.hostById(tab.hostId));
  const production = $derived(store.envOf(host) === 'production');

  function startDrag(e: PointerEvent) {
    dragging = true;
    (e.target as HTMLElement).setPointerCapture(e.pointerId);
  }
  function onDrag(e: PointerEvent) {
    if (!dragging) return;
    const r = box.getBoundingClientRect();
    paneWidth = Math.min(Math.max(260, r.right - e.clientX), r.width - 300);
  }
  function endDrag() {
    if (!dragging) return;
    dragging = false;
    localStorage.setItem('wm.companionWidth', String(Math.round(paneWidth)));
  }
</script>

<div class="ws" bind:this={box} onpointermove={onDrag} onpointerup={endDrag} role="presentation">
  <div class="tpane" class:prod={production}>
    {#if production}<span class="envtag">PRODUCTION</span>{/if}
    {#if tab.deferred}
      <div class="deferred">
        <Icon name="term" size={28} />
        <b>{tab.title}</b>
        <span class="mut">Restored from your last session.</span>
        <button class="btn pri" onclick={() => (tab.deferred = false)}><Icon name="bolt" size={14} />{tab.kind === 'local' ? 'Start shell' : 'Connect'}</button>
      </div>
    {:else}
      <Terminal {tab} {active} {production} oncwd={(p) => { cwd = p; store.updateTab(tab.id, { cwd: p }); }} />
    {/if}
    {#if !tab.companion}
      <button class="filesbtn" title="Files beside the terminal (Ctrl+Shift+F)" onclick={() => (tab.companion = true)}>
        <Icon name="folder" size={14} />
      </button>
    {/if}
  </div>
  {#if tab.companion}
    <div class="divider" class:on={dragging} onpointerdown={startDrag} role="separator" aria-orientation="vertical"></div>
    <div class="fpane" style="width:{paneWidth}px" in:slideIn out:slideOut>
      <div class="fhead">
        <Icon name="folder" size={14} />
        <span class="grow ellipsis">{tab.kind === 'local' ? 'This computer' : host?.label}</span>
        {#if cwd}<span class="chip" title="The file pane follows the shell's folder"><Icon name="sync" size={11} />Follows terminal</span>{/if}
        <button class="iconbtn" title="Open in a full SFTP tab" onclick={() => tab.hostId && store.openSftp(tab.hostId, cwd)} disabled={!tab.hostId}><Icon name="external" size={14} /></button>
        <button class="iconbtn" title="Hide" onclick={() => (tab.companion = false)}><Icon name="x" size={14} /></button>
      </div>
      <div class="fbody">
        <FilePane hostId={tab.kind === 'local' ? null : (tab.hostId ?? null)} follow={cwd} compact active={active} />
      </div>
    </div>
  {/if}
</div>

<style>
  .ws { position: absolute; inset: 0; display: flex; min-width: 0; }
  .tpane { position: relative; flex: 1; min-width: 0; }
  .tpane.prod { box-shadow: inset 0 2px 0 var(--accent); }
  .envtag { position: absolute; top: 8px; right: 40px; z-index: 3; font: 700 10px/1 var(--ui); letter-spacing: 0.1em; color: var(--accent); background: var(--soft); padding: 4px 7px; border-radius: 4px; pointer-events: none; }
  .filesbtn { position: absolute; top: 6px; right: 10px; z-index: 3; width: 24px; height: 24px; border-radius: 6px; border: 1px solid var(--line); background: var(--card); color: var(--muted); display: grid; place-items: center; cursor: pointer; opacity: 0.75; }
  .filesbtn:hover { color: var(--fg); opacity: 1; }
  .divider { width: 5px; margin: 0 -2px; cursor: col-resize; z-index: 4; position: relative; }
  .divider::after { content: ''; position: absolute; left: 2px; top: 0; bottom: 0; width: 1px; background: var(--line); }
  .divider:hover::after, .divider.on::after { background: var(--accent); width: 2px; left: 1.5px; }
  .deferred { position: absolute; inset: 0; display: flex; flex-direction: column; align-items: center; justify-content: center; gap: 10px; background: var(--tbg); color: var(--muted); }
  .deferred b { color: var(--fg); font-size: 15px; }
  .fpane { flex: none; display: flex; flex-direction: column; min-width: 0; background: var(--bg); }
  .fhead { height: 34px; flex: none; display: flex; align-items: center; gap: 8px; padding: 0 8px 0 12px; border-bottom: 1px solid var(--line); color: var(--muted); font-size: 12.5px; }
  .fhead span.grow { color: var(--fg); font-weight: 600; }
  .fbody { flex: 1; min-height: 0; display: flex; flex-direction: column; position: relative; }
</style>
