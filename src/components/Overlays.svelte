<script lang="ts">
  // Context menu + toasts.
  import Icon from './Icon.svelte';
  import { store } from '../lib/state.svelte';
  import { isTopModal, popModal, pushModal } from '../lib/modalStack';

  let menuEl: HTMLDivElement | undefined = $state();
  let pos = $state({ x: 0, y: 0 });

  $effect(() => {
    const m = store.menu;
    if (!m) return;
    pos = { x: m.x, y: m.y };
    setTimeout(() => {
      if (!menuEl) return;
      const r = menuEl.getBoundingClientRect();
      pos = { x: Math.min(m.x, window.innerWidth - r.width - 8), y: Math.min(m.y, window.innerHeight - r.height - 8) };
    }, 0);
  });

  function close() {
    store.menu = null;
  }

  let askValue = $state('');
  let askInput: HTMLInputElement | undefined = $state();
  let askModal = 0;
  $effect(() => {
    const a = store.askDialog;
    if (a) {
      askValue = a.input ?? '';
      askModal = pushModal();
      setTimeout(() => (askInput ? askInput.select() : null), 30);
      return () => popModal(askModal);
    }
  });
  function answer(ok: boolean) {
    const a = store.askDialog;
    if (!a) return;
    store.askDialog = null;
    a.resolve(ok ? (a.input !== undefined ? askValue : '') : null);
  }
  const askBlocked = $derived(!!store.askDialog && ((store.askDialog.typeToConfirm !== undefined && askValue.trim() !== store.askDialog.typeToConfirm) || (store.askDialog.input !== undefined && store.askDialog.typeToConfirm === undefined && !askValue.trim())));
</script>

<svelte:window
  onmousedown={(e) => { if (store.menu && menuEl && !menuEl.contains(e.target as Node)) close(); }}
  onkeydown={(e) => { if (e.key === 'Escape' && store.menu) close(); else if (e.key === 'Escape' && store.askDialog && isTopModal(askModal)) { e.stopPropagation(); answer(false); } }}
  onblur={close}
/>

{#if store.menu}
  <div class="menu" bind:this={menuEl} style="left:{pos.x}px; top:{pos.y}px" role="menu">
    {#each store.menu.items as it}
      {#if it.separator}<hr />
      {:else if it.header}<div class="mh">{it.header}</div>
      {:else}
        <button class:dg={it.danger} disabled={it.disabled} role="menuitem" onclick={() => { close(); it.run?.(); }}>
          {#if it.icon}<Icon name={it.icon} size={14} />{:else}<span style="width:14px"></span>{/if}
          <span class="grow ellipsis">{it.label}</span>
          {#if it.kbd}<span class="kbd">{it.kbd}</span>{/if}
        </button>
      {/if}
    {/each}
  </div>
{/if}

{#if store.askDialog}
  {@const a = store.askDialog}
  <div class="overlay" role="presentation" style="z-index: 250">
    <form class="dlg" class:danger={a.danger} style="width: min(480px, 94vw)" onsubmit={(e) => { e.preventDefault(); if (!askBlocked) answer(true); }}>
      <div class="dh">{#if !a.danger}<Icon name="info" class="acc" />{:else}<Icon name="alert" />{/if}{a.title}</div>
      <div class="db">
        {#if a.message}<p class="selectable" style="white-space: pre-wrap">{a.message}</p>{/if}
        {#if a.input !== undefined || a.typeToConfirm !== undefined}
          {#if a.typeToConfirm !== undefined}<label class="label" for="ask-in">Type <b class="mono">{a.typeToConfirm}</b> to confirm</label>{/if}
          <input id="ask-in" class="input" bind:this={askInput} bind:value={askValue} placeholder={a.placeholder ?? ''} spellcheck="false" autocomplete="off"
            onkeydown={(e) => { if (e.key === 'Escape') { e.stopPropagation(); answer(false); } }} />
        {/if}
      </div>
      <div class="df"><span class="grow"></span>
        <button type="button" class="btn" onclick={() => answer(false)}>{a.cancel ?? 'Cancel'}</button>
        <button type="submit" class="btn pri" class:danger={a.danger} disabled={askBlocked}>{a.confirm ?? 'OK'}</button>
      </div>
    </form>
  </div>
{/if}

<div class="toasts" aria-live="polite">
  {#each store.toasts as t (t.id)}
    <div class="toast {t.kind}">
      <span class="ti"><Icon name={t.kind === 'success' ? 'check' : t.kind === 'error' ? 'alert' : t.kind === 'warning' ? 'alert' : 'info'} size={16} /></span>
      <div class="grow selectable"><b>{t.title}</b>{#if t.body}<small>{t.body}</small>{/if}</div>
      {#if t.action}<button class="btn sm" onclick={() => { t.action!.run(); store.dismissToast(t.id); }}>{t.action.label}</button>{/if}
      <button class="iconbtn" onclick={() => store.dismissToast(t.id)} aria-label="Dismiss"><Icon name="x" size={13} /></button>
    </div>
  {/each}
</div>
