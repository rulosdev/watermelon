<script lang="ts">
  // Create or edit a folder and the defaults it passes down to its hosts.
  import { onMount, untrack } from 'svelte';
  import Modal from '../../components/Modal.svelte';
  import Icon from '../../components/Icon.svelte';
  import { api } from '../../lib/api';
  import { store } from '../../lib/state.svelte';
  import type * as T from '../../lib/types';
  import HostsPicker from './HostsPicker.svelte';
  import { HOST_COLORS, deepCopy, folderSubtree, folderTree, isValidPort } from './HostsUtil';

  let {
    folder = null,
    parentId = null,
    onsaved,
    onclose,
  }: { folder?: T.Folder | null; parentId?: string | null; onsaved?: (f: T.Folder) => void; onclose: () => void } = $props();

  const blank = (): T.Folder => ({
    id: '',
    name: '',
    parentId: untrack(() => parentId),
    defaults: { user: null, port: null, identityId: null, jumpChain: null, environment: null, color: null },
    collapsed: false,
    updatedAt: 0,
  });

  let f = $state<T.Folder>(untrack(() => (folder ? deepCopy(folder) : blank())));
  let portText = $state(untrack(() => (f.defaults.port ? String(f.defaults.port) : '')));
  let picking = $state(false);
  let saving = $state(false);
  let error = $state<string | null>(null);
  let nameEl: HTMLInputElement | undefined = $state();

  onMount(() => setTimeout(() => nameEl?.focus(), 30));

  const isNew = $derived(!f.id);
  const blocked = $derived(f.id ? folderSubtree(store.library, f.id) : new Set<string>());
  const parents = $derived(folderTree(store.library).filter((x) => !blocked.has(x.folder.id)));
  const chain = $derived(f.defaults.jumpChain ?? []);
  const inside = $derived(f.id ? store.library.hosts.filter((h) => h.folderId === f.id).length : 0);

  const ENVS: { v: T.Environment | null; label: string }[] = [
    { v: null, label: 'Not set' },
    { v: 'production', label: 'Production' },
    { v: 'staging', label: 'Staging' },
    { v: 'dev', label: 'Dev' },
  ];

  function setChain(next: string[]) {
    f.defaults.jumpChain = next.length ? next : null;
  }

  function move(i: number, d: number) {
    const c = [...chain];
    const j = i + d;
    if (j < 0 || j >= c.length) return;
    [c[i], c[j]] = [c[j], c[i]];
    setChain(c);
  }

  async function save() {
    error = null;
    if (!f.name.trim()) {
      error = 'The folder needs a name.';
      return;
    }
    const p = portText.trim() ? Number(portText) : null;
    if (p !== null && !isValidPort(p)) {
      error = 'The default port must be between 1 and 65535.';
      return;
    }
    f.defaults.port = p;
    f.defaults.user = f.defaults.user?.trim() || null;
    saving = true;
    try {
      const saved = await api.folderSave({ ...($state.snapshot(f) as T.Folder), name: f.name.trim() });
      store.toast('success', isNew ? `Folder “${saved.name}” created` : 'Folder saved');
      onclose();
      onsaved?.(saved);
    } catch (e) {
      store.error('Folder not saved', e);
    } finally {
      saving = false;
    }
  }
</script>

<Modal title={isNew ? 'New folder' : `Folder · ${folder?.name ?? ''}`} icon="folder" width={600} onclose={picking ? null : onclose}>
  <div class="grid2">
    <div class="field">
      <label for="fd-name">Name</label>
      <input id="fd-name" bind:this={nameEl} class="input" bind:value={f.name} placeholder="Production" onkeydown={(e) => e.key === 'Enter' && save()} />
    </div>
    <div class="field">
      <label for="fd-parent">Inside</label>
      <select id="fd-parent" class="input" bind:value={f.parentId}>
        <option value={null}>Top level</option>
        {#each parents as p (p.folder.id)}
          <option value={p.folder.id}>{'\u00A0\u00A0\u00A0'.repeat(p.depth)}{p.folder.name}</option>
        {/each}
      </select>
    </div>
  </div>

  <div class="label sect">Defaults for hosts inside{#if inside} <span class="mut">· {inside} {inside === 1 ? 'host' : 'hosts'}</span>{/if}</div>
  <p class="mut hint">Hosts use these when they leave the field empty. A host can override any of them.</p>

  <div class="grid3">
    <div class="field">
      <label for="fd-user">User</label>
      <input id="fd-user" class="input mono" value={f.defaults.user ?? ''} oninput={(e) => (f.defaults.user = e.currentTarget.value || null)} placeholder="not set" />
    </div>
    <div class="field">
      <label for="fd-port">Port</label>
      <input id="fd-port" class="input mono" inputmode="numeric" bind:value={portText} placeholder="22" />
    </div>
    <div class="field">
      <label for="fd-ident">Identity</label>
      <select id="fd-ident" class="input" bind:value={f.defaults.identityId}>
        <option value={null}>Not set</option>
        {#each store.library.identities as i (i.id)}<option value={i.id}>{i.name}</option>{/each}
      </select>
    </div>
  </div>

  <div class="field">
    <span class="label">Environment</span>
    <div class="seg" role="radiogroup" aria-label="Environment">
      {#each ENVS as e (e.label)}
        <button class:on={f.defaults.environment === e.v || (e.v === null && f.defaults.environment === 'none')} role="radio" aria-checked={f.defaults.environment === e.v} onclick={() => (f.defaults.environment = e.v)}>
          {e.label}
        </button>
      {/each}
    </div>
  </div>

  <div class="field">
    <span class="label">Color</span>
    <div class="row swatches">
      <button class="sw none" class:on={!f.defaults.color} onclick={() => (f.defaults.color = null)} aria-label="No color" title="No color"><Icon name="x" size={12} /></button>
      {#each HOST_COLORS as c (c)}
        <button class="sw" class:on={f.defaults.color?.toLowerCase() === c.toLowerCase()} style="background:{c}" onclick={() => (f.defaults.color = c)} aria-label="Color {c}" title={c}></button>
      {/each}
    </div>
  </div>

  <div class="field">
    <span class="label">Jump chain</span>
    <div class="chainrow">
      <span class="hop"><Icon name="home" size={13} />This computer</span>
      {#each chain as id, i (id)}
        <Icon name="right" size={13} />
        <span class="hop">
          <Icon name="server" size={13} />{store.hostById(id)?.label ?? 'missing host'}
          <button class="mini" onclick={() => move(i, -1)} disabled={i === 0} aria-label="Move earlier"><Icon name="chevl" size={11} /></button>
          <button class="mini" onclick={() => move(i, 1)} disabled={i === chain.length - 1} aria-label="Move later"><Icon name="chev" size={11} /></button>
          <button class="mini" onclick={() => setChain(chain.filter((x) => x !== id))} aria-label="Remove hop"><Icon name="x" size={11} /></button>
        </span>
      {/each}
      <Icon name="right" size={13} />
      <span class="hop on"><Icon name="folder" size={13} />hosts in this folder</span>
      <button class="btn sm ghost" onclick={() => (picking = true)}><Icon name="plus" size={13} />Add hop</button>
    </div>
  </div>

  {#if error}<div class="banner err"><Icon name="alert" />{error}</div>{/if}

  {#snippet footer()}
    <span class="grow"></span>
    <button class="btn" onclick={onclose}>Cancel</button>
    <button class="btn pri" onclick={save} disabled={saving}>{#if saving}<span class="spinner"></span>{:else}<Icon name="check" size={14} />{/if}{isNew ? 'Create folder' : 'Save folder'}</button>
  {/snippet}
</Modal>

{#if picking}
  <HostsPicker
    title="Add a jump host"
    multiple={false}
    exclude={chain}
    confirmLabel="Add hop"
    onpick={(ids) => {
      setChain([...chain, ...ids]);
      picking = false;
    }}
    oncancel={() => (picking = false)}
  />
{/if}

<style>
  .sect { margin-top: 4px; }
  .hint { font-size: 11.5px; margin-top: -6px; }
  .swatches { gap: 6px; flex-wrap: wrap; }
  .sw { width: 22px; height: 22px; border-radius: 6px; border: 2px solid transparent; cursor: pointer; display: grid; place-items: center; color: var(--muted); transition: transform var(--t-fast) var(--ease-out), box-shadow var(--t-base) var(--ease-out); }
  .sw:hover { transform: scale(1.08); }
  .sw:active { transform: scale(0.94); }
  .sw.none { background: var(--inp); border-color: var(--line); }
  .sw.on { box-shadow: 0 0 0 2px var(--card), 0 0 0 4px var(--fg); }
  .chainrow { display: flex; align-items: center; gap: 6px; flex-wrap: wrap; font-size: 12px; color: var(--muted); }
  .hop { display: inline-flex; align-items: center; gap: 6px; padding: 4px 8px; border-radius: var(--rad-s); border: 1px solid var(--line); background: var(--inp); color: var(--fg); }
  .hop.on { border-color: var(--accent); background: var(--soft); }
  .mini { display: inline-grid; place-items: center; width: 16px; height: 16px; border-radius: 4px; border: none; background: none; color: var(--muted); cursor: pointer; padding: 0; }
  .mini:hover:not(:disabled) { color: var(--fg); background: color-mix(in srgb, var(--fg) 8%, transparent); }
  .mini:disabled { opacity: 0.3; cursor: default; }
</style>
