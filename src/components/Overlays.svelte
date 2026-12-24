<script lang="ts">
  // Context menu + toasts.
  import Icon from './Icon.svelte';
  import { store, toastTime, type Toast } from '../lib/state.svelte';
  import { isTopModal, popModal, pushModal } from '../lib/modalStack';
  import { fadeOut, flip, popOut, slideOut } from '../lib/motion';
  import { trapFocus } from '../lib/focus';
  import { t, tParts } from '../lib/i18n.svelte';

  let menuEl: HTMLDivElement | undefined = $state();
  /** ox/oy: where the click was, relative to the menu, so it grows out of the cursor. */
  let pos = $state({ x: 0, y: 0, ox: 0, oy: 0 });

  // Keyboard: the open menu takes focus (arrows move, Enter picks, Escape closes) and
  // gives it back to whatever had it (a terminal, a tree row…) when it closes.
  let menuReturn: HTMLElement | null = null;
  $effect(() => {
    const open = !!store.menu;
    if (open) {
      if (!menuReturn) menuReturn = document.activeElement instanceof HTMLElement ? document.activeElement : null;
      setTimeout(() => menuEl?.focus({ preventScroll: true }), 0);
    } else if (menuReturn) {
      const back = menuReturn;
      menuReturn = null;
      setTimeout(() => {
        const at = document.activeElement;
        if (back.isConnected && (!at || at === document.body || !at.isConnected)) back.focus({ preventScroll: true });
      }, 0);
    }
  });

  function menuKey(e: KeyboardEvent) {
    if (!menuEl) return;
    const items = [...menuEl.querySelectorAll<HTMLButtonElement>('button:not(:disabled)')];
    if (!items.length) return;
    const i = items.indexOf(document.activeElement as HTMLButtonElement);
    let next = -1;
    if (e.key === 'ArrowDown') next = i < 0 ? 0 : (i + 1) % items.length;
    else if (e.key === 'ArrowUp') next = i <= 0 ? items.length - 1 : i - 1;
    else if (e.key === 'Home') next = 0;
    else if (e.key === 'End') next = items.length - 1;
    else if (e.key === 'Tab') {
      e.preventDefault();
      close();
      return;
    }
    if (next >= 0) {
      e.preventDefault();
      items[next].focus();
    }
  }

  $effect(() => {
    const m = store.menu;
    if (!m || !menuEl) return;
    // Effects run after the DOM update and before paint: measure now, so the menu shows up
    // already in place instead of jumping. Its width doesn't depend on where it sits.
    // offset sizes, not getBoundingClientRect: the entrance scale would shrink the box.
    const x = Math.max(8, Math.min(m.x, window.innerWidth - menuEl.offsetWidth - 8));
    const y = Math.max(8, Math.min(m.y, window.innerHeight - menuEl.offsetHeight - 8));
    pos = { x, y, ox: m.x - x, oy: m.y - y };
  });

  function close() {
    store.menu = null;
  }

  /** Takes a toast away when its time is up. Pointing at it or focusing it stops the count;
   *  it then goes on where it was, never with less than two seconds left. */
  function expires(node: HTMLElement, toast: Toast) {
    let left = toastTime(toast);
    let since = 0;
    let timer: ReturnType<typeof setTimeout> | undefined;
    let hover = false;
    let focus = false;
    const update = () => {
      if (hover || focus) {
        if (timer === undefined) return;
        clearTimeout(timer);
        timer = undefined;
        left = Math.max(2000, left - (Date.now() - since));
      } else if (timer === undefined) {
        since = Date.now();
        timer = setTimeout(() => store.dismissToast(toast.id), left);
      }
    };
    const enter = () => { hover = true; update(); };
    const leave = () => { hover = false; update(); };
    const focusIn = () => { focus = true; update(); };
    const focusOut = () => { focus = false; update(); };
    node.addEventListener('pointerenter', enter);
    node.addEventListener('pointerleave', leave);
    node.addEventListener('focusin', focusIn);
    node.addEventListener('focusout', focusOut);
    update();
    return { destroy: () => clearTimeout(timer) };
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
  onmousedown={(e) => { if (store.menu && menuEl && !(e.target instanceof Node && menuEl.contains(e.target))) close(); }}
  onkeydown={(e) => { if (e.key === 'Escape' && store.menu) close(); else if (e.key === 'Escape' && store.askDialog && isTopModal(askModal)) { e.stopPropagation(); answer(false); } }}
  onblur={close}
/>

{#if store.menu}
  <div class="menu" bind:this={menuEl} tabindex="-1" onkeydown={menuKey} style="left:{pos.x}px; top:{pos.y}px; --origin: {pos.ox}px {pos.oy}px" role="menu" out:fadeOut={{ duration: 90 }}>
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
  <div class="overlay" role="presentation" style="z-index: 250" out:fadeOut>
    <form class="dlg" class:danger={a.danger} style="width: min(480px, 94vw)" out:popOut use:trapFocus={{ initial: a.input !== undefined || a.typeToConfirm !== undefined ? '#ask-in' : a.danger ? '.df .btn:not(.pri)' : '.df .btn.pri' }} onsubmit={(e) => { e.preventDefault(); if (!askBlocked) answer(true); }}>
      <div class="dh">{#if !a.danger}<Icon name="info" class="acc" />{:else}<Icon name="alert" />{/if}{a.title}</div>
      <div class="db">
        {#if a.message}<p class="selectable" style="white-space: pre-wrap">{a.message}</p>{/if}
        {#if a.input !== undefined || a.typeToConfirm !== undefined}
          {#if a.typeToConfirm !== undefined}<label class="label" for="ask-in">{#each tParts('app.ask.typeToConfirm', { text: a.typeToConfirm }) as part, i (i)}{#if part.tag}<b class="mono">{part.text}</b>{:else}{part.text}{/if}{/each}</label>{/if}
          <input id="ask-in" class="input" type={a.password ? 'password' : 'text'} bind:this={askInput} bind:value={askValue} placeholder={a.placeholder ?? ''} spellcheck="false" autocomplete="off"
            onkeydown={(e) => { if (e.key === 'Escape') { e.stopPropagation(); answer(false); } }} />
        {/if}
      </div>
      <div class="df"><span class="grow"></span>
        <button type="button" class="btn" onclick={() => answer(false)}>{a.cancel ?? t('common.actions.cancel')}</button>
        <button type="submit" class="btn pri" class:danger={a.danger} disabled={askBlocked}>{a.confirm ?? t('common.actions.ok')}</button>
      </div>
    </form>
  </div>
{/if}

<div class="toasts" aria-live="polite">
  {#each store.toasts as toast (toast.id)}
    <div class="toast {toast.kind}" use:expires={toast} animate:flip out:slideOut={{ x: 28 }}>
      <span class="ti"><Icon name={toast.kind === 'success' ? 'check' : toast.kind === 'error' ? 'alert' : toast.kind === 'warning' ? 'alert' : 'info'} size={16} /></span>
      <div class="grow selectable"><b>{toast.title}</b>{#if toast.body}<small>{toast.body}</small>{/if}</div>
      {#if toast.action}<button class="btn sm" onclick={() => { toast.action!.run(); store.dismissToast(toast.id); }}>{toast.action.label}</button>{/if}
      <button class="iconbtn" onclick={() => store.dismissToast(toast.id)} aria-label={t('common.actions.dismiss')}><Icon name="x" size={13} /></button>
    </div>
  {/each}
</div>
