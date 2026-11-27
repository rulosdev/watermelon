<script lang="ts" module>
  // The unlock window opens by itself at app start, and once per lock when the user comes
  // back to Watermelon (its window gets the focus or becomes visible): typing the password
  // straight away then lands in that window, not in this one.
  let openedAtStart = false;
</script>

<script lang="ts">
  // The master password and the recovery key are never typed here: Unlock (or Enter, or
  // any key) opens the secure prompt window, which this window can't read. This screen
  // says where to answer and can bring that window forward.
  import { onMount } from 'svelte';
  import Logo from '../components/Logo.svelte';
  import Icon from '../components/Icon.svelte';
  import Modal from '../components/Modal.svelte';
  import ProfilesPanel from '../components/ProfilesPanel.svelte';
  import { api, errorKind, errorMessage, isTauri } from '../lib/api';
  import { store, type MenuItem } from '../lib/state.svelte';
  import { reloadLocalBookmarks } from '../lib/bookmarks.svelte';
  import { shake } from '../lib/motion';
  import { anyModalOpen } from '../lib/modalStack';
  import { newProfile, switchProfile } from '../lib/profiles';
  import { SecureFlow } from '../lib/secureFlow.svelte';
  import type { ProfileInfo } from '../lib/types';

  // unlock → (forgot) → recover with the key | start over
  type Mode = 'unlock' | 'forgot' | 'recover' | 'startover';
  let mode = $state<Mode>('unlock');

  /** The vault conversation open in the prompt window, if this screen started one. */
  const flow = new SecureFlow<'unlock' | 'recover'>(['unlock', 'recover', 'confirm']);
  const waiting = $derived(flow.active);
  let openedThisLock = false;
  /** Non-null only while the smoke test runs (`dev_smoke`; release builds never). */
  const smokeRun = isTauri ? api.devSmoke().catch(() => null) : Promise.resolve(null);
  let error = $state<string | null>(null);
  let busy = $state(false);
  let box: HTMLElement | undefined = $state();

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
    // Enter or a typed character on the lock screen itself opens the unlock window.
    const block = (e: KeyboardEvent) => {
      const t = e.target instanceof Element ? e.target : null;
      if (!t || t === document.body || t.closest('.layer')) {
        e.stopImmediatePropagation();
        lockKey(e);
      }
    };
    window.addEventListener('keydown', block, true);
    const back = () => {
      if (document.visibilityState === 'visible' && document.hasFocus()) openOnce();
    };
    if (!openedAtStart) {
      openedAtStart = true;
      openOnce();
    } else back();
    window.addEventListener('focus', back);
    document.addEventListener('visibilitychange', back);
    return () => {
      window.removeEventListener('keydown', block, true);
      window.removeEventListener('focus', back);
      document.removeEventListener('visibilitychange', back);
    };
  });

  /** Opens the unlock window by itself, once for this lock (see the module comment). */
  function openOnce() {
    if (openedThisLock || mode !== 'unlock' || flow.active) return;
    openedThisLock = true;
    // The smoke test (debug builds) starts every vault conversation itself: one opened
    // here would take over its own.
    void smokeRun.then((smoke) => {
      if (!smoke && !flow.active) void unlock();
    });
  }

  $effect(() => {
    void mode;
    setTimeout(() => (box?.querySelector('input, .btn.pri') as HTMLElement | null)?.focus(), 60);
  });

  const runningTunnels = $derived(Object.values(store.tunnelStatus).filter((t) => t.status === 'running').length);
  const runningTransfers = $derived(store.transfers.filter((t) => t.state === 'running').length);

  function go(m: Mode) {
    mode = m;
    error = null;
    confirmText = '';
  }

  function fail(msg: string) {
    error = msg;
    shake(box);
  }

  /** Brings the open prompt window forward; if it was lost, opens it again. */
  function showWindow() {
    void flow.show(() => void (waiting === 'recover' ? recover() : unlock()));
  }

  /** Enter or a printable key on the lock screen: open the unlock window (or show it).
   *  The key itself is dropped, never passed on: it may be the password's first letter. */
  function lockKey(e: KeyboardEvent) {
    if (mode !== 'unlock' || manage || store.menu || anyModalOpen() || e.ctrlKey || e.metaKey || e.altKey) return;
    if (e.key !== 'Enter' && e.key.length !== 1) return;
    e.preventDefault();
    openedThisLock = true;
    if (waiting) showWindow();
    else void unlock();
  }

  function flowError(err: unknown) {
    const kind = errorKind(err);
    // Closing the window is not an error.
    if (kind === 'cancelled') return;
    // "Forgot your password?" in the unlock window
    if (kind === 'forgotPassword') return go('forgot');
    fail(errorMessage(err));
  }

  async function unlock() {
    if (waiting) return showWindow();
    error = null;
    await flow.run(
      'unlock',
      async () => {
        await api.vaultUnlock();
        await store.afterUnlock();
      },
      flowError,
    );
  }

  async function recover() {
    if (waiting === 'recover') return showWindow();
    if (waiting) return; // the unlock window is open: it has its own "Forgot your password?"
    go('recover');
    await flow.run(
      'recover',
      async () => {
        await api.vaultRecover();
        await store.afterUnlock();
        store.toast('success', 'Vault opened with your recovery key', 'Your new master password is set. The recovery key still works; you can make a new one in Settings → Security.');
      },
      flowError,
    );
  }

  async function startOver(e: Event) {
    e.preventDefault();
    if (busy || confirmText.trim().toLowerCase() !== CONFIRM) return;
    busy = true;
    error = null;
    try {
      const archived = await api.vaultStartOver();
      store.resetWorkspace(archived.id);
      reloadLocalBookmarks();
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
<div
  class="lock"
  role="presentation"
  onkeydown={(e) => {
    if (e.key !== 'Escape' || !store.menu) e.stopPropagation();
    // On one of this screen's buttons Enter clicks it; other keys still open the window.
    if (e.key !== 'Enter' && e.key !== ' ' && e.target instanceof HTMLButtonElement) lockKey(e);
  }}
>
  <button class="prof" onclick={profileMenu} title="Switch profile">
    <span class="av">{(current?.name ?? 'D').slice(0, 1).toUpperCase()}</span>
    <span class="ellipsis">{current?.name ?? 'Default'}</span>
    <Icon name="chevd" size={13} />
  </button>

  {#key mode}
    {#if mode === 'unlock'}
      <div class="box" bind:this={box}>
        <Logo size={76} />
        <h1>Watermelon is locked</h1>
        <p>
          {#if runningTunnels || runningTransfers}
            {runningTunnels ? `${runningTunnels} tunnel${runningTunnels > 1 ? 's' : ''}` : ''}{runningTunnels && runningTransfers ? ' and ' : ''}{runningTransfers ? `${runningTransfers} transfer${runningTransfers > 1 ? 's' : ''}` : ''} keep running.
          {:else}
            Your hosts, keys and passwords are encrypted until you unlock.
          {/if}
        </p>
        {#if waiting}
          <div class="pending" role="status">
            <span class="pulse"></span>
            <span>{waiting === 'recover' ? 'Use your recovery key in the Watermelon window.' : 'Enter your master password in the Watermelon window.'}</span>
          </div>
          <button class="btn big" type="button" onclick={showWindow}><Icon name="external" size={15} />Show window</button>
        {:else}
          <button class="btn pri big" type="button" onclick={unlock}><Icon name="unlock" size={15} />Unlock</button>
          <small class="keyhint">or press <span class="kbd">Enter</span></small>
        {/if}
        {#if error}<div class="err"><Icon name="alert" size={14} />{error}</div>{/if}
        <button class="link" type="button" onclick={() => go('forgot')}>Forgot your password?</button>
        <small>Vault: Argon2id + XChaCha20-Poly1305 · your keys never leave this device</small>
      </div>
    {:else if mode === 'forgot'}
      <div class="box wide" bind:this={box}>
        <span class="badge-ico"><Icon name="key" size={26} /></span>
        <h1>Forgot your password?</h1>
        <p>Nobody can open the vault without it, not even Watermelon. This is what you can do:</p>
        {#if waiting}
          <div class="pending" role="status">
            <span class="pulse"></span>
            <span>{waiting === 'recover' ? 'The recovery window is open.' : 'The unlock window is still open. Close it first, or use “Forgot your password?” in it.'}</span>
            <button class="btn sm" type="button" onclick={showWindow}>Show window</button>
          </div>
        {/if}
        <div class="opts">
          <button type="button" class="ocard" disabled={!recoveryAt || waiting === 'unlock'} onclick={recover}>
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
      </div>
    {:else if mode === 'recover'}
      <div class="box wide" bind:this={box}>
        <span class="badge-ico"><Icon name="key" size={26} /></span>
        <h1>Use your recovery key</h1>
        {#if waiting === 'recover'}
          <p>Type the key you saved, then choose a new master password, in the Watermelon window.</p>
          <div class="pending" role="status"><span class="pulse"></span><span>Waiting for the Watermelon window…</span></div>
          <button class="btn big" type="button" onclick={showWindow}><Icon name="external" size={15} />Show window</button>
        {:else}
          <p>The window was closed. Open it again to type your recovery key and choose a new master password.</p>
          <button class="btn pri big" type="button" onclick={recover}><Icon name="key" size={15} />Enter recovery key</button>
        {/if}
        {#if error}<div class="err"><Icon name="alert" size={14} />{error}</div>{/if}
        <button class="link" type="button" onclick={() => go('forgot')}><Icon name="left" size={13} />Back</button>
      </div>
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
  .big { width: 100%; padding: 9px 12px; font-size: 13.5px; }
  .err { color: var(--danger); display: flex; gap: 6px; align-items: center; font-size: 12.5px; animation: wm-fade var(--t-base) var(--ease-out) !important; }
  small { color: var(--muted); font-size: 11.5px; }
  .keyhint { margin-top: -6px; color: var(--faint); }
  .pending .btn { flex: none; }
  .pending { width: 100%; display: flex; align-items: center; justify-content: center; gap: 10px; padding: 11px 14px; border-radius: var(--rad); border: 1px solid color-mix(in srgb, var(--accent) 35%, var(--line)); background: var(--soft2); font-size: 12.5px; }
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
  .facts { list-style: none; display: flex; flex-direction: column; gap: 10px; text-align: left; font-size: 12.5px; color: var(--muted); }
  .facts li { display: flex; gap: 10px; align-items: flex-start; line-height: 1.5; }
  .facts li :global(svg) { flex: none; margin-top: 2px; color: var(--fg); }
  .facts b { color: var(--fg); }
  .full { width: 100%; text-align: left; }
</style>
