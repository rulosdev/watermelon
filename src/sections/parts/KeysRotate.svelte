<script lang="ts">
  // Key rotation: new key, installed and verified on every host that used the old one,
  // then the old one is removed from each host. Shows a per-host report.
  import Modal from '../../components/Modal.svelte';
  import Icon from '../../components/Icon.svelte';
  import Trans from '../../components/Trans.svelte';
  import { api, errorMessage } from '../../lib/api';
  import { t } from '../../lib/i18n.svelte';
  import { store } from '../../lib/state.svelte';
  import type * as T from '../../lib/types';
  import { ENV_BADGE, KEY_ALGORITHMS } from './HostsUtil';

  let { key, onclose }: { key: T.KeyInfo; onclose: () => void } = $props();

  let algorithm = $state('ed25519');
  let protect = $state(true);
  let typed = $state('');
  let busy = $state(false);
  let error = $state<string | null>(null);
  let report = $state<T.RotateReport | null>(null);

  const hosts = $derived(key.usedByHosts.map((id) => store.hostById(id)).filter((h): h is T.Host => !!h));
  const prod = $derived(hosts.filter((h) => store.envOf(h) === 'production'));
  const identities = $derived(store.library.identities.filter((i) => key.usedByIdentities.includes(i.id)));
  const blocked = $derived(busy || (prod.length > 0 && typed.trim() !== key.name));
  const okCount = $derived(report ? report.steps.filter((s) => s.installed && s.verified && s.oldRemoved && !s.error).length : 0);

  async function run() {
    if (blocked) return;
    busy = true;
    error = null;
    try {
      report = await api.keyRotate(key.id, algorithm, protect);
    } catch (e) {
      error = errorMessage(e);
    } finally {
      busy = false;
    }
  }

  const mark = (v: boolean) => (v ? 'check' : 'x');
</script>

<Modal title={t('keys.rotate.title', { name: key.name })} icon="sync" width={620} onclose={busy ? null : onclose}>
  {#if report}
    <div class="banner {okCount === report.steps.length ? 'ok' : 'warn'}">
      <Icon name={okCount === report.steps.length ? 'check' : 'alert'} />
      <span>
        {#if !report.steps.length}{t('keys.rotate.noHostsDone')}
        {:else if okCount === report.steps.length}{t('keys.rotate.allDone', { count: report.steps.length })}
        {:else}{t('keys.rotate.someDone', { count: report.steps.length, ok: okCount })}{/if}
      </span>
    </div>
    {#if report.steps.length}
      <div class="card">
        <table class="tbl">
          <colgroup><col /><col style="width:84px" /><col style="width:84px" /><col style="width:104px" /></colgroup>
          <thead><tr><th>{t('keys.rotate.colHost')}</th><th>{t('keys.rotate.colInstalled')}</th><th>{t('keys.rotate.colWorks')}</th><th>{t('keys.rotate.colOldRemoved')}</th></tr></thead>
          <tbody>
            {#each report.steps as s (s.hostId)}
              <tr>
                <td>
                  <b>{s.label}</b>
                  {#if s.error}<div class="bad selectable">{s.error}</div>{/if}
                </td>
                <td class:ok={s.installed} class:no={!s.installed}><Icon name={mark(s.installed)} size={14} /></td>
                <td class:ok={s.verified} class:no={!s.verified}><Icon name={mark(s.verified)} size={14} /></td>
                <td class:ok={s.oldRemoved} class:no={!s.oldRemoved}><Icon name={mark(s.oldRemoved)} size={14} /></td>
              </tr>
            {/each}
          </tbody>
        </table>
      </div>
    {/if}
    <p class="mut">{t('keys.rotate.after', { name: key.name })}</p>
  {:else}
    <p>{t('keys.rotate.intro', { name: key.name })}</p>
    <div class="grid2">
      <div class="field">
        <label for="kr-alg">{t('keys.rotate.newType')}</label>
        <select id="kr-alg" class="input" bind:value={algorithm}>
          {#each KEY_ALGORITHMS as a (a.id)}<option value={a.id}>{a.label}</option>{/each}
        </select>
      </div>
      <div class="field">
        <span class="label">{t('keys.rotate.passphrase')}</span>
        <button class="pp" role="switch" aria-checked={protect} onclick={() => (protect = !protect)}>
          <span class="toggle" class:on={protect}></span>{t('keys.rotate.protect')}
        </button>
      </div>
    </div>
    <div class="card">
      <div class="hd">{t('keys.rotate.hosts')}<span class="mut">· {hosts.length}</span></div>
      {#if hosts.length}
        <div class="list hl scroll">
          {#each hosts as h (h.id)}
            {@const env = store.envOf(h)}
            <div class="lr"><Icon name="server" /><b class="grow">{h.label}</b>{#if env !== 'none'}<span class="badge {env}">{ENV_BADGE[env]}</span>{/if}<span class="mono mut">{h.address}</span></div>
          {/each}
        </div>
      {:else}
        <div class="bd"><p class="mut">{identities.length ? t('keys.rotate.noHostsIdentities') : t('keys.rotate.noHosts')}</p></div>
      {/if}
    </div>
    {#if identities.length}<p class="mut">{t('keys.rotate.alsoIdentities', { list: identities.map((i) => i.name).join(', ') })}</p>{/if}
    {#if prod.length}
      <div class="banner"><Icon name="shieldAlert" class="acc" /><span>{t('keys.rotate.prodWarning', { count: prod.length })}</span></div>
      <div class="field">
        <label for="kr-type"><Trans k="keys.rotate.typeToConfirm" p={{ name: key.name }} /></label>
        <input id="kr-type" class="input mono" bind:value={typed} spellcheck="false" autocomplete="off" />
      </div>
    {/if}
    {#if busy}<div class="banner"><span class="spinner"></span>{t('keys.rotate.busy')}</div>{/if}
    {#if error}<div class="banner err"><Icon name="alert" /><span class="selectable">{error}</span></div>{/if}
  {/if}
  {#snippet footer()}
    <span class="grow"></span>
    {#if report}
      <button class="btn pri" onclick={onclose}>{t('common.actions.done')}</button>
    {:else}
      <button class="btn" onclick={onclose} disabled={busy}>{t('common.actions.cancel')}</button>
      <button class="btn pri" onclick={run} disabled={blocked}>{#if busy}<span class="spinner"></span>{:else}<Icon name="sync" size={14} />{/if}{hosts.length ? t('keys.rotate.runOn', { count: hosts.length }) : t('keys.rotate.runKey')}</button>
    {/if}
  {/snippet}
</Modal>

<style>
  .hl { max-height: 200px; }
  .pp { display: flex; align-items: center; gap: 10px; height: 32px; background: none; border: none; cursor: pointer; color: var(--fg); font-size: 12.5px; padding: 0; }
  td.ok { color: var(--ok) !important; }
  td.no { color: var(--danger) !important; }
  .bad { color: var(--danger); font-size: 11.5px; white-space: normal; }
  label :global(b) { font-family: var(--mono); }
</style>
