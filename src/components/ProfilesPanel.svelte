<script lang="ts">
  // The list of profiles with switch / rename / remove, and "New profile". Used in
  // Settings → General and from the lock screen.
  import { onMount } from 'svelte';
  import Icon from './Icon.svelte';
  import { api } from '../lib/api';
  import { flip, riseIn, fadeOut } from '../lib/motion';
  import { fmtAgo, store } from '../lib/state.svelte';
  import { t } from '../lib/i18n.svelte';
  import { newProfile, removeProfile, renameProfile, switchProfile } from '../lib/profiles';
  import type { ProfileInfo } from '../lib/types';

  let profiles = $state<ProfileInfo[]>([]);

  async function load() {
    try {
      profiles = await api.profilesList();
    } catch (e) {
      store.error(t('app.profiles.listFailed'), e);
    }
  }
  onMount(load);

  function menu(e: MouseEvent, p: ProfileInfo) {
    store.openMenu(e, [
      { label: t('common.actions.open'), icon: 'right', disabled: p.active, run: () => switchProfile(p) },
      { label: t('app.profiles.rename'), icon: 'edit', run: async () => { if (await renameProfile(p)) load(); } },
      { separator: true },
      { label: t('app.profiles.remove'), icon: 'trash', danger: true, disabled: p.active || p.id === 'default', run: async () => { if (await removeProfile(p)) load(); } },
    ]);
  }
</script>

<div class="list">
  {#each profiles as p (p.id)}
    <div class="lr" class:sel={p.active} in:riseIn out:fadeOut animate:flip>
      <span class="av" aria-hidden="true">{p.name.slice(0, 1).toUpperCase()}</span>
      <div class="grow">
        <b>{p.name}</b>
        <small>{p.active ? t('app.profiles.openNow') : p.vaultExists ? (p.lastUsed ? t('app.profiles.lastOpened', { ago: fmtAgo(p.lastUsed) }) : t('app.profiles.neverOpened')) : t('app.profiles.noVault')}</small>
      </div>
      {#if !p.active}<button class="btn sm" onclick={() => switchProfile(p)}>{t('common.actions.open')}</button>{/if}
      <button class="iconbtn" aria-label={t('app.profiles.moreFor', { name: p.name })} onclick={(e) => menu(e, p)}><Icon name="moreV" size={15} /></button>
    </div>
  {/each}
  <div class="lr add">
    <button class="btn sm ghost" onclick={async () => { if (await newProfile()) load(); }}><Icon name="plus" size={14} />{t('app.profiles.new')}</button>
    <span class="mut hint">{t('app.profiles.hint')}</span>
  </div>
</div>

<style>
  .av { width: 28px; height: 28px; border-radius: 8px; display: grid; place-items: center; background: var(--soft); color: var(--accent); font-weight: 700; flex: none; }
  .lr.sel .av { background: var(--accent); color: var(--accent-fg); }
  .add { gap: 10px; }
  .hint { font-size: 11.5px; }
</style>
