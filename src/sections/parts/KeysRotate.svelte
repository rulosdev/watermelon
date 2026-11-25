<script lang="ts">
  // Key rotation: new key, installed and verified on every host that used the old one,
  // then the old one is removed from each host. Shows a per-host report.
  import Modal from '../../components/Modal.svelte';
  import Icon from '../../components/Icon.svelte';
  import { api, errorMessage } from '../../lib/api';
  import { store } from '../../lib/state.svelte';
  import type * as T from '../../lib/types';
  import { ENV_BADGE, KEY_ALGORITHMS, plural } from './HostsUtil';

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

<Modal title="Rotate {key.name}" icon="sync" width={620} onclose={busy ? null : onclose}>
  {#if report}
    <div class="banner {okCount === report.steps.length ? 'ok' : 'warn'}">
      <Icon name={okCount === report.steps.length ? 'check' : 'alert'} />
      <span>
        {#if !report.steps.length}New key created. No host used the old key.
        {:else if okCount === report.steps.length}Rotated on all {plural(report.steps.length, 'host')}. The new key works and the old one was removed.
        {:else}Rotated on {okCount} of {plural(report.steps.length, 'host')}. Hosts with a problem still accept the old key.{/if}
      </span>
    </div>
    {#if report.steps.length}
      <div class="card">
        <table class="tbl">
          <colgroup><col /><col style="width:84px" /><col style="width:84px" /><col style="width:104px" /></colgroup>
          <thead><tr><th>Host</th><th>Installed</th><th>Works</th><th>Old removed</th></tr></thead>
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
    <p class="mut">Hosts and identities that used {key.name} now use the new key. The old key stays in the vault until you delete it.</p>
  {:else}
    <p>A new key is generated and installed on each host below. Watermelon signs in with it to check that it works, and only then removes {key.name} from that host.</p>
    <div class="grid2">
      <div class="field">
        <label for="kr-alg">New key type</label>
        <select id="kr-alg" class="input" bind:value={algorithm}>
          {#each KEY_ALGORITHMS as a (a.id)}<option value={a.id}>{a.label}</option>{/each}
        </select>
      </div>
      <div class="field">
        <span class="label">Passphrase</span>
        <button class="pp" role="switch" aria-checked={protect} onclick={() => (protect = !protect)}>
          <span class="toggle" class:on={protect}></span>Protect the new key
        </button>
      </div>
    </div>
    <div class="card">
      <div class="hd">Hosts to update<span class="mut">· {hosts.length}</span></div>
      {#if hosts.length}
        <div class="list hl scroll">
          {#each hosts as h (h.id)}
            {@const env = store.envOf(h)}
            <div class="lr"><Icon name="server" /><b class="grow">{h.label}</b>{#if env !== 'none'}<span class="badge {env}">{ENV_BADGE[env]}</span>{/if}<span class="mono mut">{h.address}</span></div>
          {/each}
        </div>
      {:else}
        <div class="bd"><p class="mut">No host uses this key directly. The new key is only generated{identities.length ? ' and given to its identities' : ''}.</p></div>
      {/if}
    </div>
    {#if identities.length}<p class="mut">Also switched: {identities.map((i) => i.name).join(', ')} (identities).</p>{/if}
    {#if prod.length}
      <div class="banner"><Icon name="shieldAlert" class="acc" /><span>{plural(prod.length, 'production host')} will have their authorized_keys changed.</span></div>
      <div class="field">
        <label for="kr-type">Type <b class="mono">{key.name}</b> to confirm</label>
        <input id="kr-type" class="input mono" bind:value={typed} spellcheck="false" autocomplete="off" />
      </div>
    {/if}
    {#if busy}<div class="banner"><span class="spinner"></span>Rotating… answer any prompt that appears.</div>{/if}
    {#if error}<div class="banner err"><Icon name="alert" /><span class="selectable">{error}</span></div>{/if}
  {/if}
  {#snippet footer()}
    <span class="grow"></span>
    {#if report}
      <button class="btn pri" onclick={onclose}>Done</button>
    {:else}
      <button class="btn" onclick={onclose} disabled={busy}>Cancel</button>
      <button class="btn pri" onclick={run} disabled={blocked}>{#if busy}<span class="spinner"></span>{:else}<Icon name="sync" size={14} />{/if}Rotate {hosts.length ? `on ${plural(hosts.length, 'host')}` : 'key'}</button>
    {/if}
  {/snippet}
</Modal>

<style>
  .hl { max-height: 200px; }
  .pp { display: flex; align-items: center; gap: 10px; height: 32px; background: none; border: none; cursor: pointer; color: var(--fg); font-size: 12.5px; padding: 0; }
  td.ok { color: var(--ok) !important; }
  td.no { color: var(--danger) !important; }
  .bad { color: var(--danger); font-size: 11.5px; white-space: normal; }
</style>
