<script lang="ts">
  // Generate a new key pair. The passphrase itself is asked in the secure window.
  import { onMount } from 'svelte';
  import Modal from '../../components/Modal.svelte';
  import Icon from '../../components/Icon.svelte';
  import { api } from '../../lib/api';
  import { t } from '../../lib/i18n.svelte';
  import { store } from '../../lib/state.svelte';
  import type * as T from '../../lib/types';
  import { KEY_ALGORITHMS } from './HostsUtil';

  let { onclose, ondone }: { onclose: () => void; ondone: (k: T.KeyRecord) => void } = $props();


  let name = $state('');
  let algorithm = $state('ed25519');
  let comment = $state(`${store.settings?.deviceName || store.app?.deviceName || 'watermelon'}`);
  let protect = $state(true);
  let busy = $state(false);
  let error = $state<string | null>(null);
  let nameEl: HTMLInputElement | undefined = $state();

  onMount(() => setTimeout(() => nameEl?.focus(), 30));

  const taken = $derived(store.keys.some((k) => k.name.toLowerCase() === name.trim().toLowerCase()));

  async function go() {
    error = null;
    const n = name.trim();
    if (!n) {
      error = t('keys.generate.needName');
      return;
    }
    if (taken) {
      error = t('keys.generate.taken');
      return;
    }
    busy = true;
    try {
      const k = await api.keyGenerate(n, algorithm, comment.trim(), protect);
      store.toast('success', t('keys.generate.done', { name: k.name }), protect ? t('keys.generate.protected') : t('keys.generate.unprotected'));
      ondone(k);
    } catch (e) {
      store.error(t('keys.generate.failed'), e);
    } finally {
      busy = false;
    }
  }
</script>

<Modal title={t('keys.generate.title')} icon="key" width={520} onclose={busy ? null : onclose}>
  <div class="field">
    <label for="kg-name">{t('keys.generate.name')}</label>
    <input id="kg-name" bind:this={nameEl} class="input" bind:value={name} placeholder="work-ed25519" onkeydown={(e) => e.key === 'Enter' && go()} aria-invalid={taken} />
    {#if taken}<span class="err">{t('keys.generate.taken')}</span>{/if}
  </div>
  <div class="field">
    <span class="label">{t('keys.generate.algorithm')}</span>
    <div class="algs" role="radiogroup" aria-label={t('keys.generate.algorithm')}>
      {#each KEY_ALGORITHMS as a (a.id)}
        <button class="alg" class:on={algorithm === a.id} role="radio" aria-checked={algorithm === a.id} onclick={() => (algorithm = a.id)}>
          <span class="rd"></span>
          <span class="grow"><b>{a.label}</b><small>{a.hint}</small></span>
        </button>
      {/each}
    </div>
  </div>
  <div class="field">
    <label for="kg-comment">{t('keys.generate.comment')}</label>
    <input id="kg-comment" class="input mono" bind:value={comment} placeholder={t('keys.generate.commentPlaceholder')} />
    <span class="hint">{t('keys.generate.commentHint')}</span>
  </div>
  <div class="card">
    <div class="opt">
      <div class="t"><b>{t('keys.generate.protect')}</b><small>{t('keys.generate.protectHint')}</small></div>
      <button class="toggle" class:on={protect} role="switch" aria-checked={protect} aria-label={t('keys.generate.protect')} onclick={() => (protect = !protect)}></button>
    </div>
  </div>
  {#if !protect}<div class="banner warn"><Icon name="alert" />{t('keys.generate.noPassphraseWarning')}</div>{/if}
  {#if error}<div class="banner err"><Icon name="alert" />{error}</div>{/if}
  {#snippet footer()}
    <span class="grow"></span>
    <button class="btn" onclick={onclose} disabled={busy}>{t('common.actions.cancel')}</button>
    <button class="btn pri" onclick={go} disabled={busy || taken}>{#if busy}<span class="spinner"></span>{:else}<Icon name="plus" size={14} />{/if}{t('keys.generate.submit')}</button>
  {/snippet}
</Modal>

<style>
  .algs { display: flex; flex-direction: column; border: 1px solid var(--line); border-radius: var(--rad-s); overflow: hidden; }
  .alg { display: flex; align-items: center; gap: 11px; padding: 8px 12px; background: none; border: none; border-bottom: 1px solid var(--line2); text-align: left; cursor: pointer; color: var(--fg); }
  .alg:last-child { border-bottom: none; }
  .alg:hover { background: color-mix(in srgb, var(--fg) 3%, transparent); }
  .alg.on { background: var(--soft2); }
  .alg b { display: block; font-weight: 600; font-size: 12.5px; }
  .alg small { display: block; color: var(--muted); font-size: 11.5px; }
  .rd { width: 15px; height: 15px; border-radius: 50%; border: 1.5px solid var(--muted); flex: none; }
  .alg.on .rd { border: 5px solid var(--accent); }
</style>
