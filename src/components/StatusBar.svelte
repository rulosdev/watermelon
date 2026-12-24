<script lang="ts">
  import Icon from './Icon.svelte';
  import { store, fmtRate } from '../lib/state.svelte';
  import { binding, pretty } from '../lib/keys';
  import { t } from '../lib/i18n.svelte';

  const tab = $derived(store.activeTab);
  const host = $derived(store.hostById(tab?.hostId));
  const st = $derived(host ? store.conn[host.id]?.state : undefined);
  const d = $derived(host ? store.details[host.id] : undefined);
  const lat = $derived(host ? store.latency[host.id] : undefined);
  const running = $derived(store.transfers.filter((t) => t.state === 'running'));
  const speed = $derived(running.reduce((n, t) => n + t.speedBps, 0));
  const tunnels = $derived(Object.values(store.tunnelStatus).filter((t) => t.status === 'running').length);
  const waiting = $derived(store.agents.filter((a) => a.state === 'waiting').length);

  function short(s: string) {
    return s.replace('@openssh.com', '').replace('-sha256', '');
  }
</script>

<div class="st">
  {#if host}
    <button class="item strong" title={t('app.status.editHost', { host: host.label })} onclick={() => host && store.editHost(host.id)}>
      <span class="dot {st === 'connected' ? '' : st === 'failed' ? 'bad' : st ? 'warn' : 'off'}"></span>{host.label}
    </button>
    {#if d && st === 'connected'}
      <span class="item" title={t('app.status.hostKey', { fingerprint: d.hostKeyFingerprint })}><Icon name="shield" size={13} />{d.user} · {d.hostKeyAlgorithm.replace('ssh-', '')}</span>
      <span class="item" title={t('app.status.kexCipher')}>{short(d.kex)} · {short(d.cipher)}</span>
      {#if lat}<span class="item">{lat} ms</span>{/if}
      {#if d.via.length}<span class="item">{t('app.status.via', { chain: d.via.join(' → ') })}</span>{/if}
    {:else if st}
      <span class="item">{t(`common.conn.${st}`)}</span>
    {/if}
  {:else if tab?.kind === 'local'}
    <span class="item strong"><Icon name="term" size={13} />{t('app.thisComputer')}</span>
  {/if}
  <span class="grow"></span>
  {#if waiting}
    <button class="item warn" onclick={() => store.openSection('agents')}><Icon name="spark" size={13} />{t('app.status.agentsWaiting', { count: waiting })}</button>
  {/if}
  {#if tunnels}
    <button class="item" onclick={() => store.openSection('tunnels')}><Icon name="tunnel" size={13} />{t('app.status.tunnels', { count: tunnels })}</button>
  {/if}
  {#if running.length}
    <button class="item" title={t('app.withShortcut', { label: t('app.sections.transfers'), key: pretty(binding(store.settings, 'transfers')) })} onclick={() => store.openSection('transfers')}><Icon name="swap" size={13} />{t('app.status.transfers', { count: running.length, rate: fmtRate(speed) })}</button>
  {/if}
  <span class="item">{host?.encoding?.toUpperCase() ?? 'UTF-8'}</span>
  <button class="item" title={t('app.withShortcut', { label: t('app.lock'), key: pretty(binding(store.settings, 'lock')) })} aria-label={t('app.lockApp')} onclick={() => store.lock()}><Icon name="lock" size={13} /></button>
</div>

<style>
  .st { height: 26px; flex: none; display: flex; align-items: center; gap: 2px; padding: 0 8px; font-size: 11.5px; color: var(--muted); background: var(--chrome); border-top: 1px solid var(--line); white-space: nowrap; overflow: hidden; }
  .item { display: flex; align-items: center; gap: 6px; padding: 0 6px; height: 22px; border-radius: 5px; background: none; border: none; color: inherit; font: inherit; }
  button.item { cursor: pointer; }
  button.item:hover { background: color-mix(in srgb, var(--fg) 6%, transparent); color: var(--fg); }
  .strong { color: var(--fg); }
  .warn { color: var(--warn); }
</style>
