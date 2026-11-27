<script lang="ts">
  // Manage folders: create, rename / edit defaults, delete.
  import Modal from '../../components/Modal.svelte';
  import Icon from '../../components/Icon.svelte';
  import { api } from '../../lib/api';
  import { store } from '../../lib/state.svelte';
  import type * as T from '../../lib/types';
  import HostsConfirm from './HostsConfirm.svelte';
  import HostsFolderEditor from './HostsFolderEditor.svelte';
  import { ENV_BADGE, folderById, folderTree, hostsInFolder, plural, safeColor } from './HostsUtil';

  let { onclose }: { onclose: () => void } = $props();

  let editing = $state<{ folder: T.Folder | null; parentId: string | null } | null>(null);
  let deleting = $state<T.Folder | null>(null);

  const tree = $derived(folderTree(store.library));
  const nested = $derived(!!editing || !!deleting);

  function summary(f: T.Folder): string {
    const d = f.defaults;
    const parts: string[] = [];
    if (d.user) parts.push(`user ${d.user}`);
    if (d.port) parts.push(`port ${d.port}`);
    if (d.identityId) parts.push(`identity ${store.library.identities.find((i) => i.id === d.identityId)?.name ?? '?'}`);
    if (d.jumpChain?.length) parts.push(`via ${d.jumpChain.map((id) => store.hostById(id)?.label ?? '?').join(' → ')}`);
    return parts.join(' · ');
  }

  async function remove(f: T.Folder) {
    try {
      await api.folderDelete(f.id);
      store.toast('success', `Folder “${f.name}” deleted`, 'Its hosts and subfolders moved up one level.');
      deleting = null;
    } catch (e) {
      store.error('Folder not deleted', e);
    }
  }
</script>

<Modal title="Folders" icon="folder" width={620} onclose={nested ? null : onclose}>
  <p class="mut">Folders pass settings down to the hosts inside them. A host can override any of them.</p>
  <div class="list fl2 scroll">
    {#each tree as { folder: f, depth } (f.id)}
      {@const n = hostsInFolder(store.library, f.id).length}
      {@const env = f.defaults.environment}
      <div class="lr" style="padding-left:{14 + depth * 20}px">
        <Icon name="folder" class="acc" />
        <div class="grow">
          <b class="row">{f.name}{#if env && env !== 'none'}<span class="badge {env}">{ENV_BADGE[env]}</span>{/if}{#if safeColor(f.defaults.color)}<span class="swatch" style="background:{safeColor(f.defaults.color)}"></span>{/if}</b>
          <small>{plural(n, 'host')}{summary(f) ? ` · ${summary(f)}` : ''}</small>
        </div>
        <button class="iconbtn" title="New subfolder" aria-label="New subfolder in {f.name}" onclick={() => (editing = { folder: null, parentId: f.id })}><Icon name="plus" size={14} /></button>
        <button class="iconbtn" title="Rename and edit defaults" aria-label="Edit {f.name}" onclick={() => (editing = { folder: f, parentId: f.parentId })}><Icon name="edit" size={14} /></button>
        <button class="iconbtn" title="Delete folder" aria-label="Delete {f.name}" onclick={() => (deleting = f)}><Icon name="trash" size={14} /></button>
      </div>
    {:else}
      <div class="empty">
        <Icon name="folder" size={22} />
        <h3>No folders yet</h3>
        <p>Group hosts by project or environment. Folders can set a default user, port, identity, jump host and environment.</p>
      </div>
    {/each}
  </div>
  {#snippet footer()}
    <button class="btn" onclick={() => (editing = { folder: null, parentId: null })}><Icon name="plus" size={14} />New folder</button>
    <span class="grow"></span>
    <button class="btn pri" onclick={onclose}>Done</button>
  {/snippet}
</Modal>

{#if editing}
  <HostsFolderEditor folder={editing.folder} parentId={editing.parentId} onclose={() => (editing = null)} />
{/if}

{#if deleting}
  {@const f = deleting}
  {@const parent = folderById(store.library, f.parentId)}
  {@const n = store.library.hosts.filter((h) => h.folderId === f.id).length}
  <HostsConfirm title="Delete folder “{f.name}”?" confirmLabel="Delete folder" onconfirm={() => remove(f)} oncancel={() => (deleting = null)}>
    <p>
      The folder is removed. {n ? `Its ${plural(n, 'host')} and any subfolders` : 'Any subfolders'} move to
      <b>{parent ? parent.name : 'the top level'}</b> and stop using this folder's defaults. No host is deleted.
    </p>
  </HostsConfirm>
{/if}

<style>
  .fl2 { max-height: 380px; border: 1px solid var(--line); border-radius: var(--rad-s); }
  .swatch { width: 10px; height: 10px; border-radius: 3px; display: inline-block; flex: none; }
</style>
