<script lang="ts">
  import Logo from '../components/Logo.svelte';
  import Icon from '../components/Icon.svelte';
  import { api, errorKind, errorMessage } from '../lib/api';
  import { store } from '../lib/state.svelte';
  import { shake } from '../lib/motion';

  let password = $state('');
  let error = $state<string | null>(null);
  let busy = $state(false);
  let input: HTMLInputElement | undefined = $state();
  let box: HTMLFormElement | undefined = $state();

  $effect(() => {
    setTimeout(() => input?.focus(), 50);
  });

  const runningTunnels = $derived(Object.values(store.tunnelStatus).filter((t) => t.status === 'running').length);
  const runningTransfers = $derived(store.transfers.filter((t) => t.state === 'running').length);

  async function unlock(e: Event) {
    e.preventDefault();
    if (!password || busy) return;
    busy = true;
    error = null;
    try {
      await api.vaultUnlock(password);
      password = '';
      await store.afterUnlock();
    } catch (err) {
      error = errorKind(err) === 'wrongPassword' ? 'Wrong master password' : errorMessage(err);
      password = '';
      shake(box);
      input?.focus();
    } finally {
      busy = false;
    }
  }
</script>

<div class="lock">
  <form class="box" bind:this={box} onsubmit={unlock}>
    <Logo size={76} />
    <h1>Watermelon is locked</h1>
    <p>
      {#if runningTunnels || runningTransfers}
        {runningTunnels ? `${runningTunnels} tunnel${runningTunnels > 1 ? 's' : ''}` : ''}{runningTunnels && runningTransfers ? ' and ' : ''}{runningTransfers ? `${runningTransfers} transfer${runningTransfers > 1 ? 's' : ''}` : ''} keep running.
      {:else}
        Enter your master password to open the vault.
      {/if}
    </p>
    <input
      bind:this={input}
      class="input pw"
      class:bad={!!error}
      type="password"
      autocomplete="current-password"
      placeholder="Master password"
      bind:value={password}
      disabled={busy}
      aria-label="Master password"
    />
    {#if error}<div class="err"><Icon name="alert" size={14} />{error}</div>{/if}
    <button class="btn pri big" type="submit" disabled={!password || busy}>
      {#if busy}<span class="spinner"></span>Unlocking…{:else}<Icon name="unlock" size={15} />Unlock{/if}
    </button>
    <small>Vault: Argon2id + XChaCha20-Poly1305 · your keys never leave this device</small>
  </form>
</div>

<style>
  .lock { position: fixed; inset: 0; z-index: 140; display: grid; place-items: center; background: radial-gradient(600px 400px at 50% 40%, var(--soft2), transparent 70%), var(--bg); animation: wm-fade var(--t-slow) var(--ease-out); }
  .box { width: 380px; display: flex; flex-direction: column; align-items: center; gap: 14px; text-align: center; }
  .box > :global(*) { animation: wm-rise calc(var(--t-slow) * 1.25) var(--ease-out) backwards; }
  .box > :global(:nth-child(2)) { animation-delay: var(--stagger); }
  .box > :global(:nth-child(3)) { animation-delay: calc(var(--stagger) * 2); }
  .box > :global(:nth-child(4)) { animation-delay: calc(var(--stagger) * 3); }
  .box > :global(:nth-child(n + 5)) { animation-delay: calc(var(--stagger) * 4); }
  h1 { font-size: 22px; letter-spacing: -0.02em; }
  p { color: var(--muted); font-size: 13px; }
  .pw { height: 42px; font-size: 16px; text-align: center; letter-spacing: 0.1em; }
  .pw.bad { border-color: var(--danger); }
  .big { width: 100%; padding: 9px 12px; font-size: 13.5px; }
  .err { color: var(--danger); display: flex; gap: 6px; align-items: center; font-size: 12.5px; animation: wm-fade var(--t-base) var(--ease-out) !important; }
  small { color: var(--muted); font-size: 11.5px; }
</style>
