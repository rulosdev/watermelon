<script lang="ts">
  // Vault, connection, terminal and privacy settings. Risky options are off by default.
  import Icon from '../../components/Icon.svelte';
  import Modal from '../../components/Modal.svelte';
  import RecoveryKeyDialog from '../../components/RecoveryKeyDialog.svelte';
  import { api, errorKind, errorMessage } from '../../lib/api';
  import { store } from '../../lib/state.svelte';
  import type * as T from '../../lib/types';

  const sec = $derived(store.settings!.security);

  function setSec<K extends keyof T.SecuritySettings>(k: K, v: T.SecuritySettings[K]) {
    store.patchSettings((s) => (s.security[k] = v));
  }

  const LOCK = [
    [1, '1 minute'],
    [5, '5 minutes'],
    [10, '10 minutes'],
    [15, '15 minutes'],
    [30, '30 minutes'],
    [60, '1 hour'],
    [240, '4 hours'],
    [0, 'Never'],
  ] as const;
  const CLEAR = [
    [10, '10 seconds'],
    [30, '30 seconds'],
    [60, '1 minute'],
    [120, '2 minutes'],
    [0, 'Never'],
  ] as const;

  // ------------------------------------------------------------ master password

  let pwOpen = $state(false);
  let rkMode = $state<'create' | 'replace' | 'remove' | null>(null);
  const rkAt = $derived(store.app?.recoveryKeyCreatedAt ?? null);
  let cur = $state('');
  let next = $state('');
  let again = $state('');
  let pwBusy = $state(false);
  let pwError = $state<string | null>(null);
  let curEl: HTMLInputElement | undefined = $state();

  function openPw() {
    cur = next = again = '';
    pwError = null;
    pwOpen = true;
    setTimeout(() => curEl?.focus(), 40);
  }

  function closePw() {
    cur = next = again = '';
    pwOpen = false;
  }

  const pwProblem = $derived(
    !cur ? 'Enter your current master password.' : next.length < 8 ? 'The new password needs at least 8 characters.' : next !== again ? "The new passwords don't match." : next === cur ? 'The new password is the same as the current one.' : null,
  );

  async function changePw(e: Event) {
    e.preventDefault();
    if (pwProblem || pwBusy) {
      pwError = pwProblem;
      return;
    }
    pwBusy = true;
    pwError = null;
    try {
      await api.vaultChangePassword(cur, next);
      closePw();
      store.toast('success', 'Master password changed', 'Use the new password next time you unlock.');
    } catch (err) {
      pwError = errorKind(err) === 'wrongPassword' ? 'The current password is wrong.' : errorMessage(err);
      cur = '';
      curEl?.focus();
    } finally {
      pwBusy = false;
    }
  }
</script>

<div class="cols">
  <div class="col">
    <div class="card">
      <div class="hd">Vault</div>
      <div class="opt">
        <div class="t"><b>Lock after idle</b><small>Open sessions stay open; keys are wiped from memory</small></div>
        <select class="input" value={sec.autoLockMinutes} onchange={(e) => setSec('autoLockMinutes', Number(e.currentTarget.value))} aria-label="Lock after idle">
          {#each LOCK as [v, l] (v)}<option value={v}>{l}</option>{/each}
          {#if !LOCK.some(([v]) => v === sec.autoLockMinutes)}<option value={sec.autoLockMinutes}>{sec.autoLockMinutes} minutes</option>{/if}
        </select>
      </div>
      <div class="opt">
        <div class="t"><b>Lock when the computer sleeps</b><small>Also when the screen locks</small></div>
        <button class="toggle" class:on={sec.lockOnSleep} role="switch" aria-checked={sec.lockOnSleep} aria-label="Lock when the computer sleeps" onclick={() => setSec('lockOnSleep', !sec.lockOnSleep)}></button>
      </div>
      <div class="opt">
        <div class="t"><b>Master password</b><small>Argon2id + XChaCha20-Poly1305 · can't be recovered if lost</small></div>
        <button class="btn sm" onclick={openPw}>Change…</button>
      </div>
      <div class="opt">
        <div class="t">
          <b>Recovery key</b>
          <small>{rkAt ? `Made on ${new Date(rkAt).toLocaleDateString()} · opens the vault if you forget the password` : 'None · a forgotten password means starting over'}</small>
        </div>
        {#if rkAt}
          <button class="btn sm" onclick={() => (rkMode = 'replace')}>Replace…</button>
          <button class="btn sm ghost" onclick={() => (rkMode = 'remove')} aria-label="Remove the recovery key"><Icon name="trash" size={13} /></button>
        {:else}
          <button class="btn sm pri" onclick={() => (rkMode = 'create')}><Icon name="key" size={13} />Create…</button>
        {/if}
      </div>
      <div class="opt">
        <div class="t"><b>Clear copied passwords</b><small>Removes them from the clipboard after a while</small></div>
        <select class="input" value={sec.clearClipboardSeconds} onchange={(e) => setSec('clearClipboardSeconds', Number(e.currentTarget.value))} aria-label="Clear copied passwords after">
          {#each CLEAR as [v, l] (v)}<option value={v}>{l}</option>{/each}
          {#if !CLEAR.some(([v]) => v === sec.clearClipboardSeconds)}<option value={sec.clearClipboardSeconds}>{sec.clearClipboardSeconds} seconds</option>{/if}
        </select>
      </div>
    </div>

    <div class="card">
      <div class="hd">Connections</div>
      <div class="opt">
        <div class="t"><b>Host key policy</b><small>Block when a saved key changes</small></div>
        <span class="chip">Strict · always</span>
      </div>
      <div class="opt">
        <div class="t"><b>Post-quantum key exchange first</b><small>mlkem768x25519 when the server supports it</small></div>
        <button class="toggle" class:on={sec.pqKexFirst} role="switch" aria-checked={sec.pqKexFirst} aria-label="Post-quantum key exchange first" onclick={() => setSec('pqKexFirst', !sec.pqKexFirst)}></button>
      </div>
      <div class="opt">
        <div class="t"><b>Legacy algorithms</b><small>ssh-rsa (SHA-1) and CBC ciphers for every host. Better: turn it on per host.</small></div>
        <button class="toggle" class:on={sec.legacyAlgorithms} role="switch" aria-checked={sec.legacyAlgorithms} aria-label="Legacy algorithms" onclick={() => setSec('legacyAlgorithms', !sec.legacyAlgorithms)}></button>
      </div>
      {#if sec.legacyAlgorithms}
        <div class="warnrow"><div class="banner warn"><Icon name="alert" /><span>Weak algorithms are allowed on every connection, which makes downgrade attacks possible.</span></div></div>
      {/if}
      <div class="opt">
        <div class="t"><b>Agent forwarding for new hosts</b><small>Off is safer; turn it on per host instead</small></div>
        <button class="toggle" class:on={sec.agentForwardingDefault} role="switch" aria-checked={sec.agentForwardingDefault} aria-label="Agent forwarding for new hosts" onclick={() => setSec('agentForwardingDefault', !sec.agentForwardingDefault)}></button>
      </div>
    </div>
  </div>

  <div class="col">
    <div class="card">
      <div class="hd">Terminal</div>
      <div class="opt">
        <div class="t"><b>Warn before multi-line paste</b><small>Always on for production hosts</small></div>
        <select class="input" value={sec.pasteWarning} onchange={(e) => setSec('pasteWarning', e.currentTarget.value as T.SecuritySettings['pasteWarning'])} aria-label="Warn before multi-line paste">
          <option value="always">Always</option>
          <option value="production">Production hosts only</option>
          <option value="never">Never</option>
        </select>
      </div>
      <div class="opt">
        <div class="t"><b>Programs may write to the clipboard</b><small>OSC 52</small></div>
        <select class="input" value={sec.osc52Write} onchange={(e) => setSec('osc52Write', e.currentTarget.value as T.SecuritySettings['osc52Write'])} aria-label="Programs may write to the clipboard">
          <option value="ask">Ask each host</option>
          <option value="allow">Allow</option>
          <option value="deny">Never</option>
        </select>
      </div>
      <div class="opt">
        <div class="t"><b>Programs may read the clipboard</b><small>Always blocked to protect your data</small></div>
        <button class="toggle" disabled role="switch" aria-checked="false" aria-label="Programs may read the clipboard (always off)"></button>
      </div>
      <div class="opt">
        <div class="t"><b>Open links from programs</b><small>Shows the real address first; only http and https</small></div>
        <select class="input" value={sec.linkOpen} onchange={(e) => setSec('linkOpen', e.currentTarget.value as T.SecuritySettings['linkOpen'])} aria-label="Open links from programs">
          <option value="ask">Ask</option>
          <option value="allow">Open directly</option>
        </select>
      </div>
    </div>

    <div class="card">
      <div class="hd">Privacy</div>
      <div class="opt">
        <div class="t"><b>Telemetry</b><small>Nothing is collected, ever</small></div>
        <span class="chip ok">Off</span>
      </div>
      <div class="opt">
        <div class="t"><b>Crash reports</b><small>Kept on this computer. You see the redacted report before anything is sent.</small></div>
        <select class="input" value={sec.crashReports} onchange={(e) => setSec('crashReports', e.currentTarget.value as T.SecuritySettings['crashReports'])} aria-label="Crash reports">
          <option value="ask">Ask every time</option>
          <option value="never">Never send</option>
        </select>
      </div>
      <div class="opt">
        <div class="t"><b>Check for updates</b><small>Sends only the app version and platform</small></div>
        <button class="toggle" class:on={sec.checkUpdates} role="switch" aria-checked={sec.checkUpdates} aria-label="Check for updates" onclick={() => setSec('checkUpdates', !sec.checkUpdates)}></button>
      </div>
    </div>
  </div>
</div>

{#if pwOpen}
  <Modal title="Change master password" icon="lock" width={460} onclose={pwBusy ? null : closePw}>
    <form id="pwform" class="col" onsubmit={changePw}>
      <div class="field">
        <label for="pw-cur">Current password</label>
        <input id="pw-cur" bind:this={curEl} class="input" type="password" autocomplete="current-password" bind:value={cur} disabled={pwBusy} />
      </div>
      <div class="field">
        <label for="pw-new">New password</label>
        <input id="pw-new" class="input" type="password" autocomplete="new-password" bind:value={next} disabled={pwBusy} />
        <span class="hint">At least 8 characters. A few random words are easy to remember and hard to guess.</span>
      </div>
      <div class="field">
        <label for="pw-again">Repeat the new password</label>
        <input id="pw-again" class="input" type="password" autocomplete="new-password" bind:value={again} disabled={pwBusy} />
        {#if again && next !== again}<span class="err">The passwords don't match.</span>{/if}
      </div>
      {#if pwError}<div class="banner err"><Icon name="alert" />{pwError}</div>{/if}
      <p class="mut">The vault is re-encrypted with the new password. There is no way to recover it if you forget it.</p>
    </form>
    {#snippet footer()}
      <span class="grow"></span>
      <button class="btn" type="button" onclick={closePw} disabled={pwBusy}>Cancel</button>
      <button class="btn pri" type="submit" form="pwform" disabled={pwBusy || !!pwProblem}>{#if pwBusy}<span class="spinner"></span>{/if}Change password</button>
    {/snippet}
  </Modal>
{/if}

{#if rkMode}
  <RecoveryKeyDialog mode={rkMode} onclose={() => (rkMode = null)} />
{/if}

<style>
  .cols { display: flex; gap: 14px; align-items: flex-start; flex-wrap: wrap; }
  .cols > .col { flex: 1 1 360px; }
  .warnrow { padding: 0 14px 10px; }
</style>
