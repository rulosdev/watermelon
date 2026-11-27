<script lang="ts">
  // First run: (1) create the vault, (2) save its recovery key, (3) bring in what you
  // have, (4) pick a look.
  // The app shell shows this while there is no vault, or until settings.onboarded is set.
  // The master password and the recovery key never appear here: they are typed and shown
  // in the secure prompt window, and this page says so while it is open.
  import { onMount } from 'svelte';
  import Icon from '../components/Icon.svelte';
  import Logo from '../components/Logo.svelte';
  import { api, errorKind, errorMessage } from '../lib/api';
  import { store } from '../lib/state.svelte';
  import type * as T from '../lib/types';
  import SettingsAppearance from './parts/SettingsAppearance.svelte';
  import WelcomeImport from './parts/WelcomeImport.svelte';
  import { plural } from './parts/HostsUtil';
  import { SecureFlow } from '../lib/secureFlow.svelte';

  // Setup can be interrupted (a lock, sleep, quitting) and comes back after the unlock. A
  // vault without a recovery key hasn't finished the key step: setup has no way to skip it.
  const resumedAtKey = !!store.app?.vaultExists && !store.app.recoveryKeyCreatedAt;
  let step = $state(!store.app?.vaultExists ? 0 : resumedAtKey ? 1 : 2);
  /** A step's prompt window is open. */
  const flow = new SecureFlow<'create' | 'key'>(['create', 'confirm', 'secret']);
  const waiting = $derived(!!flow.active);
  let stepError = $state<string | null>(null);
  /** What the key step says: setup resumed at it, the key's window closed before the key
   *  was confirmed (so it wasn't kept), or the window closed at the password. */
  let keyNote = $state<'resumed' | 'dismissed' | 'closed' | null>(resumedAtKey ? 'resumed' : null);
  let finishing = $state(false);
  let imported = $state<T.ImportReport | null>(null);

  const STEPS = ['Protect your vault', 'Save a recovery key', 'Bring in what you already have', 'Pick a look'];

  onMount(() => {
    store.setupRunning = true;
  });

  /** Brings the open prompt window forward; if it was lost, opens it again. */
  function showWindow() {
    void flow.show(() => void (flow.active === 'create' ? create(true) : saveRecoveryKey(true)));
  }

  async function create(again = false) {
    if (flow.active && !again) return showWindow();
    stepError = null;
    await flow.run(
      'create',
      async () => {
        await api.vaultCreate();
        await store.afterUnlock();
        step = 1;
        // Straight on to the recovery key: no password needed again right after creating.
        setTimeout(() => void saveRecoveryKey(), 250);
      },
      (err) => {
        if (errorKind(err) !== 'cancelled') stepError = errorMessage(err);
      },
    );
  }

  async function saveRecoveryKey(again = false) {
    if (flow.active && !again) return showWindow();
    stepError = null;
    await flow.run(
      'key',
      async () => {
        const saved = await api.vaultRecoveryCreate();
        await store.refreshApp();
        if (saved) {
          keyNote = null;
          step = 2;
        } else keyNote = 'dismissed';
      },
      (err) => {
        if (errorKind(err) === 'cancelled') keyNote = keyNote === 'resumed' ? 'resumed' : 'closed';
        else stepError = errorMessage(err);
      },
    );
  }

  // ------------------------------------------------------------ finish

  async function finish() {
    if (finishing) return;
    finishing = true;
    try {
      await api.onboardingDone();
      await store.patchSettings((s) => (s.onboarded = true));
      store.setupRunning = false;
    } catch (e) {
      store.error('Could not finish setup', e);
    } finally {
      finishing = false;
    }
  }
</script>

<div class="wel">
  <div class="hero">
    <Logo size={64} />
    <h1>Welcome to Watermelon</h1>
    <p>Fast, private SSH and SFTP. No account needed: everything stays on this computer unless you turn on sync.</p>
    <ol class="steps">
      {#each STEPS as label, i (i)}
        <li class:on={step === i} class:done={step > i} aria-current={step === i ? 'step' : undefined}>
          <b>{#if step > i}<Icon name="check" size={13} stroke={2.6} />{:else}{i + 1}{/if}</b>{label}
        </li>
      {/each}
    </ol>
    <small class="foot">Open source · MIT · no telemetry</small>
  </div>

  <div class="main">
    {#if step === 0}
      <div class="card">
        <div class="hd"><Icon name="lock" class="acc" />Create your vault</div>
        <div class="bd">
          <p>Your hosts, keys, passwords and command history are kept in an encrypted vault on this computer, locked with a master password.</p>
          <ul class="facts">
            <li><Icon name="shield" size={14} />You type it in a separate Watermelon window that nothing else in the app can read.</li>
            <li><Icon name="key" size={14} />Next you get a <b>recovery key</b>, the only other way in if you forget the password.</li>
            <li><Icon name="lock" size={14} />Argon2id + XChaCha20-Poly1305. There is no account and no copy anywhere else.</li>
          </ul>
          {#if waiting}<div class="pending" role="status"><span class="pulse"></span><span>Choose your master password in the Watermelon window.</span><button class="btn sm" onclick={showWindow}>Show window</button></div>{/if}
          {#if stepError}<div class="banner err"><Icon name="alert" />{stepError}</div>{/if}
        </div>
      </div>
      <div class="acts">
        <button class="btn pri" onclick={() => create()} disabled={waiting}>{#if waiting}<span class="spinner"></span>{:else}<Icon name="lock" size={15} />{/if}Create master password…</button>
      </div>
    {:else if step === 1}
      <div class="card">
        <div class="hd"><Icon name="key" class="acc" />Save your recovery key</div>
        <div class="bd">
          <p>If you ever forget the master password, this key opens the vault and lets you set a new one. <b>It is shown only once</b>, and anyone who has it can open the vault, so keep it as safe as the password: in a password manager, or on paper.</p>
          {#if waiting}
            <div class="pending" role="status"><span class="pulse"></span><span>Your recovery key is in the Watermelon window.</span><button class="btn sm" onclick={showWindow}>Show window</button></div>
          {:else if keyNote === 'resumed'}
            <div class="banner warn"><Icon name="alert" /><span>Setup stopped before your recovery key was saved. Make it now: it is the only way back in if you forget the master password.</span></div>
          {:else if keyNote === 'dismissed'}
            <div class="banner warn"><Icon name="alert" /><span>The window closed before you confirmed saving the key, so that key was not kept. Show a new one when you are ready.</span></div>
          {:else if keyNote === 'closed'}
            <div class="banner"><Icon name="info" /><span>The window was closed before a key was made.</span></div>
          {/if}
          {#if stepError}<div class="banner err"><Icon name="alert" />{stepError}</div>{/if}
        </div>
      </div>
      <div class="acts">
        <button class="btn pri" onclick={() => saveRecoveryKey()} disabled={waiting}>{#if waiting}<span class="spinner"></span>{:else}<Icon name="key" size={15} />{/if}{keyNote === 'dismissed' ? 'Show a new recovery key' : 'Show my recovery key'}</button>
      </div>
    {:else if step <= 2}
      <WelcomeImport
        skipLabel="Skip, start empty"
        onskip={() => (step = 3)}
        onfinish={(r) => {
          imported = r;
          step = 3;
        }}
      />
    {:else}
      <div class="card">
        <div class="hd"><Icon name="palette" class="acc" />Pick a look<span class="grow"></span><span class="mut">change it any time in Settings</span></div>
        <div class="bd"><SettingsAppearance /></div>
      </div>
      {#if imported && imported.hostsAdded + imported.keysAdded > 0}
        <p class="mut done">Imported {plural(imported.hostsAdded, 'host')} and {plural(imported.keysAdded, 'key')}. They are waiting in Hosts.</p>
      {/if}
      <div class="acts">
        <button class="btn ghost" onclick={() => (step = 2)} disabled={finishing}><Icon name="left" size={14} />Back</button>
        <button class="btn pri" onclick={finish} disabled={finishing}>{#if finishing}<span class="spinner"></span>{/if}Start using Watermelon<Icon name="right" size={14} /></button>
      </div>
    {/if}
  </div>
</div>

<style>
  .wel { position: fixed; inset: 0; z-index: 150; background: var(--bg); display: grid; grid-template-columns: minmax(0, 1fr) minmax(0, 1.15fr); gap: 34px; padding: 44px 52px; overflow: auto; }
  .hero { display: flex; flex-direction: column; gap: 14px; justify-content: center; min-height: 0; }
  .hero > :global(*) { animation: wm-rise var(--t-slow) var(--ease-out) backwards; }
  .hero > :global(:nth-child(2)) { animation-delay: var(--stagger); }
  .hero > :global(:nth-child(3)) { animation-delay: calc(var(--stagger) * 2); }
  .hero > :global(:nth-child(4)) { animation-delay: calc(var(--stagger) * 3); }
  .hero > :global(:nth-child(5)) { animation-delay: calc(var(--stagger) * 4); }
  /* each step's card settles in as it replaces the last */
  .main > :global(.card) { animation: wm-rise var(--t-slow) var(--ease-out) calc(var(--stagger) * 2) backwards; }
  .hero h1 { font-size: 30px; letter-spacing: -0.025em; line-height: 1.1; }
  .hero > p { color: var(--muted); font-size: 14px; max-width: 380px; }
  .steps { list-style: none; display: flex; flex-direction: column; gap: 8px; margin-top: 8px; }
  .steps li { display: flex; align-items: center; gap: 10px; font-size: 13px; color: var(--muted); transition: color var(--t-base) var(--ease-out); }
  .steps li b { width: 24px; height: 24px; border-radius: 50%; display: grid; place-items: center; border: 1px solid var(--line); font-size: 11.5px; color: var(--muted); flex: none; transition: background-color var(--t-slow) var(--ease-out), border-color var(--t-slow) var(--ease-out), color var(--t-base); }
  .steps li.on { color: var(--fg); font-weight: 600; }
  .steps li.on b { background: var(--accent); border-color: var(--accent); color: var(--accent-fg); }
  .steps li.done b { border-color: var(--accent); color: var(--accent); }
  .foot { color: var(--faint); font-size: 11.5px; margin-top: 18px; }
  .main { display: flex; flex-direction: column; gap: 14px; justify-content: center; min-width: 0; min-height: 0; max-width: 640px; width: 100%; }
  .main > .card { flex: none; }
  .bd p { font-size: 12.5px; line-height: 1.55; }
  .facts { list-style: none; display: flex; flex-direction: column; gap: 9px; font-size: 12.5px; color: var(--muted); }
  .facts li { display: flex; gap: 10px; align-items: flex-start; line-height: 1.5; }
  .facts li :global(svg) { flex: none; margin-top: 2px; color: var(--accent); }
  .facts b { color: var(--fg); }
  .pending { display: flex; align-items: center; gap: 10px; padding: 9px 12px; border-radius: var(--rad-s); border: 1px solid color-mix(in srgb, var(--accent) 35%, var(--line)); background: var(--soft2); font-size: 12.5px; animation: wm-rise var(--t-slow) var(--ease-out); }
  .pending > span:nth-child(2) { flex: 1; }
  .acts { display: flex; justify-content: flex-end; gap: 8px; flex: none; }
  .done { font-size: 12.5px; }
  @media (max-width: 860px) {
    .wel { grid-template-columns: 1fr; padding: 28px 22px; gap: 20px; }
    .hero { justify-content: flex-start; }
  }
</style>
