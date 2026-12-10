<script lang="ts">
  // Keys currently loaded in the system SSH agent (read-only).
  import { onMount } from 'svelte';
  import Icon from '../../components/Icon.svelte';
  import { api, copyText, errorMessage } from '../../lib/api';
  import { t } from '../../lib/i18n.svelte';
  import { store } from '../../lib/state.svelte';

  let ids = $state<Record<string, string>[]>([]);
  let loading = $state(true);
  let error = $state<string | null>(null);

  onMount(load);

  async function load() {
    loading = true;
    error = null;
    try {
      ids = await api.agentIdentities();
    } catch (e) {
      error = errorMessage(e);
    } finally {
      loading = false;
    }
  }

  async function copyFp(fp: string) {
    try {
      await copyText(fp);
      store.toast('success', t('keys.fingerprint.copied'));
    } catch (e) {
      store.error(t('keys.copyFailed'), e);
    }
  }
</script>

<div class="card agc">
  <div class="hd">
    {t('keys.agent.title')}<span class="mut">· {loading ? t('keys.agent.reading') : t('keys.count.keys', { count: ids.length })}</span>
    <span class="grow"></span>
    <button class="btn sm ghost" onclick={load} disabled={loading}><Icon name="refresh" size={13} />{t('common.actions.refresh')}</button>
  </div>
  {#if error}
    <div class="bd"><div class="banner err"><Icon name="alert" />{error}</div></div>
  {:else if !loading && !ids.length}
    <div class="empty">
      <Icon name="key" size={22} />
      <h3>{t('keys.agent.emptyTitle')}</h3>
      <p>{t('keys.agent.emptyBody')}</p>
    </div>
  {:else}
    <div class="list scroll">
      {#each ids as a, i (i)}
        {@const match = store.keys.find((k) => k.fingerprint === a.fingerprint)}
        <div class="lr">
          <Icon name="key" class="acc" />
          <div class="grow">
            <b>{a.comment || t('keys.agent.noComment')}</b>
            <small class="mono selectable">{a.algorithm} · {a.fingerprint}</small>
          </div>
          {#if match}<span class="chip ok" title={t('keys.agent.inVaultTitle')}>{t('keys.agent.inVault', { name: match.name })}</span>{/if}
          <button class="iconbtn" onclick={() => copyFp(a.fingerprint ?? '')} title={t('keys.fingerprint.copy')} aria-label={t('keys.fingerprint.copy')}><Icon name="copy" size={14} /></button>
        </div>
      {/each}
    </div>
  {/if}
  <div class="ft mut">{t('keys.agent.footer')}</div>
</div>

<style>
  .agc { flex: 1; }
  .ft { padding: 10px 14px; border-top: 1px solid var(--line2); font-size: 11.5px; margin-top: auto; }
</style>
