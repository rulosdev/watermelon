<script lang="ts">
  // Settings: left nav + pages. Every change saves right away through store.patchSettings.
  import Icon from '../components/Icon.svelte';
  import Logo from '../components/Logo.svelte';
  import { api } from '../lib/api';
  import { i18n, LOCALE_NAMES, t } from '../lib/i18n.svelte';
  import { fmtAgo, store } from '../lib/state.svelte';
  import { checkForUpdates, openReleasePage, restartToUpdate } from '../lib/updates';
  import { rise } from '../lib/motion';
  import ProfilesPanel from '../components/ProfilesPanel.svelte';
  import { tick } from 'svelte';
  import type * as T from '../lib/types';
  import SettingsAppearance from './parts/SettingsAppearance.svelte';
  import SettingsData from './parts/SettingsData.svelte';
  import SettingsKeyboard from './parts/SettingsKeyboard.svelte';
  import SettingsSecurity from './parts/SettingsSecurity.svelte';
  import SettingsTerminal from './parts/SettingsTerminal.svelte';
  import { SETTINGS_PAGES, type SettingsPageId } from './parts/SettingsPages';

  type PageId = SettingsPageId;
  const PAGES = SETTINGS_PAGES;

  let page = $state<PageId>('general');
  let query = $state('');
  let contentEl: HTMLDivElement | undefined = $state();

  const s = $derived(store.settings);
  const current = $derived(PAGES.find((p) => p.id === page)!);
  const navPages = $derived.by(() => {
    const q = query.trim().toLowerCase();
    if (!q) return PAGES;
    return PAGES.filter((p) => `${p.label} ${p.sub} ${p.keywords}`.toLowerCase().includes(q));
  });

  // the app opens this section with { path: 'keyboard' } for the shortcuts cheat sheet
  $effect(() => {
    const tab = store.tabs.find((t) => t.kind === 'section' && t.section === 'settings');
    const want = tab?.path;
    if (tab && want && PAGES.some((p) => p.id === want)) {
      go(want as PageId);
      tab.path = null;
    }
  });

  function go(id: PageId) {
    if (id === page) return;
    page = id;
    contentEl?.scrollTo({ top: 0 });
    // the new page's content settles in, header first
    tick().then(() => contentEl && rise(contentEl.children, { stagger: 25 }));
  }

  function navKey(e: KeyboardEvent) {
    if (e.key === 'Enter' && navPages.length) go(navPages[0].id);
    if (e.key === 'Escape') query = '';
  }

  // ------------------------------------------------------------ general

  async function renameDevice(name: string) {
    const n = name.trim();
    if (!n || n === s?.deviceName) return;
    try {
      await api.deviceRename(n);
      await store.patchSettings((x) => (x.deviceName = n));
      store.toast('success', t('settings.general.deviceRenamed'), n);
    } catch (e) {
      store.error(t('settings.general.deviceNotRenamed'), e);
    }
  }

  // ------------------------------------------------------------ transfers & notifications

  function setTr<K extends keyof T.TransferSettings>(k: K, v: T.TransferSettings[K]) {
    store.patchSettings((x) => (x.transfers[k] = v));
  }

  function setNotif(k: keyof T.NotificationSettings) {
    store.patchSettings((x) => (x.notifications[k] = !x.notifications[k]));
  }

  function numIn(e: Event, min: number, max: number): number {
    const el = e.currentTarget as HTMLInputElement;
    const v = Math.round(Number(el.value));
    const n = Number.isFinite(v) ? Math.min(max, Math.max(min, v)) : min;
    el.value = String(n);
    return n;
  }

  // ------------------------------------------------------------ about

  const upd = $derived(store.update);

  function updateLine(u: T.UpdateStatus): string {
    const version = u.version ?? '';
    switch (u.state) {
      case 'checking': return t('settings.about.checking');
      case 'current': return t('settings.about.upToDate', { ago: fmtAgo(u.checkedAt) });
      case 'downloading': return t('settings.about.downloading', { version });
      case 'ready': return t('settings.about.ready', { version });
      case 'available': return t('settings.about.available', { version });
      case 'failed': return t('settings.about.failed', { error: u.error ?? '' });
      default: return t('settings.about.notChecked');
    }
  }

  // label and sub are getters, so they follow the UI language
  const NOTIFS: { k: keyof T.NotificationSettings; label: string; sub: string }[] = [
    { k: 'transferDone', get label() { return t('settings.notifications.transferDone.label'); }, get sub() { return t('settings.notifications.transferDone.sub'); } },
    { k: 'disconnect', get label() { return t('settings.notifications.disconnect.label'); }, get sub() { return t('settings.notifications.disconnect.sub'); } },
    { k: 'agentInput', get label() { return t('settings.notifications.agentInput.label'); }, get sub() { return t('settings.notifications.agentInput.sub'); } },
    { k: 'agentDone', get label() { return t('settings.notifications.agentDone.label'); }, sub: '' },
    { k: 'commandDone', get label() { return t('settings.notifications.commandDone.label'); }, get sub() { return t('settings.notifications.commandDone.sub'); } },
  ];
</script>

<div class="set">
  <nav class="snav" aria-label={t('settings.nav.label')}>
    <div class="search">
      <Icon name="search" size={14} />
      <input bind:value={query} placeholder={t('settings.nav.search')} aria-label={t('settings.nav.search')} onkeydown={navKey} />
    </div>
    {#each navPages as p (p.id)}
      <button class:on={page === p.id} aria-current={page === p.id ? 'page' : undefined} onclick={() => go(p.id)}><Icon name={p.icon} size={15} />{p.label}</button>
    {:else}
      <p class="mut none">{t('common.state.nothingMatches')}</p>
    {/each}
  </nav>

  <div class="page" bind:this={contentEl}>
    <div class="page-h">
      <h1>{current.label}</h1>
      <span class="sub">{current.sub}</span>
    </div>

    {#if !s}
      <div class="row mut"><span class="spinner"></span>{t('settings.loading')}</div>
    {:else if page === 'general'}
      <div class="card narrow">
        <div class="opt">
          <div class="t"><b>{t('settings.general.deviceName')}</b><small>{t('settings.general.deviceNameHint')}</small></div>
          <input class="input" value={s.deviceName} onchange={(e) => renameDevice(e.currentTarget.value)} onkeydown={(e) => e.key === 'Enter' && e.currentTarget.blur()} aria-label={t('settings.general.deviceName')} />
        </div>
        <div class="opt">
          <div class="t"><b>{t('settings.general.language')}</b><small>{t('settings.general.languageHint')}</small></div>
          <select class="input" value={s.language} onchange={(e) => {
              const language = e.currentTarget.value as T.Settings['language'];
              store.patchSettings((x) => (x.language = language));
            }} aria-label={t('settings.general.language')}>
            <option value="system">{t('settings.general.languageSystem', { name: LOCALE_NAMES[i18n.system] })}</option>
            <option value="en">{LOCALE_NAMES.en}</option>
            <option value="es">{LOCALE_NAMES.es}</option>
          </select>
        </div>
        <div class="opt">
          <div class="t"><b>{t('settings.general.compactSidebar')}</b><small>{t('settings.general.compactSidebarHint')}</small></div>
          <button class="toggle" class:on={s.sidebarCollapsed} role="switch" aria-checked={s.sidebarCollapsed} aria-label={t('settings.general.compactSidebar')} onclick={() => store.patchSettings((x) => (x.sidebarCollapsed = !x.sidebarCollapsed))}></button>
        </div>
        <div class="opt">
          <div class="t"><b>{t('settings.general.sync')}</b><small>{s.sync.enabled ? t('settings.general.syncOn') : t('settings.general.syncOff')}</small></div>
          <button class="btn sm" onclick={() => store.openSection('sync')}><Icon name="sync" size={13} />{t('common.actions.open')}</button>
        </div>
        <div class="opt">
          <div class="t"><b>{t('settings.general.lockNow')}</b><small>{t('settings.general.lockNowHint')}</small></div>
          <button class="btn sm" onclick={() => store.lock()}><Icon name="lock" size={13} />{t('settings.general.lock')}</button>
        </div>
      </div>
      <div class="card narrow">
        <div class="hd">{t('settings.general.profiles')}<span class="grow"></span><span class="mut">{t('settings.general.profilesHint')}</span></div>
        <ProfilesPanel />
      </div>
    {:else if page === 'appearance'}
      <div class="card narrow"><div class="bd"><SettingsAppearance /></div></div>
    {:else if page === 'terminal'}
      <div class="col narrow"><SettingsTerminal /></div>
    {:else if page === 'keyboard'}
      <div class="col narrow"><SettingsKeyboard /></div>
    {:else if page === 'security'}
      <SettingsSecurity />
    {:else if page === 'transfers'}
      <div class="card narrow">
        <div class="opt">
          <div class="t"><b>{t('settings.transfers.parallelFiles')}</b><small>{t('settings.transfers.parallelFilesHint')}</small></div>
          <select class="input" value={s.transfers.parallelFiles} onchange={(e) => setTr('parallelFiles', Number(e.currentTarget.value))} aria-label={t('settings.transfers.parallelFiles')}>
            {#each [1, 2, 3, 4, 6, 8, 12, 16] as n (n)}<option value={n}>{n}</option>{/each}
          </select>
        </div>
        <div class="opt">
          <div class="t"><b>{t('settings.transfers.verify')}</b><small>{t('settings.transfers.verifyHint')}</small></div>
          <button class="toggle" class:on={s.transfers.verifyChecksum} role="switch" aria-checked={s.transfers.verifyChecksum} aria-label={t('settings.transfers.verify')} onclick={() => setTr('verifyChecksum', !s.transfers.verifyChecksum)}></button>
        </div>
        <div class="opt">
          <div class="t"><b>{t('settings.transfers.conflict')}</b></div>
          <select class="input" value={s.transfers.conflictDefault} onchange={(e) => setTr('conflictDefault', e.currentTarget.value as T.TransferSettings['conflictDefault'])} aria-label={t('settings.transfers.conflict')}>
            <option value="ask">{t('settings.transfers.conflictAsk')}</option>
            <option value="overwrite">{t('common.actions.replace')}</option>
            <option value="newer">{t('settings.transfers.conflictNewer')}</option>
            <option value="rename">{t('settings.transfers.conflictRename')}</option>
            <option value="skip">{t('common.actions.skip')}</option>
          </select>
        </div>
        <div class="opt">
          <div class="t"><b>{t('settings.transfers.bandwidth')}</b><small>{t('settings.transfers.bandwidthHint')}</small></div>
          <input class="input mono num" type="number" min="0" step="64" value={s.transfers.bandwidthLimitKbps} onchange={(e) => setTr('bandwidthLimitKbps', numIn(e, 0, 10_000_000))} aria-label={t('settings.transfers.bandwidthLabel')} />
        </div>
        <div class="opt">
          <div class="t"><b>{t('settings.transfers.keepAwake')}</b><small>{t('settings.transfers.keepAwakeHint')}</small></div>
          <button class="toggle" class:on={s.transfers.keepAwake} role="switch" aria-checked={s.transfers.keepAwake} aria-label={t('settings.transfers.keepAwake')} onclick={() => setTr('keepAwake', !s.transfers.keepAwake)}></button>
        </div>
        <div class="opt">
          <div class="t"><b>{t('settings.transfers.keepExec')}</b><small>{t('settings.transfers.keepExecHint')}</small></div>
          <button class="toggle" class:on={s.transfers.keepExec} role="switch" aria-checked={s.transfers.keepExec} aria-label={t('settings.transfers.keepExec')} onclick={() => setTr('keepExec', !s.transfers.keepExec)}></button>
        </div>
        <div class="opt ex">
          <div class="t"><b>{t('settings.transfers.exclude')}</b><small>{t('settings.transfers.excludeHint')}</small></div>
          <textarea
            class="input mono"
            rows="4"
            value={s.transfers.exclude.join('\n')}
            onchange={(e) => setTr('exclude', [...new Set(e.currentTarget.value.split('\n').map((x) => x.trim()).filter(Boolean))])}
            aria-label={t('settings.transfers.excludeLabel')}
          ></textarea>
        </div>
      </div>
    {:else if page === 'notifications'}
      <div class="card narrow">
        {#each NOTIFS as n (n.k)}
          <div class="opt">
            <div class="t"><b>{n.label}</b>{#if n.sub}<small>{n.sub}</small>{/if}</div>
            <button class="toggle" class:on={s.notifications[n.k]} role="switch" aria-checked={s.notifications[n.k]} aria-label={n.label} onclick={() => setNotif(n.k)}></button>
          </div>
        {/each}
      </div>
    {:else if page === 'data'}
      <div class="col narrow"><SettingsData /></div>
    {:else if page === 'about'}
      <div class="card narrow">
        <div class="bd about">
          <div class="row"><Logo size={44} /><div><h2>{t('common.appName')}</h2><span class="mut">{t('settings.about.tagline')}</span></div></div>
          <div class="kv">
            <span>{t('settings.about.version')}</span><b class="selectable">{store.app?.version ?? '—'}</b>
            <span>{t('settings.about.platform')}</span><b>{store.app?.platform ?? '—'}</b>
            <span>{t('settings.about.license')}</span><b>{t('settings.about.licenseValue')}</b>
          </div>
          <div class="banner ok">
            <Icon name="shield" />
            <span>{t('settings.about.privacy')}</span>
          </div>
        </div>
      </div>
      <!-- development builds don't update themselves: no card -->
      {#if upd && upd.state !== 'off'}
        <div class="card narrow">
          <div class="hd">{t('settings.about.updates')}</div>
          <div class="opt">
            <div class="t" aria-live="polite">
              <b>{updateLine(upd)}</b>
              {#if upd.notes && (upd.state === 'ready' || upd.state === 'available')}<small class="notes selectable" title={t('settings.about.whatsNew')}>{upd.notes}</small>{/if}
            </div>
            {#if upd.state === 'ready'}
              <button class="btn sm pri" onclick={() => restartToUpdate()}><Icon name="refresh" size={13} />{t('settings.about.restart')}</button>
            {:else if upd.state === 'available' && upd.url}
              <button class="btn sm" onclick={() => openReleasePage(upd.url!)}><Icon name="external" size={13} />{t('settings.about.openPage')}</button>
            {:else}
              <button class="btn sm" disabled={upd.state === 'checking' || upd.state === 'downloading'} onclick={() => checkForUpdates()}>
                {#if upd.state === 'checking' || upd.state === 'downloading'}<span class="spinner"></span>{:else}<Icon name="refresh" size={13} />{/if}{t('settings.about.checkNow')}
              </button>
            {/if}
          </div>
        </div>
      {/if}
    {/if}
  </div>
</div>

<style>
  .set { flex: 1; display: flex; min-height: 0; }
  .snav { width: 210px; flex: none; border-right: 1px solid var(--line); padding: 14px 10px; display: flex; flex-direction: column; gap: 2px; background: var(--card); overflow: auto; }
  .snav button { display: flex; align-items: center; gap: 9px; padding: 7px 10px; border-radius: var(--rad-s); font-size: 12.5px; color: var(--muted); white-space: nowrap; background: none; border: none; cursor: pointer; text-align: left; }
  .snav button:hover { color: var(--fg); background: color-mix(in srgb, var(--fg) 4%, transparent); }
  .snav button.on { background: var(--soft); color: var(--fg); font-weight: 600; }
  .snav button.on :global(svg) { color: var(--accent); }
  .snav .none { padding: 6px 10px; font-size: 12px; }
  .search { display: flex; align-items: center; gap: 7px; height: 30px; padding: 0 9px; margin-bottom: 8px; border-radius: var(--rad-s); background: var(--inp); border: 1px solid var(--line); color: var(--muted); flex: none; }
  .search:focus-within { border-color: var(--accent); box-shadow: 0 0 0 3px var(--soft); }
  .search input { flex: 1; min-width: 0; border: none; background: none; outline: none; font-size: 12.5px; color: var(--fg); user-select: text; -webkit-user-select: text; }
  .narrow { max-width: 820px; width: 100%; flex: none; }
  .opt .input.num { width: 120px; }
  .opt.ex { align-items: flex-start; }
  .opt.ex textarea { width: 260px; min-height: 80px; }
  .about { gap: 16px; }
  .about h2 { font-size: 18px; letter-spacing: -0.015em; }
  .about .row { gap: 14px; }
  .notes { white-space: pre-line; max-height: 7.5em; overflow: auto; }
</style>
