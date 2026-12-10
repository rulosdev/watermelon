<script lang="ts">
  import { onDestroy, type Snippet } from 'svelte';
  import Icon from './Icon.svelte';
  import { isTopModal, popModal, pushModal } from '../lib/modalStack';
  import { fadeOut, popOut } from '../lib/motion';
  import { trapFocus } from '../lib/focus';
  import { t } from '../lib/i18n.svelte';

  let {
    title,
    icon = null,
    width = 520,
    danger = false,
    onclose = null,
    children,
    footer = null,
    header = null,
    initial = null,
    onkey = null,
  }: {
    title: string;
    icon?: string | null;
    width?: number;
    danger?: boolean;
    onclose?: (() => void) | null;
    children: Snippet;
    footer?: Snippet | null;
    header?: Snippet | null;
    /** What gets focus when it opens (a CSS selector inside the dialog). By default the
     *  first field, or nothing: a lone button never gets focus, so a stray Enter can't
     *  confirm a delete or a paste. */
    initial?: string | null;
    /** The dialog's own shortcuts (Ctrl+S…). Keys don't leave the dialog, so window
     *  listeners never see them. */
    onkey?: ((e: KeyboardEvent) => void) | null;
  } = $props();

  let overlayEl: HTMLDivElement | undefined = $state();
  const modalId = pushModal(() => overlayEl);
  onDestroy(() => popModal(modalId));

  function key(e: KeyboardEvent) {
    if (e.key === 'Escape' && onclose && isTopModal(modalId)) {
      e.stopPropagation();
      onclose();
    }
  }
</script>

<svelte:window onkeydown={key} />

<!-- Keys typed in the dialog stay in the dialog: sections it's drawn inside (a file list,
     the keys page) have their own Enter/Escape handlers that must not see them. -->
<div class="overlay" bind:this={overlayEl} role="presentation" out:fadeOut|global onkeydown={(e) => {
  onkey?.(e);
  if (e.key === 'Escape' && !e.defaultPrevented && onclose && isTopModal(modalId)) {
    e.preventDefault();
    onclose();
  }
  e.stopPropagation();
}} onmousedown={(e) => { if (e.target === e.currentTarget && onclose) onclose(); }}>
  <div class="dlg" class:danger style="width: min({width}px, 96vw)" role="dialog" aria-modal="true" aria-label={title} out:popOut|global use:trapFocus={{ initial }}>
    <div class="dh">
      {#if icon}<Icon name={icon} class={danger ? '' : 'acc'} />{/if}
      <span class="grow ellipsis">{title}</span>
      {#if header}{@render header()}{/if}
      {#if onclose}
        <button class="iconbtn" onclick={onclose} aria-label={t('common.actions.close')}><Icon name="x" /></button>
      {/if}
    </div>
    <div class="db">
      {@render children()}
    </div>
    {#if footer}
      <div class="df">{@render footer()}</div>
    {/if}
  </div>
</div>
