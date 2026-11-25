<script lang="ts">
  // Identities: a reusable user + key / agent / password bundle shared by many hosts.
  import Icon from '../../components/Icon.svelte';
  import { api, errorMessage } from '../../lib/api';
  import { store } from '../../lib/state.svelte';
  import type * as T from '../../lib/types';
  import HostsConfirm from './HostsConfirm.svelte';
  import { deepCopy, plural } from './HostsUtil';

  let sel = $state<string | null>(null);
  let draft = $state<T.Identity | null>(null);
  let original = $state('');
  let saving = $state(false);
  let error = $state<string | null>(null);
  let confirmDelete = $state(false);

  const list = $derived([...store.library.identities].sort((a, b) => a.name.localeCompare(b.name)));
  const dirty = $derived(!!draft && JSON.stringify(draft) !== original);
  const usedBy = (id: string) => store.library.hosts.filter((h) => h.auth.identityId === id);
  const usedByFolders = (id: string) => store.library.folders.filter((f) => f.defaults.identityId === id);

  // open the first identity when nothing is open
  $effect(() => {
    if (!draft && !sel && list.length) open(list[0]);
  });

  function open(i: T.Identity) {
    sel = i.id;
    draft = deepCopy(i);
    original = JSON.stringify(draft);
    error = null;
  }

  function startNew() {
    sel = null;
    draft = { id: '', name: '', user: null, keyId: null, useAgent: true, usePassword: false, updatedAt: 0 };
    original = '';
    error = null;
  }

  function summary(i: T.Identity): string {
    const k = store.keys.find((x) => x.id === i.keyId);
    const parts = [i.user || 'any user', k ? k.name : null, i.useAgent ? 'agent' : null, i.usePassword ? 'password' : null].filter(Boolean);
    return parts.join(' · ');
  }

  async function save() {
    if (!draft) return;
    error = null;
    if (!draft.name.trim()) {
      error = 'The identity needs a name.';
      return;
    }
    saving = true;
    try {
      const copy = deepCopy($state.snapshot(draft) as T.Identity);
      copy.name = copy.name.trim();
      copy.user = copy.user?.trim() || null;
      const saved = await api.identitySave(copy);
      store.toast('success', `Saved ${saved.name}`, usedBy(saved.id).length ? `${plural(usedBy(saved.id).length, 'host')} use the new settings` : undefined);
      sel = saved.id;
      draft = deepCopy(saved);
      original = JSON.stringify(draft);
    } catch (e) {
      error = errorMessage(e);
    } finally {
      saving = false;
    }
  }

  async function remove() {
    if (!draft?.id) return;
    try {
      await api.identityDelete(draft.id);
      store.toast('success', `Deleted ${draft.name}`);
      confirmDelete = false;
      sel = null;
      draft = null;
    } catch (e) {
      store.error('Identity not deleted', e);
    }
  }

  async function forget() {
    if (!draft?.id) return;
    try {
      await api.passwordForget(`identity:${draft.id}`);
      store.toast('success', 'Saved password forgotten');
    } catch (e) {
      store.error('Could not forget the password', e);
    }
  }

  const delHosts = $derived(draft?.id ? usedBy(draft.id) : []);
  const delProd = $derived(delHosts.filter((h) => store.envOf(h) === 'production'));
</script>

<div class="cols">
  <div class="card lc">
    <div class="hd">Identities<span class="mut">· {list.length}</span><span class="grow"></span><button class="btn sm" onclick={startNew}><Icon name="plus" size={13} />New identity</button></div>
    <div class="list scroll">
      {#each list as i (i.id)}
        {@const n = usedBy(i.id).length}
        <button class="lr" class:sel={sel === i.id} onclick={() => open(i)}>
          <Icon name="user" class={sel === i.id ? 'acc' : ''} />
          <div class="grow"><b>{i.name}</b><small>{summary(i)}</small></div>
          {#if store.library.savedPasswords.includes(`identity:${i.id}`)}<span class="chip off" title="Password saved on this device"><Icon name="lock" size={11} /></span>{/if}
          <span class="mut cnt">{plural(n, 'host')}</span>
        </button>
      {:else}
        <div class="empty">
          <Icon name="user" size={22} />
          <h3>No identities yet</h3>
          <p>Bundle a user with a key, agent or password once, then pick it on many hosts. Changing it updates all of them.</p>
          <button class="btn sm pri" onclick={startNew}><Icon name="plus" size={13} />New identity</button>
        </div>
      {/each}
    </div>
  </div>

  <div class="card rc">
    {#if draft}
      <div class="hd">{draft.id ? 'Edit identity' : 'New identity'}{#if dirty}<span class="chip off">unsaved</span>{/if}</div>
      <div class="bd">
        <div class="grid2">
          <div class="field">
            <label for="id-name">Name</label>
            <input id="id-name" class="input" bind:value={draft.name} placeholder="ops" />
          </div>
          <div class="field">
            <label for="id-user">User</label>
            <input id="id-user" class="input mono" value={draft.user ?? ''} oninput={(e) => draft && (draft.user = e.currentTarget.value || null)} placeholder="leave empty to use the host's" />
          </div>
        </div>
        <div class="field">
          <label for="id-key">Key</label>
          <select id="id-key" class="input" bind:value={draft.keyId}>
            <option value={null}>No key</option>
            {#each store.keys as k (k.id)}<option value={k.id}>{k.name} · {k.label}</option>{/each}
          </select>
        </div>
        <div class="card inner">
          <div class="opt">
            <div class="t"><b>Keys in the SSH agent</b><small>Try the agent's keys too</small></div>
            <button class="toggle" class:on={draft.useAgent} role="switch" aria-checked={draft.useAgent} aria-label="Use the SSH agent" onclick={() => draft && (draft.useAgent = !draft.useAgent)}></button>
          </div>
          <div class="opt">
            <div class="t"><b>Password</b><small>Asked in the secure window, never here</small></div>
            <button class="toggle" class:on={draft.usePassword} role="switch" aria-checked={draft.usePassword} aria-label="Allow password" onclick={() => draft && (draft.usePassword = !draft.usePassword)}></button>
          </div>
          {#if draft.id}
            {@const saved = store.library.savedPasswords.includes(`identity:${draft.id}`)}
            <div class="opt">
              <div class="t"><b>Saved password</b><small>{saved ? 'Remembered on this device, encrypted in the vault' : 'None saved'}</small></div>
              {#if saved}<span class="chip ok">saved</span><button class="btn sm" onclick={forget}>Forget</button>{:else}<span class="chip off">none</span>{/if}
            </div>
          {/if}
        </div>
        {#if draft.id}
          {@const hs = usedBy(draft.id)}
          {@const fs = usedByFolders(draft.id)}
          <div class="field">
            <span class="label">Used by</span>
            {#if hs.length || fs.length}
              <div class="chips">
                {#each hs as h (h.id)}<button onclick={() => store.editHost(h.id)}>{h.label}</button>{/each}
                {#each fs as f (f.id)}<button disabled title="Folder default"><Icon name="folder" size={11} /> {f.name}</button>{/each}
              </div>
            {:else}<span class="mut">No host or folder uses it yet.</span>{/if}
          </div>
        {/if}
        {#if error}<div class="banner err"><Icon name="alert" />{error}</div>{/if}
        <div class="acts">
          {#if draft.id}<button class="btn ghost danger" onclick={() => (confirmDelete = true)}><Icon name="trash" size={14} />Delete</button>{/if}
          <span class="grow"></span>
          {#if dirty && draft.id}<button class="btn" onclick={() => sel && open(list.find((i) => i.id === sel)!)}>Revert</button>{/if}
          <button class="btn pri" onclick={save} disabled={saving || (!dirty && !!draft.id)}>{#if saving}<span class="spinner"></span>{:else}<Icon name="check" size={14} />{/if}Save identity</button>
        </div>
      </div>
    {:else}
      <div class="empty"><Icon name="user" size={22} /><p>Select an identity or create one.</p></div>
    {/if}
  </div>
</div>

{#if confirmDelete && draft}
  <HostsConfirm
    title="Delete identity {draft.name}?"
    confirmLabel="Delete identity"
    typeToConfirm={delProd.length ? draft.name : null}
    onconfirm={remove}
    oncancel={() => (confirmDelete = false)}
  >
    {#if delHosts.length}
      <p>{plural(delHosts.length, 'host')} use it{delProd.length ? `, ${delProd.length} of them in production` : ''}: {delHosts.slice(0, 6).map((h) => h.label).join(', ')}{delHosts.length > 6 ? '…' : ''}. They fall back to their own user and key settings.</p>
    {:else}
      <p>No host uses this identity.</p>
    {/if}
    <p>Its saved password is removed too. The key itself stays in the vault.</p>
  </HostsConfirm>
{/if}

<style>
  .cols { display: flex; gap: 14px; flex: 1; min-height: 0; }
  .lc { flex: 1.1; }
  .rc { flex: 1; }
  .lc .list .lr { width: 100%; background: none; border: none; border-bottom: 1px solid var(--line2); color: var(--fg); text-align: left; cursor: pointer; }
  .lc .list .lr.sel { background: var(--soft); }
  .cnt { width: 64px; text-align: right; font-size: 12px; flex: none; }
  .inner { border-radius: var(--rad-s); }
  .acts { display: flex; gap: 8px; align-items: center; }
  .chips button:disabled { cursor: default; display: inline-flex; align-items: center; gap: 4px; }
</style>
