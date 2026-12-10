<script lang="ts">
  // Find private keys in the usual folders and import only the ones the user picks.
  import { onMount } from 'svelte';
  import { SvelteSet } from 'svelte/reactivity';
  import Modal from '../../components/Modal.svelte';
  import Icon from '../../components/Icon.svelte';
  import { api, errorMessage } from '../../lib/api';
  import { t } from '../../lib/i18n.svelte';
  import { store } from '../../lib/state.svelte';
  import type * as T from '../../lib/types';

  let { onclose }: { onclose: () => void } = $props();

  let found = $state<T.FoundKey[]>([]);
  let scanning = $state(true);
  let error = $state<string | null>(null);
  let importing = $state(false);
  let results = $state<Record<string, string>>({});
  const picked = new SvelteSet<string>();

  const known = $derived(new Set(store.keys.map((k) => k.fingerprint)));
  const knownPaths = $derived(new Set(store.keys.map((k) => k.sourcePath).filter((p): p is string => !!p)));
  const isKnown = (k: T.FoundKey) => (!!k.fingerprint && known.has(k.fingerprint)) || knownPaths.has(k.path);

  onMount(scan);

  async function scan() {
    scanning = true;
    error = null;
    results = {};
    try {
      found = await api.keysScan();
      picked.clear();
      for (const k of found) if (!isKnown(k)) picked.add(k.path);
    } catch (e) {
      error = errorMessage(e);
    } finally {
      scanning = false;
    }
  }

  function toggle(p: string) {
    if (picked.has(p)) picked.delete(p);
    else picked.add(p);
  }

  async function importPicked() {
    importing = true;
    let ok = 0;
    for (const k of found.filter((x) => picked.has(x.path))) {
      try {
        await api.keyImport(k.path);
        results[k.path] = 'imported';
        picked.delete(k.path);
        ok++;
      } catch (e) {
        results[k.path] = errorMessage(e);
      }
    }
    importing = false;
    if (ok) store.toast('success', t('keys.scan.imported', { count: ok }));
  }
</script>

<Modal title={t('keys.scan.title')} icon="search" width={680} onclose={importing ? null : onclose}>
  <p class="mut">{t('keys.scan.intro')}</p>
  {#if scanning}
    <div class="banner"><span class="spinner"></span>{t('keys.scan.scanning')}</div>
  {:else if error}
    <div class="banner err"><Icon name="alert" />{error}</div>
  {:else if !found.length}
    <div class="empty"><Icon name="key" size={22} /><h3>{t('keys.scan.emptyTitle')}</h3><p>{t('keys.scan.emptyBody')}</p></div>
  {:else}
    <div class="list fk scroll">
      {#each found as k (k.path)}
        {@const dup = isKnown(k)}
        {@const r = results[k.path]}
        <button class="lr" role="checkbox" aria-checked={picked.has(k.path)} disabled={dup || r === 'imported' || importing} onclick={() => toggle(k.path)}>
          <span class="check" class:on={picked.has(k.path)}></span>
          <Icon name="key" class={dup ? '' : 'acc'} />
          <div class="grow">
            <b class="mono selectable">{k.path}</b>
            <small>{k.algorithm || t('keys.scan.unknownType')}{k.comment ? ` · ${k.comment}` : ''}{k.fingerprint ? ` · ${k.fingerprint}` : ''}</small>
            {#if r && r !== 'imported'}<small class="bad">{r}</small>{/if}
          </div>
          {#if k.encrypted}<span class="chip off">{t('keys.scan.chipPassphrase')}</span>{/if}
          {#if dup}<span class="chip ok">{t('keys.scan.chipDuplicate')}</span>{/if}
          {#if r === 'imported'}<span class="chip ok">{t('keys.scan.chipImported')}</span>{/if}
        </button>
      {/each}
    </div>
    <p class="faint small">{t('keys.scan.note')}</p>
  {/if}
  {#snippet footer()}
    <button class="btn ghost" onclick={scan} disabled={scanning || importing}><Icon name="refresh" size={14} />{t('keys.scan.again')}</button>
    <span class="grow"></span>
    <button class="btn" onclick={onclose} disabled={importing}>{t('common.actions.close')}</button>
    <button class="btn pri" onclick={importPicked} disabled={!picked.size || importing || scanning}>
      {#if importing}<span class="spinner"></span>{:else}<Icon name="download" size={14} />{/if}{picked.size ? t('keys.scan.importN', { count: picked.size }) : t('common.actions.import')}
    </button>
  {/snippet}
</Modal>

<style>
  .fk { max-height: 380px; border: 1px solid var(--line); border-radius: var(--rad-s); }
  .fk .lr { width: 100%; background: none; border: none; border-bottom: 1px solid var(--line2); text-align: left; cursor: pointer; color: var(--fg); }
  .fk .lr:disabled { cursor: default; opacity: 0.7; }
  .fk b.mono { font-size: 12px; white-space: normal; word-break: break-all; }
  .bad { color: var(--danger) !important; white-space: normal !important; }
  .small { font-size: 11.5px; }
</style>
