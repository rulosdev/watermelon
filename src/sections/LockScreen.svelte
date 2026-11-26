<script lang="ts">
  import { onMount } from 'svelte';
  import Logo from '../components/Logo.svelte';
  import Icon from '../components/Icon.svelte';
  import Modal from '../components/Modal.svelte';
  import ProfilesPanel from '../components/ProfilesPanel.svelte';
  import { api, errorKind, errorMessage } from '../lib/api';
  import { store, type MenuItem } from '../lib/state.svelte';
  import { shake } from '../lib/motion';
  import { newProfile, switchProfile } from '../lib/profiles';
  import type { ProfileInfo } from '../lib/types';

  // unlock → (forgot) → recover with the key | start over
  type Mode = 'unlock' | 'forgot' | 'recover' | 'startover';
  let mode = $state<Mode>('unlock');

  let password = $state('');
  let error = $state<string | null>(null);
  let busy = $state(false);
  let input: HTMLInputElement | undefined = $state();
  let box: HTMLFormElement | undefined = $state();

  let rkey = $state('');
  let npw = $state('');
  let npw2 = $state('');
  let confirmText = $state('');
  const CONFIRM = 'start over';

  let profiles = $state<ProfileInfo[]>([]);
  let manage = $state(false);
  const current = $derived(profiles.find((p) => p.active) ?? null);
  const recoveryAt = $derived(store.app?.recoveryKeyCreatedAt ?? null);

  onMount(() => {
    api.profilesList().then((p) => (profiles = p)).catch(() => {});
    // The app stays mounted underneath (inert, hidden), but window-level shortcuts there
    // (Ctrl+S in an editor, Escape in a dialog) would still fire: stop keys aimed at it.
    const block = (e: KeyboardEvent) => {
      const t = e.target instanceof Element ? e.target : null;
      if (!t || t === document.body || t.closest('.layer')) e.stopImmediatePropagation();
    };
    window.addEventListener('keydown', block, true);
    return () => window.removeEventListener('keydown', block, true);
  });

  $effect(() => {
    void mode;
    setTimeout(() => (box?.querySelector('input') as HTMLInputElement | null)?.focus(), 60);
  });

  const runningTunnels = $derived(Object.values(store.tunnelStatus).filter((t) => t.status === 'running').length);
  const runningTransfers = $derived(store.transfers.filter((t) => t.state === 'running').length);

  function go(m: Mode) {
    mode = m;
    error = null;
    rkey = npw = npw2 = confirmText = '';
  }

  function fail(msg: string) {
    error = msg;
    shake(box);
  }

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
      fail(errorKind(err) === 'wrongPassword' ? 'Wrong master password' : errorMessage(err));
      password = '';
      input?.focus();
    } finally {
      busy = false;
    }
  }

  const recoverProblem = $derived(
    !rkey.trim() ? 'Type your recovery key.' : npw.length < 8 ? 'The new password needs at least 8 characters.' : npw !== npw2 ? "The new passwords don't match." : null,
  );

  async function recover(e: Event) {
    e.preventDefault();
    if (busy) return;
    if (recoverProblem) return fail(recoverProblem);
    busy = true;
    error = null;
    try {
      await api.vaultRecover(rkey, npw);
      rkey = npw = npw2 = '';
      await store.afterUnlock();
      store.toast('success', 'Vault opened with your recovery key', 'Your new master password is set. The recovery key still works; you can make a new one in Settings → Security.');
    } catch (err) {
      fail(errorMessage(err));
    } finally {
      busy = false;
    }
  }

  async function startOver(e: Event) {
    e.preventDefault();
    if (busy || confirmText.trim().toLowerCase() !== CONFIRM) return;
    busy = true;
    error = null;
    try {
      const archived = await api.vaultStartOver();
      store.resetWorkspace();
      await store.refreshApp(); // no vault now: the setup screen takes over
      store.toastNow('info', 'Your old vault is kept', `It is now the profile “${archived.name}”. Open it from the profile menu if you remember its password.`);
    } catch (err) {
      fail(errorMessage(err));
    } finally {
      busy = false;
    }
  }

  function profileMenu(e: MouseEvent) {
    const items: MenuItem[] = [
      { header: 'Profiles' },
      ...profiles.map((p) => ({ label: p.name, icon: p.active ? 'check' : 'user', run: () => switchProfile(p) })),
      { separator: true },
      { label: 'New profile…', icon: 'plus', run: () => newProfile().then(() => api.profilesList().then((p) => (profiles = p))) },
      { label: 'Manage profiles…', icon: 'gear', run: () => (manage = true) },
    ];
    store.openMenuBelow(e, items);
  }
</script>

<!-- keys typed here are for the lock screen only -->
<div class="lock" role="presentation" onkeydown={(e) => { if (e.key !== 'Escape' || !store.menu) e.stopPropagation(); }}>
  <button class="prof" onclick={profileMenu} title="Switch profile">
    <span class="av">{(current?.name ?? 'D').slice(0, 1).toUpperCase()}</span>
    <span class="ellipsis">{current?.name ?? 'Default'}</span>
    <Icon name="chevd" size={13} />
  </button>

  {#key mode}
    {#if mode === 'unlock'}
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
        <button class="link" type="button" onclick={() => go('forgot')}>Forgot your password?</button>
        <small>Vault: Argon2id + XChaCha20-Poly1305 · your keys never leave this device</small>
      </form>
    {:else if mode === 'forgot'}
      <form class="box wide" bind:this={box} onsubmit={(e) => e.preventDefault()}>
        <span class="badge-ico"><Icon name="key" size={26} /></span>
        <h1>Forgot your password?</h1>
        <p>Nobody can open the vault without it, not even Watermelon. This is what you can do:</p>
        <div class="opts">
          <button type="button" class="ocard" disabled={!recoveryAt} onclick={() => go('recover')}>
            <Icon name="key" size={18} class="acc" />
            <span class="grow"><b>Use your recovery key</b><small>{recoveryAt ? `Made on ${new Date(recoveryAt).toLocaleDateString()}. Opens the vault and sets a new password.` : 'This vault has no recovery key.'}</small></span>
            <Icon name="right" size={14} />
          </button>
          <button type="button" class="ocard" onclick={() => go('startover')}>
            <Icon name="refresh" size={18} class="acc" />
            <span class="grow"><b>Start over</b><small>Begin with an empty vault. This one is kept, locked, as a separate profile in case you remember.</small></span>
            <Icon name="right" size={14} />
          </button>
        </div>
        <button class="link" type="button" onclick={() => go('unlock')}><Icon name="left" size={13} />Back</button>
      </form>
    {:else if mode === 'recover'}
      <form class="box wide" bind:this={box} onsubmit={recover}>
        <span class="badge-ico"><Icon name="key" size={26} /></span>
        <h1>Use your recovery key</h1>
        <p>Type the key you saved, then choose a new master password.</p>
        <div class="fields">
          <div class="field">
            <label for="rk-key">Recovery key</label>
            <input id="rk-key" class="input mono rk" bind:value={rkey} placeholder="XXXX-XXXX-XXXX-XXXX-XXXX-XXXX-XXXX-XXXX" spellcheck="false" autocomplete="off" disabled={busy} />
          </div>
          <div class="field">
            <label for="rk-pw">New master password</label>
            <input id="rk-pw" class="input" type="password" autocomplete="new-password" bind:value={npw} disabled={busy} />
          </div>
          <div class="field">
            <label for="rk-pw2">Repeat it</label>
            <input id="rk-pw2" class="input" type="password" autocomplete="new-password" bind:value={npw2} disabled={busy} aria-invalid={!!npw2 && npw2 !== npw} />
          </div>
        </div>
        {#if error}<div class="err"><Icon name="alert" size={14} />{error}</div>{/if}
        <button class="btn pri big" type="submit" disabled={busy}>
          {#if busy}<span class="spinner"></span>Opening…{:else}<Icon name="unlock" size={15} />Open vault{/if}
        </button>
        <button class="link" type="button" onclick={() => go('forgot')} disabled={busy}><Icon name="left" size={13} />Back</button>
      </form>
    {:else}
      <form class="box wide" bind:this={box} onsubmit={startOver}>
        <span class="badge-ico warn"><Icon name="refresh" size={26} /></span>
        <h1>Start over</h1>
        <ul class="facts">
          <li><Icon name="archive" size={14} />This vault is kept, still locked, as the profile <b>“{current?.name ?? 'Default'} (archived {new Date().toISOString().slice(0, 10)})”</b>. If the password comes back to you, open it from the profile menu.</li>
          <li><Icon name="lock" size={14} />Then you create a new master password and start with an empty vault. An encrypted backup can be restored from Settings → Data.</li>
          {#if runningTunnels || runningTransfers}<li><Icon name="alert" size={14} />Running tunnels and transfers stop.</li>{/if}
        </ul>
        <div class="field full">
          <label for="so-confirm">Type <b class="mono">{CONFIRM}</b> to confirm</label>
          <input id="so-confirm" class="input" bind:value={confirmText} spellcheck="false" autocomplete="off" disabled={busy} />
        </div>
        {#if error}<div class="err"><Icon name="alert" size={14} />{error}</div>{/if}
        <button class="btn pri danger big" type="submit" disabled={busy || confirmText.trim().toLowerCase() !== CONFIRM}>
          {#if busy}<span class="spinner"></span>{/if}Start over
        </button>
        <button class="link" type="button" onclick={() => go('forgot')} disabled={busy}><Icon name="left" size={13} />Back</button>
      </form>
    {/if}
  {/key}
</div>

{#if manage}
  <Modal title="Profiles" icon="user" width={500} onclose={() => { manage = false; api.profilesList().then((p) => (profiles = p)).catch(() => {}); }}>
    <ProfilesPanel />
  </Modal>
{/if}

<style>
  .lock { position: fixed; inset: 0; z-index: 140; display: grid; place-items: center; background: radial-gradient(600px 400px at 50% 40%, var(--soft2), transparent 70%), var(--bg); animation: wm-fade var(--t-slow) var(--ease-out); }
  .box { width: 380px; display: flex; flex-direction: column; align-items: center; gap: 14px; text-align: center; }
  .box.wide { width: 440px; }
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
  .link { display: inline-flex; align-items: center; gap: 5px; background: none; border: none; color: var(--muted); font-size: 12.5px; cursor: pointer; padding: 2px 4px; border-radius: 5px; transition: color var(--t-fast) var(--ease-out); }
  .link:hover:not(:disabled) { color: var(--fg); }

  .prof { position: absolute; top: 16px; left: 50%; transform: translateX(-50%); display: flex; align-items: center; gap: 8px; max-width: 280px; padding: 5px 10px 5px 5px; border-radius: 999px; border: 1px solid var(--line); background: var(--panel); color: var(--fg); font-size: 12.5px; cursor: pointer; transition: border-color var(--t-fast) var(--ease-out), background-color var(--t-fast) var(--ease-out); }
  .prof:hover { border-color: color-mix(in srgb, var(--muted) 40%, var(--line)); }
  .av { width: 22px; height: 22px; border-radius: 50%; display: grid; place-items: center; background: var(--accent); color: var(--accent-fg); font-size: 11px; font-weight: 700; flex: none; }

  .badge-ico { width: 56px; height: 56px; border-radius: 16px; display: grid; place-items: center; background: var(--soft); color: var(--accent); }
  .badge-ico.warn { background: rgba(227, 179, 65, 0.14); color: var(--warn); }
  .opts { width: 100%; display: flex; flex-direction: column; gap: 8px; }
  .ocard { display: flex; align-items: center; gap: 12px; width: 100%; padding: 12px 14px; border-radius: var(--rad); border: 1px solid var(--line); background: var(--card); color: var(--fg); text-align: left; cursor: pointer; transition: border-color var(--t-base) var(--ease-out), background-color var(--t-base) var(--ease-out), transform var(--t-fast) var(--ease-out); }
  .ocard:hover:not(:disabled) { border-color: color-mix(in srgb, var(--accent) 45%, var(--line)); background: color-mix(in srgb, var(--accent) 4%, var(--card)); }
  .ocard:active:not(:disabled) { transform: scale(0.985); }
  .ocard:disabled { opacity: 0.5; cursor: default; }
  .ocard b { display: block; font-size: 13px; }
  .ocard small { display: block; margin-top: 2px; line-height: 1.45; }
  .fields { width: 100%; display: flex; flex-direction: column; gap: 10px; text-align: left; }
  .rk { letter-spacing: 0.06em; text-transform: uppercase; }
  .facts { list-style: none; display: flex; flex-direction: column; gap: 10px; text-align: left; font-size: 12.5px; color: var(--muted); }
  .facts li { display: flex; gap: 10px; align-items: flex-start; line-height: 1.5; }
  .facts li :global(svg) { flex: none; margin-top: 2px; color: var(--fg); }
  .facts b { color: var(--fg); }
  .full { width: 100%; text-align: left; }
</style>
