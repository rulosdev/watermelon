<script lang="ts">
  // Keys currently loaded in the system SSH agent (read-only).
  import { onMount } from 'svelte';
  import Icon from '../../components/Icon.svelte';
  import { api, copyText, errorMessage } from '../../lib/api';
  import { store } from '../../lib/state.svelte';
  import { plural } from './HostsUtil';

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
      store.toast('success', 'Fingerprint copied');
    } catch (e) {
      store.error('Could not copy', e);
    }
  }
</script>

<div class="card agc">
  <div class="hd">
    SSH agent<span class="mut">· {loading ? 'reading…' : plural(ids.length, 'key')}</span>
    <span class="grow"></span>
    <button class="btn sm ghost" onclick={load} disabled={loading}><Icon name="refresh" size={13} />Refresh</button>
  </div>
  {#if error}
    <div class="bd"><div class="banner err"><Icon name="alert" />{error}</div></div>
  {:else if !loading && !ids.length}
    <div class="empty">
      <Icon name="key" size={22} />
      <h3>No keys in the agent</h3>
      <p>No agent is running, or it holds no keys. Watermelon talks to the agent named by SSH_AUTH_SOCK, including 1Password, Bitwarden, KeePassXC and Secretive agents.</p>
    </div>
  {:else}
    <div class="list scroll">
      {#each ids as a, i (i)}
        {@const match = store.keys.find((k) => k.fingerprint === a.fingerprint)}
        <div class="lr">
          <Icon name="key" class="acc" />
          <div class="grow">
            <b>{a.comment || 'no comment'}</b>
            <small class="mono selectable">{a.algorithm} · {a.fingerprint}</small>
          </div>
          {#if match}<span class="chip ok" title="The same key is in your vault">vault: {match.name}</span>{/if}
          <button class="iconbtn" onclick={() => copyFp(a.fingerprint ?? '')} title="Copy fingerprint" aria-label="Copy fingerprint"><Icon name="copy" size={14} /></button>
        </div>
      {/each}
    </div>
  {/if}
  <div class="ft mut">Read only. Hosts with “Keys in the SSH agent” turned on try these keys; the agent never hands the private keys to Watermelon.</div>
</div>

<style>
  .agc { flex: 1; }
  .ft { padding: 10px 14px; border-top: 1px solid var(--line2); font-size: 11.5px; margin-top: auto; }
</style>
