<script lang="ts">
  // Export a key to a file: the OpenSSH private key (keeps its passphrase) or the public key.
  import Modal from '../../components/Modal.svelte';
  import Icon from '../../components/Icon.svelte';
  import { api, errorKind, pickFile } from '../../lib/api';
  import { store } from '../../lib/state.svelte';
  import type * as T from '../../lib/types';

  let { key, onclose }: { key: T.KeyInfo; onclose: () => void } = $props();

  let format = $state<'openssh' | 'public'>('public');
  let busy = $state(false);

  const fileName = $derived(`${key.name.replace(/[^\w.-]+/g, '_')}${format === 'public' ? '.pub' : ''}`);

  async function go() {
    const path = await pickFile({ save: true, title: format === 'public' ? 'Save public key' : 'Save private key', defaultPath: fileName });
    if (!path) return;
    busy = true;
    try {
      await api.keyExport(key.id, path, format);
      store.toast('success', format === 'public' ? 'Public key saved' : 'Private key saved', path);
      onclose();
    } catch (e) {
      // closing the master password window is not a failure
      if (errorKind(e) !== 'cancelled') store.error('Export failed', e);
    } finally {
      busy = false;
    }
  }
</script>

<Modal title="Export {key.name}" icon="upload" width={500} onclose={busy ? null : onclose}>
  <div class="field">
    <span class="label">What to export</span>
    <div class="seg" role="radiogroup" aria-label="Export format">
      <button class:on={format === 'public'} role="radio" aria-checked={format === 'public'} onclick={() => (format = 'public')}>Public key</button>
      <button class:on={format === 'openssh'} role="radio" aria-checked={format === 'openssh'} onclick={() => (format = 'openssh')}>Private key (OpenSSH)</button>
    </div>
  </div>
  {#if format === 'public'}
    <p class="mut">The public half, safe to share. Servers list it in ~/.ssh/authorized_keys.</p>
  {:else if key.hasPassphrase}
    <div class="banner"><Icon name="lock" class="acc" /><span>Watermelon asks for your master password first, in its own window. The file keeps the key's passphrase.</span></div>
  {:else}
    <div class="banner warn"><Icon name="alert" /><span>This key has no passphrase. Anyone who gets the file can sign in wherever the key is installed. Consider adding a passphrase first. Watermelon asks for your master password before saving it.</span></div>
  {/if}
  {#snippet footer()}
    <span class="grow"></span>
    <button class="btn" onclick={onclose} disabled={busy}>Cancel</button>
    <button class="btn pri" onclick={go} disabled={busy}>{#if busy}<span class="spinner"></span>{:else}<Icon name="upload" size={14} />{/if}Choose file…</button>
  {/snippet}
</Modal>
