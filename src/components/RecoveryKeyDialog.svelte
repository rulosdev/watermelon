<script lang="ts">
  // Settings → Security: make, replace or remove the recovery key. Each asks for the
  // master password first; a new key is shown once.
  import Modal from './Modal.svelte';
  import Icon from './Icon.svelte';
  import RecoveryKeyView from './RecoveryKeyView.svelte';
  import { api, errorMessage } from '../lib/api';
  import { store } from '../lib/state.svelte';

  let { mode, onclose }: { mode: 'create' | 'replace' | 'remove'; onclose: () => void } = $props();

  let password = $state('');
  let busy = $state(false);
  let error = $state<string | null>(null);
  let key = $state<string | null>(null);
  let saved = $state(false);
  let pwEl: HTMLInputElement | undefined = $state();

  $effect(() => {
    setTimeout(() => pwEl?.focus(), 60);
  });

  const title = $derived(mode === 'remove' ? 'Remove the recovery key' : mode === 'replace' ? 'Replace the recovery key' : 'Create a recovery key');

  async function submit(e: Event) {
    e.preventDefault();
    if (!password || busy) return;
    busy = true;
    error = null;
    try {
      if (mode === 'remove') {
        await api.vaultRecoveryRemove(password);
        store.toast('success', 'Recovery key removed', 'Only your master password opens this vault now.');
        await store.refreshApp();
        onclose();
      } else {
        key = await api.vaultRecoveryCreate(password);
        await store.refreshApp();
      }
    } catch (err) {
      error = errorMessage(err);
    } finally {
      password = '';
      busy = false;
    }
  }

  function done() {
    key = null;
    onclose();
    store.toast('success', mode === 'replace' ? 'New recovery key saved' : 'Recovery key saved', mode === 'replace' ? 'The old one no longer works.' : undefined);
  }
</script>

<Modal {title} icon={mode === 'remove' ? 'trash' : 'key'} width={520} onclose={key || busy ? null : onclose}>
  {#if key}
    <p>This key opens your vault if you forget the master password. <b>It is shown only now.</b> Anyone who has it can open the vault, so keep it as safe as the password itself.</p>
    <RecoveryKeyView value={key} bind:saved />
  {:else}
    <form id="rk-form" class="col" onsubmit={submit}>
      {#if mode === 'remove'}
        <p>Without a recovery key, a forgotten master password means starting over with an empty vault.</p>
      {:else if mode === 'replace'}
        <p>A new key is made and the old one stops working right away.</p>
      {:else}
        <p>A recovery key is a second way to open this vault: if you forget the master password, it lets you set a new one. You see it once and keep it somewhere safe, away from this computer.</p>
      {/if}
      <div class="field">
        <label for="rk-pw">Master password</label>
        <input id="rk-pw" bind:this={pwEl} class="input" type="password" autocomplete="current-password" bind:value={password} disabled={busy} />
      </div>
      {#if error}<div class="banner err"><Icon name="alert" size={15} />{error}</div>{/if}
    </form>
  {/if}

  {#snippet footer()}
    <span class="grow"></span>
    {#if key}
      <button class="btn pri" onclick={done} disabled={!saved}><Icon name="check" size={14} />Done</button>
    {:else}
      <button class="btn" onclick={onclose} disabled={busy}>Cancel</button>
      <button class="btn pri" class:danger={mode === 'remove'} type="submit" form="rk-form" disabled={!password || busy}>
        {#if busy}<span class="spinner"></span>{/if}{mode === 'remove' ? 'Remove' : mode === 'replace' ? 'Make a new key' : 'Create key'}
      </button>
    {/if}
  {/snippet}
</Modal>
