<script lang="ts">
  // Find private keys in the usual folders and import only the ones the user picks.
  import { onMount } from 'svelte';
  import { SvelteSet } from 'svelte/reactivity';
  import Modal from '../../components/Modal.svelte';
  import Icon from '../../components/Icon.svelte';
  import { api, errorMessage } from '../../lib/api';
  import { store } from '../../lib/state.svelte';
  import type * as T from '../../lib/types';
  import { plural } from './HostsUtil';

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
    if (ok) store.toast('success', `Imported ${plural(ok, 'key')}`);
  }
</script>

<Modal title="Find keys on disk" icon="search" width={680} onclose={importing ? null : onclose}>
  <p class="mut">Looks in ~/.ssh, Downloads, Documents and Desktop, without following symlinks. Nothing is imported until you pick it.</p>
  {#if scanning}
    <div class="banner"><span class="spinner"></span>Scanning…</div>
  {:else if error}
    <div class="banner err"><Icon name="alert" />{error}</div>
  {:else if !found.length}
    <div class="empty"><Icon name="key" size={22} /><h3>No private keys found</h3><p>You can still import a key file directly.</p></div>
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
            <small>{k.algorithm || 'unknown type'}{k.comment ? ` · ${k.comment}` : ''}{k.fingerprint ? ` · ${k.fingerprint}` : ''}</small>
            {#if r && r !== 'imported'}<small class="bad">{r}</small>{/if}
          </div>
          {#if k.encrypted}<span class="chip off">passphrase</span>{/if}
          {#if dup}<span class="chip ok">already imported</span>{/if}
          {#if r === 'imported'}<span class="chip ok">imported</span>{/if}
        </button>
      {/each}
    </div>
    <p class="faint small">Keys with a passphrase keep it. If one is needed to read the key, the secure window asks for it.</p>
  {/if}
  {#snippet footer()}
    <button class="btn ghost" onclick={scan} disabled={scanning || importing}><Icon name="refresh" size={14} />Scan again</button>
    <span class="grow"></span>
    <button class="btn" onclick={onclose} disabled={importing}>Close</button>
    <button class="btn pri" onclick={importPicked} disabled={!picked.size || importing || scanning}>
      {#if importing}<span class="spinner"></span>{:else}<Icon name="download" size={14} />{/if}Import {picked.size ? plural(picked.size, 'key') : ''}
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
