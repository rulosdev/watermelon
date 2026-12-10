<script lang="ts">
  // Trusted host keys (Watermelon's own list plus ~/.ssh/known_hosts entries).
  import { onMount } from 'svelte';
  import Icon from '../../components/Icon.svelte';
  import { api, copyText, errorMessage } from '../../lib/api';
  import { t } from '../../lib/i18n.svelte';
  import { store } from '../../lib/state.svelte';
  import type * as T from '../../lib/types';
  import HostsConfirm from './HostsConfirm.svelte';
  import { fmtDay, hostPort } from './HostsUtil';

  let rows = $state<T.KnownHost[]>([]);
  let loading = $state(true);
  let error = $state<string | null>(null);
  let query = $state('');
  let deleting = $state<T.KnownHost | null>(null);

  onMount(load);

  async function load() {
    loading = true;
    error = null;
    try {
      rows = await api.knownHostsList();
    } catch (e) {
      error = errorMessage(e);
    } finally {
      loading = false;
    }
  }

  const visible = $derived(
    rows
      .filter((r) => {
        const q = query.trim().toLowerCase();
        if (!q) return true;
        return `${r.host}:${r.port} ${r.algorithm} ${r.fingerprint} ${r.source} ${labelFor(r) ?? ''}`.toLowerCase().includes(q);
      })
      .sort((a, b) => a.host.localeCompare(b.host) || a.port - b.port),
  );

  function labelFor(r: T.KnownHost): string | null {
    const h = store.library.hosts.find((x) => x.address === r.host && x.port === r.port);
    return h?.label ?? null;
  }

  async function remove(r: T.KnownHost) {
    try {
      await api.knownHostDelete(r.host, r.port);
      rows = rows.filter((x) => !(x.host === r.host && x.port === r.port));
      store.toast('success', t('keys.known.forgot', { host: hostPort(r.host, r.port) }), t('keys.known.forgotHint'));
      deleting = null;
    } catch (e) {
      store.error(t('keys.known.removeFailed'), e);
    }
  }

  async function copyFp(r: T.KnownHost) {
    try {
      await copyText(r.fingerprint);
      store.toast('success', t('keys.fingerprint.copied'));
    } catch (e) {
      store.error(t('keys.copyFailed'), e);
    }
  }
</script>

<div class="card khc">
  <div class="hd">
    {t('keys.known.title')}<span class="mut">· {t('keys.known.sub', { count: rows.length })}</span>
    <span class="grow"></span>
    <input class="input khf" placeholder={t('keys.known.filter')} aria-label={t('keys.known.filterLabel')} bind:value={query} />
    <button class="iconbtn" onclick={load} disabled={loading} title={t('keys.known.reload')} aria-label={t('keys.known.reload')}><Icon name="refresh" size={14} /></button>
  </div>
  {#if error}
    <div class="bd"><div class="banner err"><Icon name="alert" />{error}</div></div>
  {:else if loading && !rows.length}
    <div class="bd"><div class="row mut"><span class="spinner"></span>{t('common.state.loading')}</div></div>
  {:else if !rows.length}
    <div class="empty"><Icon name="shield" size={22} /><h3>{t('keys.known.emptyTitle')}</h3><p>{t('keys.known.emptyBody')}</p></div>
  {:else}
    <div class="scroll grow">
      <table class="tbl">
        <colgroup><col style="width:24%" /><col style="width:15%" /><col /><col style="width:11%" /><col style="width:11%" /><col style="width:88px" /></colgroup>
        <thead><tr><th>{t('keys.known.colHost')}</th><th>{t('keys.known.colAlgorithm')}</th><th>{t('keys.known.colFingerprint')}</th><th>{t('keys.known.colSource')}</th><th>{t('keys.known.colAdded')}</th><th></th></tr></thead>
        <tbody>
          {#each visible as r (`${r.host}:${r.port}:${r.algorithm}`)}
            {@const label = labelFor(r)}
            <tr>
              <td><span class="mono">{hostPort(r.host, r.port)}</span>{#if label}<span class="mut"> · {label}</span>{/if}</td>
              <td>{r.algorithm}</td>
              <td class="mono fp selectable" title={r.fingerprint}>{r.fingerprint}</td>
              <td>{r.source === 'known_hosts' ? '~/.ssh/known_hosts' : r.source}</td>
              <td>{fmtDay(r.addedAt)}</td>
              <td class="act">
                <button class="iconbtn" onclick={() => copyFp(r)} title={t('keys.fingerprint.copy')} aria-label={t('keys.known.copyFingerprintOf', { host: r.host })}><Icon name="copy" size={14} /></button>
                <button class="iconbtn" onclick={() => (deleting = r)} title={t('keys.known.forget')} aria-label={t('keys.known.forgetOf', { host: r.host })}><Icon name="trash" size={14} /></button>
              </td>
            </tr>
          {/each}
        </tbody>
      </table>
      {#if !visible.length}<div class="empty"><p>{t('keys.known.noMatch', { query })}</p></div>{/if}
    </div>
  {/if}
</div>

{#if deleting}
  {@const r = deleting}
  <HostsConfirm title={t('keys.known.forgetTitle', { host: hostPort(r.host, r.port) })} confirmLabel={t('keys.known.forgetConfirm')} onconfirm={() => remove(r)} oncancel={() => (deleting = null)}>
    <p>{t('keys.known.forgetBody')}</p>
    <p class="mono mut">{r.algorithm} {r.fingerprint}</p>
    {#if r.source === 'known_hosts'}<p class="mut">{t('keys.known.forgetKnownHosts')}</p>{/if}
  </HostsConfirm>
{/if}

<style>
  .khc { flex: 1; }
  .khf { width: 180px; height: 26px; }
  .fp { font-size: 11.5px; }
  td.act { text-align: right; padding-right: 6px; }
</style>
