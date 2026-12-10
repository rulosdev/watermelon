<script lang="ts">
  // Export a key to a file: the OpenSSH private key (keeps its passphrase) or the public key.
  import Modal from '../../components/Modal.svelte';
  import Icon from '../../components/Icon.svelte';
  import { api, errorKind, pickFile } from '../../lib/api';
  import { t } from '../../lib/i18n.svelte';
  import { store } from '../../lib/state.svelte';
  import type * as T from '../../lib/types';

  let { key, onclose }: { key: T.KeyInfo; onclose: () => void } = $props();

  let format = $state<'openssh' | 'public'>('public');
  let busy = $state(false);

  const fileName = $derived(`${key.name.replace(/[^\w.-]+/g, '_')}${format === 'public' ? '.pub' : ''}`);

  async function go() {
    const path = await pickFile({ save: true, title: format === 'public' ? t('keys.export.savePublic') : t('keys.export.savePrivate'), defaultPath: fileName });
    if (!path) return;
    busy = true;
    try {
      await api.keyExport(key.id, path, format);
      store.toast('success', format === 'public' ? t('keys.export.publicSaved') : t('keys.export.privateSaved'), path);
      onclose();
    } catch (e) {
      // closing the master password window is not a failure
      if (errorKind(e) !== 'cancelled') store.error(t('keys.export.failed'), e);
    } finally {
      busy = false;
    }
  }
</script>

<Modal title={t('keys.export.title', { name: key.name })} icon="upload" width={500} onclose={busy ? null : onclose}>
  <div class="field">
    <span class="label">{t('keys.export.what')}</span>
    <div class="seg" role="radiogroup" aria-label={t('keys.export.format')}>
      <button class:on={format === 'public'} role="radio" aria-checked={format === 'public'} onclick={() => (format = 'public')}>{t('keys.export.public')}</button>
      <button class:on={format === 'openssh'} role="radio" aria-checked={format === 'openssh'} onclick={() => (format = 'openssh')}>{t('keys.export.private')}</button>
    </div>
  </div>
  {#if format === 'public'}
    <p class="mut">{t('keys.export.publicNote')}</p>
  {:else if key.hasPassphrase}
    <div class="banner"><Icon name="lock" class="acc" /><span>{t('keys.export.privateNote')}</span></div>
  {:else}
    <div class="banner warn"><Icon name="alert" /><span>{t('keys.export.privateNoPassphrase')}</span></div>
  {/if}
  {#snippet footer()}
    <span class="grow"></span>
    <button class="btn" onclick={onclose} disabled={busy}>{t('common.actions.cancel')}</button>
    <button class="btn pri" onclick={go} disabled={busy}>{#if busy}<span class="spinner"></span>{:else}<Icon name="upload" size={14} />{/if}{t('keys.export.chooseFile')}</button>
  {/snippet}
</Modal>
