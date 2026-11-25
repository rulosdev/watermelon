<script lang="ts">
  // First run: (1) create the vault, (2) save its recovery key, (3) bring in what you
  // have, (4) pick a look.
  // The app shell shows this while there is no vault, or until settings.onboarded is set.
  import { onMount } from 'svelte';
  import Icon from '../components/Icon.svelte';
  import Logo from '../components/Logo.svelte';
  import { api, errorMessage } from '../lib/api';
  import { store } from '../lib/state.svelte';
  import type * as T from '../lib/types';
  import SettingsAppearance from './parts/SettingsAppearance.svelte';
  import RecoveryKeyView from '../components/RecoveryKeyView.svelte';
  import WelcomeImport from './parts/WelcomeImport.svelte';
  import { plural } from './parts/HostsUtil';

  let step = $state(store.app?.vaultExists ? 2 : 0);
  let recoveryKey = $state<string | null>(null);
  let recoverySaved = $state(false);
  let password = $state('');
  let repeat = $state('');
  let creating = $state(false);
  let createError = $state<string | null>(null);
  let finishing = $state(false);
  let imported = $state<T.ImportReport | null>(null);
  let pwEl: HTMLInputElement | undefined = $state();

  const STEPS = ['Protect your vault', 'Save a recovery key', 'Bring in what you already have', 'Pick a look'];

  onMount(() => {
    store.setupRunning = true;
    if (step === 0) setTimeout(() => pwEl?.focus(), 60);
  });

  // ------------------------------------------------------------ password strength

  const COMMON = ['password', 'passw0rd', '123456', '12345678', 'qwerty', 'letmein', 'welcome', 'admin', 'iloveyou', 'watermelon', 'abc123', 'monkey', 'dragon'];

  function strength(pw: string): { score: number; label: string; hint: string } {
    if (!pw) return { score: 0, label: '', hint: '' };
    let pool = 0;
    if (/[a-z]/.test(pw)) pool += 26;
    if (/[A-Z]/.test(pw)) pool += 26;
    if (/\d/.test(pw)) pool += 10;
    if (/[^\w\s]/.test(pw)) pool += 33;
    if (/\s/.test(pw)) pool += 1;
    if (/[^\x00-\x7f]/.test(pw)) pool += 60;
    let bits = pw.length * Math.log2(Math.max(pool, 2));
    if (/(.)\1{2,}/.test(pw)) bits -= 12;
    if (/(0123|1234|2345|3456|4567|5678|6789|abcd|bcde|qwer|asdf|zxcv)/i.test(pw)) bits -= 14;
    const lower = pw.toLowerCase();
    if (COMMON.some((c) => lower.includes(c))) bits = Math.min(bits, 30);
    if (pw.length < 8) return { score: 1, label: 'Too short', hint: 'Use at least 8 characters.' };
    if (bits < 40) return { score: 1, label: 'Weak', hint: 'Easy to guess. Add more words or characters.' };
    if (bits < 60) return { score: 2, label: 'Fair', hint: 'A few more characters make a big difference.' };
    if (bits < 80) return { score: 3, label: 'Good', hint: '' };
    return { score: 4, label: 'Strong', hint: '' };
  }

  const st = $derived(strength(password));
  const mismatch = $derived(!!repeat && repeat !== password);
  const canCreate = $derived(password.length >= 8 && password === repeat && !creating);

  async function create(e: Event) {
    e.preventDefault();
    if (!canCreate) {
      createError = password.length < 8 ? 'The master password needs at least 8 characters.' : password !== repeat ? "The two passwords don't match." : null;
      return;
    }
    creating = true;
    createError = null;
    try {
      await api.vaultCreate(password);
      // made right away, while the password is at hand; shown once on the next step
      try {
        recoveryKey = await api.vaultRecoveryCreate(password);
      } catch (err) {
        store.error('Could not make a recovery key', err);
      }
      password = '';
      repeat = '';
      await store.afterUnlock();
      step = recoveryKey ? 1 : 2;
    } catch (err) {
      createError = errorMessage(err);
    } finally {
      creating = false;
    }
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
      <form id="wel-create" class="card" onsubmit={create}>
        <div class="hd"><Icon name="lock" class="acc" />Create your vault</div>
        <div class="bd">
          <p>Your hosts, keys, passwords and command history are kept in an encrypted vault on this computer, locked with a master password.</p>
          <div class="field">
            <label for="wel-pw">Master password</label>
            <input id="wel-pw" bind:this={pwEl} class="input" type="password" autocomplete="new-password" bind:value={password} disabled={creating} />
            <div class="meter" aria-hidden="true">
              {#each [1, 2, 3, 4] as n (n)}<i class:on={st.score >= n} class="s{st.score}"></i>{/each}
            </div>
            <span class="hint" aria-live="polite">{#if st.label}<b class="sl s{st.score}">{st.label}</b>{st.hint ? ` · ${st.hint}` : ''}{:else}At least 8 characters. A few random words are easy to remember and hard to guess.{/if}</span>
          </div>
          <div class="field">
            <label for="wel-pw2">Repeat it</label>
            <input id="wel-pw2" class="input" type="password" autocomplete="new-password" bind:value={repeat} disabled={creating} aria-invalid={mismatch} />
            {#if mismatch}<span class="err">The passwords don't match.</span>{/if}
          </div>
          <div class="banner">
            <Icon name="shield" class="acc" />
            <span>Argon2id + XChaCha20-Poly1305. There is no account and no copy anywhere else. Next you get a <b>recovery key</b>, the only other way in if you forget this password.</span>
          </div>
          {#if createError}<div class="banner err"><Icon name="alert" />{createError}</div>{/if}
        </div>
      </form>
      <div class="acts">
        <button class="btn pri" type="submit" form="wel-create" disabled={!canCreate}>{#if creating}<span class="spinner"></span>{:else}<Icon name="lock" size={15} />{/if}Create vault</button>
      </div>
    {:else if step === 1 && recoveryKey}
      <div class="card">
        <div class="hd"><Icon name="key" class="acc" />Save your recovery key</div>
        <div class="bd">
          <p>If you ever forget the master password, this key opens the vault and lets you set a new one. <b>It is shown only now</b>, and anyone who has it can open the vault, so keep it as safe as the password: in a password manager, or on paper.</p>
          <RecoveryKeyView value={recoveryKey} bind:saved={recoverySaved} />
        </div>
      </div>
      <div class="acts">
        <button class="btn pri" disabled={!recoverySaved} onclick={() => { recoveryKey = null; step = 2; }}>Continue<Icon name="right" size={14} /></button>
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
  .meter { display: grid; grid-template-columns: repeat(4, 1fr); gap: 4px; margin-top: 2px; }
  .meter i { height: 4px; border-radius: 4px; background: var(--line); transition: background-color var(--t-base) var(--ease-out); }
  .meter i.on.s1 { background: var(--danger); }
  .meter i.on.s2 { background: var(--warn); }
  .meter i.on.s3 { background: var(--ok); }
  .meter i.on.s4 { background: var(--ok); }
  .sl.s1 { color: var(--danger); }
  .sl.s2 { color: var(--warn); }
  .sl.s3, .sl.s4 { color: var(--ok); }
  .acts { display: flex; justify-content: flex-end; gap: 8px; flex: none; }
  .done { font-size: 12.5px; }
  @media (max-width: 860px) {
    .wel { grid-template-columns: 1fr; padding: 28px 22px; gap: 20px; }
    .hero { justify-content: flex-start; }
  }
</style>
