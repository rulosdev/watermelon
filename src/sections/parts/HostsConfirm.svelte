<script lang="ts">
  // Confirmation dialog for irreversible actions, usable on top of another Modal
  // (the parent passes `onclose={null}` to its own Modal while this one is open, so
  // Escape only closes this one). With `typeToConfirm`, the user must type that text
  // first, which is what destructive actions on production hosts use.
  import type { Snippet } from 'svelte';
  import { onMount } from 'svelte';
  import Modal from '../../components/Modal.svelte';
  import { t, tParts } from '../../lib/i18n.svelte';

  let {
    title,
    confirmLabel,
    danger = true,
    icon = 'alert',
    width = 470,
    typeToConfirm = null,
    onconfirm,
    oncancel,
    children,
  }: {
    title: string;
    confirmLabel?: string;
    danger?: boolean;
    icon?: string;
    width?: number;
    typeToConfirm?: string | null;
    onconfirm: () => void | Promise<void>;
    oncancel: () => void;
    children: Snippet;
  } = $props();

  let typed = $state('');
  let busy = $state(false);
  let inputEl: HTMLInputElement | undefined = $state();
  const blocked = $derived(busy || (!!typeToConfirm && typed.trim() !== typeToConfirm));

  onMount(() => setTimeout(() => inputEl?.focus(), 30));

  async function go() {
    if (blocked) return;
    busy = true;
    try {
      await onconfirm();
    } finally {
      busy = false;
    }
  }
</script>

<Modal {title} {icon} {width} {danger} onclose={busy ? null : oncancel}>
  <div class="msg selectable">{@render children()}</div>
  {#if typeToConfirm}
    <div class="field">
      <label for="hc-type">{#each tParts('hosts.confirm.typeToConfirm', { text: typeToConfirm }) as part, i (i)}{#if part.tag}<b class="mono">{part.text}</b>{:else}{part.text}{/if}{/each}</label>
      <input
        id="hc-type"
        bind:this={inputEl}
        class="input mono"
        bind:value={typed}
        spellcheck="false"
        autocomplete="off"
        onkeydown={(e) => e.key === 'Enter' && go()}
      />
    </div>
  {/if}
  {#snippet footer()}
    <span class="grow"></span>
    <button class="btn" onclick={oncancel} disabled={busy}>{t('common.actions.cancel')}</button>
    <button class="btn pri" class:danger onclick={go} disabled={blocked}>
      {#if busy}<span class="spinner"></span>{/if}{confirmLabel ?? t('hosts.confirm.confirm')}
    </button>
  {/snippet}
</Modal>

<style>
  .msg { display: flex; flex-direction: column; gap: 10px; font-size: 12.5px; line-height: 1.55; }
</style>
