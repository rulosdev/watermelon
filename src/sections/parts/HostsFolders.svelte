<script lang="ts">
  // Manage folders: create, rename / edit defaults, delete.
  import Modal from '../../components/Modal.svelte';
  import Icon from '../../components/Icon.svelte';
  import Trans from '../../components/Trans.svelte';
  import { api } from '../../lib/api';
  import { t } from '../../lib/i18n.svelte';
  import { store } from '../../lib/state.svelte';
  import type * as T from '../../lib/types';
  import HostsConfirm from './HostsConfirm.svelte';
  import HostsFolderEditor from './HostsFolderEditor.svelte';
  import { ENV_BADGE, folderById, folderTree, hostsInFolder, safeColor } from './HostsUtil';

  let { onclose }: { onclose: () => void } = $props();

  let editing = $state<{ folder: T.Folder | null; parentId: string | null } | null>(null);
  let deleting = $state<T.Folder | null>(null);

  const tree = $derived(folderTree(store.library));
  const nested = $derived(!!editing || !!deleting);

  function summary(f: T.Folder): string {
    const d = f.defaults;
    const parts: string[] = [];
    if (d.user) parts.push(t('hosts.folders.sumUser', { user: d.user }));
    if (d.port) parts.push(t('hosts.folders.sumPort', { port: String(d.port) }));
    if (d.identityId) parts.push(t('hosts.folders.sumIdentity', { name: store.library.identities.find((i) => i.id === d.identityId)?.name ?? '?' }));
    if (d.jumpChain?.length) parts.push(t('hosts.folders.sumVia', { chain: d.jumpChain.map((id) => store.hostById(id)?.label ?? '?').join(' → ') }));
    return parts.join(' · ');
  }

  async function remove(f: T.Folder) {
    try {
      await api.folderDelete(f.id);
      store.toast('success', t('hosts.folders.deleted', { name: f.name }), t('hosts.folders.deletedBody'));
      deleting = null;
    } catch (e) {
      store.error(t('hosts.folders.notDeleted'), e);
    }
  }
</script>

<Modal title={t('hosts.folders.title')} icon="folder" width={620} onclose={nested ? null : onclose}>
  <p class="mut">{t('hosts.folders.intro')}</p>
  <div class="list fl2 scroll">
    {#each tree as { folder: f, depth } (f.id)}
      {@const n = hostsInFolder(store.library, f.id).length}
      {@const env = f.defaults.environment}
      <div class="lr" style="padding-left:{14 + depth * 20}px">
        <Icon name="folder" class="acc" />
        <div class="grow">
          <b class="row">{f.name}{#if env && env !== 'none'}<span class="badge {env}">{ENV_BADGE[env]}</span>{/if}{#if safeColor(f.defaults.color)}<span class="swatch" style="background:{safeColor(f.defaults.color)}"></span>{/if}</b>
          <small>{t('common.count.hosts', { count: n })}{summary(f) ? ` · ${summary(f)}` : ''}</small>
        </div>
        <button class="iconbtn" title={t('hosts.folders.newSub')} aria-label={t('hosts.folders.newSubIn', { name: f.name })} onclick={() => (editing = { folder: null, parentId: f.id })}><Icon name="plus" size={14} /></button>
        <button class="iconbtn" title={t('hosts.folders.edit')} aria-label={t('hosts.folders.editName', { name: f.name })} onclick={() => (editing = { folder: f, parentId: f.parentId })}><Icon name="edit" size={14} /></button>
        <button class="iconbtn" title={t('hosts.folders.delete')} aria-label={t('hosts.folders.deleteName', { name: f.name })} onclick={() => (deleting = f)}><Icon name="trash" size={14} /></button>
      </div>
    {:else}
      <div class="empty">
        <Icon name="folder" size={22} />
        <h3>{t('hosts.folders.emptyTitle')}</h3>
        <p>{t('hosts.folders.emptyBody')}</p>
      </div>
    {/each}
  </div>
  {#snippet footer()}
    <button class="btn" onclick={() => (editing = { folder: null, parentId: null })}><Icon name="plus" size={14} />{t('hosts.folders.new')}</button>
    <span class="grow"></span>
    <button class="btn pri" onclick={onclose}>{t('common.actions.done')}</button>
  {/snippet}
</Modal>

{#if editing}
  <HostsFolderEditor folder={editing.folder} parentId={editing.parentId} onclose={() => (editing = null)} />
{/if}

{#if deleting}
  {@const f = deleting}
  {@const parent = folderById(store.library, f.parentId)}
  {@const n = store.library.hosts.filter((h) => h.folderId === f.id).length}
  <HostsConfirm title={t('hosts.folders.deleteTitle', { name: f.name })} confirmLabel={t('hosts.folders.delete')} onconfirm={() => remove(f)} oncancel={() => (deleting = null)}>
    <p>
      <Trans k={n ? 'hosts.folders.deleteBodyHosts' : 'hosts.folders.deleteBodyEmpty'} p={{ count: n, parent: parent ? parent.name : t('hosts.folders.topLevel') }} />
    </p>
  </HostsConfirm>
{/if}

<style>
  .fl2 { max-height: 380px; border: 1px solid var(--line); border-radius: var(--rad-s); }
  .swatch { width: 10px; height: 10px; border-radius: 3px; display: inline-block; flex: none; }
</style>
