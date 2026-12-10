<script lang="ts">
  // Modal host picker (single or multiple), used by keys, snippets and the host editor.
  import { onMount, untrack } from 'svelte';
  import { SvelteSet } from 'svelte/reactivity';
  import Modal from '../../components/Modal.svelte';
  import Icon from '../../components/Icon.svelte';
  import { t } from '../../lib/i18n.svelte';
  import { store } from '../../lib/state.svelte';
  import { ENV_BADGE, effectiveUser, folderPath, hostAddress, matchesQuery, parseHostQuery, queryHint } from './HostsUtil';

  let {
    title,
    multiple = true,
    exclude = [],
    initial = [],
    confirmLabel,
    note = null,
    onpick,
    oncancel,
  }: {
    title?: string;
    multiple?: boolean;
    exclude?: string[];
    initial?: string[];
    confirmLabel?: string;
    note?: string | null;
    onpick: (ids: string[]) => void;
    oncancel: () => void;
  } = $props();

  let query = $state('');
  const picked = new SvelteSet<string>(untrack(() => initial));
  let inputEl: HTMLInputElement | undefined = $state();

  onMount(() => {
    setTimeout(() => inputEl?.focus(), 30);
  });

  const pq = $derived(parseHostQuery(query));
  const hosts = $derived(
    store.library.hosts
      .filter((h) => !h.archived && !exclude.includes(h.id) && matchesQuery(store.library, h, pq, { connected: (x) => store.conn[x.id]?.state === 'connected' }))
      .sort((a, b) => a.label.localeCompare(b.label)),
  );

  function toggle(id: string) {
    if (!multiple) {
      picked.clear();
      picked.add(id);
      return;
    }
    if (picked.has(id)) picked.delete(id);
    else picked.add(id);
  }

  function allVisible() {
    const every = hosts.every((h) => picked.has(h.id));
    for (const h of hosts) {
      if (every) picked.delete(h.id);
      else picked.add(h.id);
    }
  }

  function done() {
    if (!picked.size) return;
    onpick(store.library.hosts.filter((h) => picked.has(h.id)).map((h) => h.id));
  }
</script>

<Modal title={title ?? t('hosts.picker.title')} icon="server" width={520} onclose={oncancel}>
  {#if note}<p class="mut">{note}</p>{/if}
  <div class="row">
    <input
      bind:this={inputEl}
      class="input grow"
      placeholder={t('hosts.picker.filterPlaceholder')}
      title={queryHint()}
      aria-label={t('hosts.picker.filterAria')}
      bind:value={query}
      onkeydown={(e) => {
        if (e.key === 'Enter' && hosts.length === 1) {
          toggle(hosts[0].id);
          if (!multiple) done();
        }
      }}
    />
    {#if multiple}<button class="btn sm ghost" onclick={allVisible} disabled={!hosts.length}>{t('common.actions.selectAll')}</button>{/if}
  </div>
  <div class="list pk scroll">
    {#each hosts as h (h.id)}
      {@const env = store.envOf(h)}
      {@const u = effectiveUser(store.library, h).user}
      <button class="lr" class:sel={picked.has(h.id)} role={multiple ? 'checkbox' : 'radio'} aria-checked={picked.has(h.id)} onclick={() => toggle(h.id)} ondblclick={() => { if (!multiple) { toggle(h.id); done(); } }}>
        {#if multiple}<span class="check" class:on={picked.has(h.id)}></span>{:else}<span class="radio" class:on={picked.has(h.id)}></span>{/if}
        <div class="grow">
          <b class="row">{h.label}{#if env !== 'none'}<span class="badge {env}">{ENV_BADGE[env]}</span>{/if}</b>
          <small class="mono">{u ? `${u}@` : ''}{hostAddress(h, store.library)}{#if h.folderId} · {folderPath(store.library, h.folderId)}{/if}</small>
        </div>
      </button>
    {:else}
      <div class="empty"><Icon name="search" size={20} /><p>{t('hosts.picker.noMatch')}</p></div>
    {/each}
  </div>
  {#snippet footer()}
    <span class="mut">{picked.size ? t('common.count.selected', { count: picked.size }) : t('hosts.picker.nothingSelected')}</span>
    <span class="grow"></span>
    <button class="btn" onclick={oncancel}>{t('common.actions.cancel')}</button>
    <button class="btn pri" onclick={done} disabled={!picked.size}>{confirmLabel ?? t('hosts.picker.choose')}</button>
  {/snippet}
</Modal>

<style>
  .pk { max-height: 360px; border: 1px solid var(--line); border-radius: var(--rad-s); }
  .pk .lr { width: 100%; background: none; border: none; border-bottom: 1px solid var(--line2); text-align: left; cursor: pointer; color: var(--fg); }
  .radio { width: 15px; height: 15px; border-radius: 50%; border: 1.5px solid var(--muted); flex: none; }
  .radio.on { border: 5px solid var(--accent); }
</style>
