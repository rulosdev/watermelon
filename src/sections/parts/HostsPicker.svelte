<script lang="ts">
  // Modal host picker (single or multiple), used by keys, snippets and the host editor.
  import { onMount, untrack } from 'svelte';
  import { SvelteSet } from 'svelte/reactivity';
  import Modal from '../../components/Modal.svelte';
  import Icon from '../../components/Icon.svelte';
  import { store } from '../../lib/state.svelte';
  import { ENV_BADGE, QUERY_HINT, effectiveUser, folderPath, hostAddress, matchesQuery, parseHostQuery } from './HostsUtil';

  let {
    title = 'Choose hosts',
    multiple = true,
    exclude = [],
    initial = [],
    confirmLabel = 'Choose',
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

<Modal {title} icon="server" width={520} onclose={oncancel}>
  {#if note}<p class="mut">{note}</p>{/if}
  <div class="row">
    <input
      bind:this={inputEl}
      class="input grow"
      placeholder="Filter: name, tag:web, env:prod, folder:eu…"
      title={QUERY_HINT}
      aria-label="Filter hosts"
      bind:value={query}
      onkeydown={(e) => {
        if (e.key === 'Enter' && hosts.length === 1) {
          toggle(hosts[0].id);
          if (!multiple) done();
        }
      }}
    />
    {#if multiple}<button class="btn sm ghost" onclick={allVisible} disabled={!hosts.length}>Select all</button>{/if}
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
      <div class="empty"><Icon name="search" size={20} /><p>No hosts match.</p></div>
    {/each}
  </div>
  {#snippet footer()}
    <span class="mut">{picked.size ? `${picked.size} selected` : 'Nothing selected'}</span>
    <span class="grow"></span>
    <button class="btn" onclick={oncancel}>Cancel</button>
    <button class="btn pri" onclick={done} disabled={!picked.size}>{confirmLabel}</button>
  {/snippet}
</Modal>

<style>
  .pk { max-height: 360px; border: 1px solid var(--line); border-radius: var(--rad-s); }
  .pk .lr { width: 100%; background: none; border: none; border-bottom: 1px solid var(--line2); text-align: left; cursor: pointer; color: var(--fg); }
  .radio { width: 15px; height: 15px; border-radius: 50%; border: 1.5px solid var(--muted); flex: none; }
  .radio.on { border: 5px solid var(--accent); }
</style>
