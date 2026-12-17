<script lang="ts">
  // Vault, connection, terminal and privacy settings. Risky options are off by default.
  import Icon from '../../components/Icon.svelte';
  import { api, errorKind } from '../../lib/api';
  import { fmtDay, t } from '../../lib/i18n.svelte';
  import { store } from '../../lib/state.svelte';
  import { SecureFlow } from '../../lib/secureFlow.svelte';
  import { checkForUpdates } from '../../lib/updates';
  import type * as T from '../../lib/types';

  const sec = $derived(store.settings!.security);

  function setSec<K extends keyof T.SecuritySettings>(k: K, v: T.SecuritySettings[K]) {
    store.patchSettings((s) => (s.security[k] = v));
  }

  function toggleUpdates() {
    const on = !sec.checkUpdates;
    setSec('checkUpdates', on);
    // switched on: the first check now, not at the next background round
    if (on && (store.update?.state === 'idle' || store.update?.state === 'failed')) void checkForUpdates();
  }

  const LOCK = [1, 5, 10, 15, 30, 60, 240, 0] as const;
  const CLEAR = [10, 30, 60, 120, 0] as const;

  /** "5 minutes", "1 hour", "Never" for the lock delay (in minutes). */
  function lockLabel(m: number): string {
    if (!m) return t('common.state.never');
    return m % 60 === 0 ? t('settings.security.hours', { count: m / 60 }) : t('settings.security.minutes', { count: m });
  }

  /** "30 seconds", "2 minutes", "Never" for the clipboard delay (in seconds). */
  function clearLabel(s: number): string {
    if (!s) return t('common.state.never');
    return s % 60 === 0 ? t('settings.security.minutes', { count: s / 60 }) : t('settings.security.seconds', { count: s });
  }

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
    inWindow('password', t('settings.security.passwordFailed'), async () => {
      await api.vaultChangePassword();
      store.toast('success', t('settings.security.passwordChanged'), t('settings.security.passwordChangedDetail'));
    });

  // A new key takes effect only once the user confirms saving it: closing its window
  // before that changes nothing.
  const makeRecoveryKey = () =>
    inWindow('recovery', t('settings.security.recoveryFailed'), async () => {
      const replacing = !!rkAt;
      const saved = await api.vaultRecoveryCreate();
      await store.refreshApp();
      if (saved) store.toast('success', replacing ? t('settings.security.recoveryReplaced') : t('settings.security.recoverySaved'), replacing ? t('settings.security.recoveryReplacedDetail') : undefined);
      else store.toast('info', t('settings.security.recoveryNotKept'), replacing ? t('settings.security.recoveryNotKeptReplacing') : t('settings.security.recoveryNotKeptNew'));
    });

  const removeRecoveryKey = () =>
    inWindow('recovery', t('settings.security.recoveryRemoveFailed'), async () => {
      await api.vaultRecoveryRemove();
      await store.refreshApp();
      store.toast('success', t('settings.security.recoveryRemoved'), t('settings.security.recoveryRemovedDetail'));
    });
</script>

<div class="cols">
  <div class="col">
    <div class="card">
      <div class="hd">{t('settings.security.vault')}</div>
      <div class="opt">
        <div class="t"><b>{t('settings.security.lockIdle')}</b><small>{t('settings.security.lockIdleHint')}</small></div>
        <select class="input" value={sec.autoLockMinutes} onchange={(e) => setSec('autoLockMinutes', Number(e.currentTarget.value))} aria-label={t('settings.security.lockIdle')}>
          {#each LOCK as v (v)}<option value={v}>{lockLabel(v)}</option>{/each}
          {#if !LOCK.some((v) => v === sec.autoLockMinutes)}<option value={sec.autoLockMinutes}>{t('settings.security.minutes', { count: sec.autoLockMinutes })}</option>{/if}
        </select>
      </div>
      <div class="opt">
        <div class="t"><b>{t('settings.security.lockSleep')}</b><small>{t('settings.security.lockSleepHint')}</small></div>
        <button class="toggle" class:on={sec.lockOnSleep} role="switch" aria-checked={sec.lockOnSleep} aria-label={t('settings.security.lockSleep')} onclick={() => setSec('lockOnSleep', !sec.lockOnSleep)}></button>
      </div>
      <div class="opt">
        <div class="t"><b>{t('settings.security.lockScreen')}</b><small>{t('settings.security.lockScreenHint')}</small></div>
        <button class="toggle" class:on={sec.lockOnScreenLock} role="switch" aria-checked={sec.lockOnScreenLock} aria-label={t('settings.security.lockScreen')} onclick={() => setSec('lockOnScreenLock', !sec.lockOnScreenLock)}></button>
      </div>
      <div class="opt">
        <div class="t"><b>{t('settings.security.masterPassword')}</b><small>{pending === 'password' ? t('settings.security.answerInWindow') : t('settings.security.masterPasswordHint')}</small></div>
        {#if pending === 'password'}
          <button class="btn sm" onclick={showWindow}><span class="pulse"></span>{t('settings.security.showWindow')}</button>
        {:else}
          <button class="btn sm" onclick={changePw} disabled={!!pending}>{t('settings.security.change')}</button>
        {/if}
      </div>
      <div class="opt">
        <div class="t">
          <b>{t('settings.security.recoveryKey')}</b>
          <small>{pending === 'recovery' ? t('settings.security.answerInWindow') : rkAt ? t('settings.security.recoveryKeyMade', { date: fmtDay(rkAt) }) : t('settings.security.recoveryKeyNone')}</small>
        </div>
        {#if pending === 'recovery'}
          <button class="btn sm" onclick={showWindow}><span class="pulse"></span>{t('settings.security.showWindow')}</button>
        {:else if rkAt}
          <button class="btn sm" onclick={makeRecoveryKey} disabled={!!pending}>{t('settings.security.replace')}</button>
          <button class="btn sm ghost" onclick={removeRecoveryKey} disabled={!!pending} aria-label={t('settings.security.recoveryRemove')} title={t('settings.security.recoveryRemove')}><Icon name="trash" size={13} /></button>
        {:else}
          <button class="btn sm pri" onclick={makeRecoveryKey} disabled={!!pending}><Icon name="key" size={13} />{t('settings.security.create')}</button>
        {/if}
      </div>
      {#if rkAt && store.app?.recoveryLegacy && pending !== 'recovery'}
        <div class="warnrow"><div class="banner"><Icon name="key" class="acc" /><span>{t('settings.security.recoveryLegacy')}</span><button class="btn sm" onclick={makeRecoveryKey} disabled={!!pending}>{t('settings.security.recoveryMakeNew')}</button></div></div>
      {/if}
      <div class="opt">
        <div class="t"><b>{t('settings.security.clearClipboard')}</b><small>{t('settings.security.clearClipboardHint')}</small></div>
        <select class="input" value={sec.clearClipboardSeconds} onchange={(e) => setSec('clearClipboardSeconds', Number(e.currentTarget.value))} aria-label={t('settings.security.clearClipboardLabel')}>
          {#each CLEAR as v (v)}<option value={v}>{clearLabel(v)}</option>{/each}
          {#if !CLEAR.some((v) => v === sec.clearClipboardSeconds)}<option value={sec.clearClipboardSeconds}>{t('settings.security.seconds', { count: sec.clearClipboardSeconds })}</option>{/if}
        </select>
      </div>
    </div>

    <div class="card">
      <div class="hd">{t('settings.security.connections')}</div>
      <div class="opt">
        <div class="t"><b>{t('settings.security.hostKeyPolicy')}</b><small>{t('settings.security.hostKeyPolicyHint')}</small></div>
        <span class="chip">{t('settings.security.hostKeyStrict')}</span>
      </div>
      <div class="opt">
        <div class="t"><b>{t('settings.security.pqKex')}</b><small>{t('settings.security.pqKexHint')}</small></div>
        <button class="toggle" class:on={sec.pqKexFirst} role="switch" aria-checked={sec.pqKexFirst} aria-label={t('settings.security.pqKex')} onclick={() => setSec('pqKexFirst', !sec.pqKexFirst)}></button>
      </div>
      <div class="opt">
        <div class="t"><b>{t('settings.security.legacy')}</b><small>{t('settings.security.legacyHint')}</small></div>
        <button class="toggle" class:on={sec.legacyAlgorithms} role="switch" aria-checked={sec.legacyAlgorithms} aria-label={t('settings.security.legacy')} onclick={() => setSec('legacyAlgorithms', !sec.legacyAlgorithms)}></button>
      </div>
      {#if sec.legacyAlgorithms}
        <div class="warnrow"><div class="banner warn"><Icon name="alert" /><span>{t('settings.security.legacyWarn')}</span></div></div>
      {/if}
      <div class="opt">
        <div class="t"><b>{t('settings.security.agentForwarding')}</b><small>{t('settings.security.agentForwardingHint')}</small></div>
        <button class="toggle" class:on={sec.agentForwardingDefault} role="switch" aria-checked={sec.agentForwardingDefault} aria-label={t('settings.security.agentForwarding')} onclick={() => setSec('agentForwardingDefault', !sec.agentForwardingDefault)}></button>
      </div>
    </div>
  </div>

  <div class="col">
    <div class="card">
      <div class="hd">{t('settings.security.terminal')}</div>
      <div class="opt">
        <div class="t"><b>{t('settings.security.pasteWarn')}</b><small>{t('settings.security.pasteWarnHint')}</small></div>
        <select class="input" value={sec.pasteWarning} onchange={(e) => setSec('pasteWarning', e.currentTarget.value as T.SecuritySettings['pasteWarning'])} aria-label={t('settings.security.pasteWarn')}>
          <option value="always">{t('settings.security.pasteAlways')}</option>
          <option value="production">{t('settings.security.pasteProduction')}</option>
          <option value="never">{t('common.state.never')}</option>
        </select>
      </div>
      <div class="opt">
        <div class="t"><b>{t('settings.security.clipboardWrite')}</b><small>OSC 52</small></div>
        <select class="input" value={sec.osc52Write} onchange={(e) => setSec('osc52Write', e.currentTarget.value as T.SecuritySettings['osc52Write'])} aria-label={t('settings.security.clipboardWrite')}>
          <option value="ask">{t('settings.security.clipboardWriteAsk')}</option>
          <option value="allow">{t('settings.security.clipboardWriteAllow')}</option>
          <option value="deny">{t('common.state.never')}</option>
        </select>
      </div>
      <div class="opt">
        <div class="t"><b>{t('settings.security.clipboardRead')}</b><small>{t('settings.security.clipboardReadHint')}</small></div>
        <button class="toggle" disabled role="switch" aria-checked="false" aria-label={t('settings.security.clipboardReadLabel')}></button>
      </div>
      <div class="opt">
        <div class="t"><b>{t('settings.security.links')}</b><small>{t('settings.security.linksHint')}</small></div>
        <select class="input" value={sec.linkOpen} onchange={(e) => setSec('linkOpen', e.currentTarget.value as T.SecuritySettings['linkOpen'])} aria-label={t('settings.security.links')}>
          <option value="ask">{t('settings.security.linksAsk')}</option>
          <option value="allow">{t('settings.security.linksAllow')}</option>
        </select>
      </div>
    </div>

    <div class="card">
      <div class="hd">{t('settings.security.privacy')}</div>
      <div class="opt">
        <div class="t"><b>{t('settings.security.telemetry')}</b><small>{t('settings.security.telemetryHint')}</small></div>
        <span class="chip ok">{t('common.state.off')}</span>
      </div>
      <div class="opt">
        <div class="t"><b>{t('settings.security.crashReports')}</b><small>{t('settings.security.crashReportsHint')}</small></div>
        <select class="input" value={sec.crashReports} onchange={(e) => setSec('crashReports', e.currentTarget.value as T.SecuritySettings['crashReports'])} aria-label={t('settings.security.crashReports')}>
          <option value="ask">{t('settings.security.crashAsk')}</option>
          <option value="never">{t('settings.security.crashNever')}</option>
        </select>
      </div>
      <div class="opt">
        <div class="t"><b>{t('settings.security.updates')}</b><small>{t('settings.security.updatesHint')}</small></div>
        <button class="toggle" class:on={sec.checkUpdates} role="switch" aria-checked={sec.checkUpdates} aria-label={t('settings.security.updates')} onclick={toggleUpdates}></button>
      </div>
    </div>
  </div>
</div>

<style>
  .cols { display: flex; gap: 14px; align-items: flex-start; flex-wrap: wrap; }
  .cols > .col { flex: 1 1 360px; }
  .warnrow { padding: 0 14px 10px; }
</style>
