<script lang="ts">
  // Vault, connection, terminal and privacy settings. Risky options are off by default.
  import Icon from '../../components/Icon.svelte';
  import { api, errorKind } from '../../lib/api';
  import { store } from '../../lib/state.svelte';
  import { SecureFlow } from '../../lib/secureFlow.svelte';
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

  // ------------------------------------------------------------ master password & recovery key
  // Typed and shown in the secure prompt window (it asks for the current password first):
  // these only open it and report how it went.

  const flow = new SecureFlow<'password' | 'recovery'>(['change', 'confirm', 'secret']);
  const pending = $derived(flow.active);
  const rkAt = $derived(store.app?.recoveryKeyCreatedAt ?? null);
  /** Starts the conversation in progress again, if its window was lost. */
  let restart: (() => void) | null = null;

  function showWindow() {
    void flow.show(() => restart?.());
  }

  /** Runs one prompt-window conversation; closing the window is not an error. */
  function inWindow(what: 'password' | 'recovery', failTitle: string, run: () => Promise<void>) {
    if (flow.active) return showWindow();
    restart = () => void flow.run(what, run, (err) => errorKind(err) !== 'cancelled' && store.error(failTitle, err));
    restart();
  }

  const changePw = () =>
    inWindow('password', 'Could not change the master password', async () => {
      await api.vaultChangePassword();
      store.toast('success', 'Master password changed', 'Use the new password next time you unlock.');
    });

  // A new key takes effect only once the user confirms saving it: closing its window
  // before that changes nothing.
  const makeRecoveryKey = () =>
    inWindow('recovery', 'Could not make a recovery key', async () => {
      const replacing = !!rkAt;
      const saved = await api.vaultRecoveryCreate();
      await store.refreshApp();
      if (saved) store.toast('success', replacing ? 'New recovery key saved' : 'Recovery key saved', replacing ? 'The old one no longer works.' : undefined);
      else store.toast('info', 'No new recovery key', replacing ? 'Its window closed before you confirmed saving it, so nothing changed: your current key still works.' : 'Its window closed before you confirmed saving it, so it was not kept.');
    });

  const removeRecoveryKey = () =>
    inWindow('recovery', 'Could not remove the recovery key', async () => {
      await api.vaultRecoveryRemove();
      await store.refreshApp();
      store.toast('success', 'Recovery key removed', 'Only your master password opens this vault now.');
    });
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
        <div class="t"><b>Lock when the computer sleeps</b><small>Before it suspends or hibernates</small></div>
        <button class="toggle" class:on={sec.lockOnSleep} role="switch" aria-checked={sec.lockOnSleep} aria-label="Lock when the computer sleeps" onclick={() => setSec('lockOnSleep', !sec.lockOnSleep)}></button>
      </div>
      <div class="opt">
        <div class="t"><b>Lock when the screen locks</b><small>When you lock your desktop session</small></div>
        <button class="toggle" class:on={sec.lockOnScreenLock} role="switch" aria-checked={sec.lockOnScreenLock} aria-label="Lock when the screen locks" onclick={() => setSec('lockOnScreenLock', !sec.lockOnScreenLock)}></button>
      </div>
      <div class="opt">
        <div class="t"><b>Master password</b><small>{pending === 'password' ? 'Answer in the Watermelon window' : "Argon2id + XChaCha20-Poly1305 · can't be recovered if lost"}</small></div>
        {#if pending === 'password'}
          <button class="btn sm" onclick={showWindow}><span class="pulse"></span>Show window</button>
        {:else}
          <button class="btn sm" onclick={changePw} disabled={!!pending}>Change…</button>
        {/if}
      </div>
      <div class="opt">
        <div class="t">
          <b>Recovery key</b>
          <small>{pending === 'recovery' ? 'Answer in the Watermelon window' : rkAt ? `Made on ${new Date(rkAt).toLocaleDateString()} · opens the vault if you forget the password` : 'None · a forgotten password means starting over'}</small>
        </div>
        {#if pending === 'recovery'}
          <button class="btn sm" onclick={showWindow}><span class="pulse"></span>Show window</button>
        {:else if rkAt}
          <button class="btn sm" onclick={makeRecoveryKey} disabled={!!pending}>Replace…</button>
          <button class="btn sm ghost" onclick={removeRecoveryKey} disabled={!!pending} aria-label="Remove the recovery key" title="Remove the recovery key"><Icon name="trash" size={13} /></button>
        {:else}
          <button class="btn sm pri" onclick={makeRecoveryKey} disabled={!!pending}><Icon name="key" size={13} />Create…</button>
        {/if}
      </div>
      {#if rkAt && store.app?.recoveryLegacy && pending !== 'recovery'}
        <div class="warnrow"><div class="banner"><Icon name="key" class="acc" /><span>Your recovery key was made by an older version. Make a new one to finish securing your vault.</span><button class="btn sm" onclick={makeRecoveryKey} disabled={!!pending}>Make a new key…</button></div></div>
      {/if}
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
        <div class="t"><b>Warn before multi-line paste</b><small>Always on for production hosts, and when the shell would run each line at once</small></div>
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

<style>
  .cols { display: flex; gap: 14px; align-items: flex-start; flex-wrap: wrap; }
  .cols > .col { flex: 1 1 360px; }
  .warnrow { padding: 0 14px 10px; }
</style>
