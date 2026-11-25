<script lang="ts">
  import { onDestroy, type Snippet } from 'svelte';
  import Icon from './Icon.svelte';
  import { isTopModal, popModal, pushModal } from '../lib/modalStack';
  import { fadeOut, popOut } from '../lib/motion';

  let {
    title,
    icon = null,
    width = 520,
    danger = false,
    onclose = null,
    children,
    footer = null,
    header = null,
  }: {
    title: string;
    icon?: string | null;
    width?: number;
    danger?: boolean;
    onclose?: (() => void) | null;
    children: Snippet;
    footer?: Snippet | null;
    header?: Snippet | null;
  } = $props();

  const modalId = pushModal();
  onDestroy(() => popModal(modalId));

  function key(e: KeyboardEvent) {
    if (e.key === 'Escape' && onclose && isTopModal(modalId)) {
      e.stopPropagation();
      onclose();
    }
  }
</script>

<svelte:window onkeydown={key} />

<div class="overlay" role="presentation" out:fadeOut|global onmousedown={(e) => { if (e.target === e.currentTarget && onclose) onclose(); }}>
  <div class="dlg" class:danger style="width: min({width}px, 96vw)" role="dialog" aria-modal="true" aria-label={title} out:popOut|global>
    <div class="dh">
      {#if icon}<Icon name={icon} class={danger ? '' : 'acc'} />{/if}
      <span class="grow ellipsis">{title}</span>
      {#if header}{@render header()}{/if}
      {#if onclose}
        <button class="iconbtn" onclick={onclose} aria-label="Close"><Icon name="x" /></button>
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
