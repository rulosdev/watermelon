<script lang="ts">
  // Settings: left nav + pages. Every change saves right away through store.patchSettings.
  import Icon from '../components/Icon.svelte';
  import Logo from '../components/Logo.svelte';
  import { api } from '../lib/api';
  import { store } from '../lib/state.svelte';
  import { rise } from '../lib/motion';
  import ProfilesPanel from '../components/ProfilesPanel.svelte';
  import { tick } from 'svelte';
  import type * as T from '../lib/types';
  import SettingsAppearance from './parts/SettingsAppearance.svelte';
  import SettingsData from './parts/SettingsData.svelte';
  import SettingsKeyboard from './parts/SettingsKeyboard.svelte';
  import SettingsSecurity from './parts/SettingsSecurity.svelte';
  import SettingsTerminal from './parts/SettingsTerminal.svelte';

  type PageId = 'general' | 'appearance' | 'terminal' | 'keyboard' | 'security' | 'transfers' | 'notifications' | 'data' | 'about';
  const PAGES: { id: PageId; label: string; icon: string; sub: string; keywords: string }[] = [
    { id: 'general', label: 'General', icon: 'gear', sub: 'This device and language', keywords: 'device name language sidebar profile profiles vault work personal switch' },
    { id: 'appearance', label: 'Appearance', icon: 'palette', sub: 'Accent color and light or dark', keywords: 'theme accent color red dark light system motion animation reduce' },
    { id: 'terminal', label: 'Terminal', icon: 'term', sub: 'Font, cursor and highlight rules', keywords: 'font size line height cursor blink scrollback copy select bell renderer webgl ligatures highlight regex' },
    { id: 'keyboard', label: 'Keyboard', icon: 'keyboard', sub: 'Every shortcut can be changed', keywords: 'shortcuts keybindings keys hotkeys' },
    { id: 'security', label: 'Security & privacy', icon: 'shield', sub: 'Safe defaults; risky options are off', keywords: 'lock vault master password recovery key forgot host key legacy agent forwarding paste clipboard osc 52 links telemetry crash updates post-quantum' },
    { id: 'transfers', label: 'Transfers', icon: 'swap', sub: 'Parallel files, checksums and limits', keywords: 'sftp parallel checksum conflict overwrite bandwidth limit awake exclude' },
    { id: 'notifications', label: 'Notifications', icon: 'bell', sub: 'What tells you when you are elsewhere', keywords: 'notify alerts transfer disconnect agent command' },
    { id: 'data', label: 'Data', icon: 'archive', sub: 'Export, import and backups', keywords: 'export import backup restore folder json csv' },
    { id: 'about', label: 'About', icon: 'info', sub: 'Version, license and privacy', keywords: 'version license privacy' },
  ];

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
      store.toast('success', 'Device renamed', n);
    } catch (e) {
      store.error('Device not renamed', e);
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

  const NOTIFS: { k: keyof T.NotificationSettings; label: string; sub: string }[] = [
    { k: 'transferDone', label: 'A transfer finishes', sub: 'Toast in the app, plus an OS notification when Watermelon is in the background' },
    { k: 'disconnect', label: 'A connection drops', sub: 'Only while Watermelon is in the background' },
    { k: 'agentInput', label: 'An AI agent needs input', sub: 'Claude Code, Codex, Gemini CLI and similar tools' },
    { k: 'agentDone', label: 'An AI agent finishes', sub: '' },
    { k: 'commandDone', label: 'A long command finishes in a background tab', sub: 'Needs shell integration on the host' },
  ];
</script>

<div class="set">
  <nav class="snav" aria-label="Settings sections">
    <div class="search">
      <Icon name="search" size={14} />
      <input bind:value={query} placeholder="Search settings" aria-label="Search settings" onkeydown={navKey} />
    </div>
    {#each navPages as p (p.id)}
      <button class:on={page === p.id} aria-current={page === p.id ? 'page' : undefined} onclick={() => go(p.id)}><Icon name={p.icon} size={15} />{p.label}</button>
    {:else}
      <p class="mut none">Nothing matches.</p>
    {/each}
  </nav>

  <div class="page" bind:this={contentEl}>
    <div class="page-h">
      <h1>{current.label}</h1>
      <span class="sub">{current.sub}</span>
    </div>

    {#if !s}
      <div class="row mut"><span class="spinner"></span>Loading settings…</div>
    {:else if page === 'general'}
      <div class="card narrow">
        <div class="opt">
          <div class="t"><b>Device name</b><small>Shown to your other devices when sync is on</small></div>
          <input class="input" value={s.deviceName} onchange={(e) => renameDevice(e.currentTarget.value)} onkeydown={(e) => e.key === 'Enter' && e.currentTarget.blur()} aria-label="Device name" />
        </div>
        <div class="opt">
          <div class="t"><b>Language</b><small>{s.language === 'es' ? 'La traducción al español está en curso' : 'Spanish translation is in progress'}</small></div>
          <select class="input" value={s.language} onchange={(e) => store.patchSettings((x) => (x.language = e.currentTarget.value as T.Settings['language']))} aria-label="Language">
            <option value="en">English</option>
            <option value="es">Español</option>
          </select>
        </div>
        <div class="opt">
          <div class="t"><b>Compact sidebar</b><small>Icons only</small></div>
          <button class="toggle" class:on={s.sidebarCollapsed} role="switch" aria-checked={s.sidebarCollapsed} aria-label="Compact sidebar" onclick={() => store.patchSettings((x) => (x.sidebarCollapsed = !x.sidebarCollapsed))}></button>
        </div>
        <div class="opt">
          <div class="t"><b>Sync &amp; devices</b><small>{s.sync.enabled ? 'On · end-to-end encrypted' : 'Off · everything stays on this computer'}</small></div>
          <button class="btn sm" onclick={() => store.openSection('sync')}><Icon name="sync" size={13} />Open</button>
        </div>
        <div class="opt">
          <div class="t"><b>Lock now</b><small>Open sessions keep running</small></div>
          <button class="btn sm" onclick={() => store.lock()}><Icon name="lock" size={13} />Lock</button>
        </div>
      </div>
      <div class="card narrow">
        <div class="hd">Profiles<span class="grow"></span><span class="mut">separate vaults, each with its own master password</span></div>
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
          <div class="t"><b>Files at the same time</b><small>Per transfer queue</small></div>
          <select class="input" value={s.transfers.parallelFiles} onchange={(e) => setTr('parallelFiles', Number(e.currentTarget.value))} aria-label="Files at the same time">
            {#each [1, 2, 3, 4, 6, 8, 12, 16] as n (n)}<option value={n}>{n}</option>{/each}
          </select>
        </div>
        <div class="opt">
          <div class="t"><b>Verify with a checksum</b><small>Compares SHA-256 on both sides after each file; slower on big files</small></div>
          <button class="toggle" class:on={s.transfers.verifyChecksum} role="switch" aria-checked={s.transfers.verifyChecksum} aria-label="Verify with a checksum" onclick={() => setTr('verifyChecksum', !s.transfers.verifyChecksum)}></button>
        </div>
        <div class="opt">
          <div class="t"><b>When a file already exists</b></div>
          <select class="input" value={s.transfers.conflictDefault} onchange={(e) => setTr('conflictDefault', e.currentTarget.value as T.TransferSettings['conflictDefault'])} aria-label="When a file already exists">
            <option value="ask">Ask</option>
            <option value="overwrite">Replace</option>
            <option value="newer">Replace if newer</option>
            <option value="rename">Keep both</option>
            <option value="skip">Skip</option>
          </select>
        </div>
        <div class="opt">
          <div class="t"><b>Bandwidth limit</b><small>KiB/s for all transfers together; 0 means unlimited</small></div>
          <input class="input mono num" type="number" min="0" step="64" value={s.transfers.bandwidthLimitKbps} onchange={(e) => setTr('bandwidthLimitKbps', numIn(e, 0, 10_000_000))} aria-label="Bandwidth limit in KiB/s" />
        </div>
        <div class="opt">
          <div class="t"><b>Keep the computer awake</b><small>While transfers run</small></div>
          <button class="toggle" class:on={s.transfers.keepAwake} role="switch" aria-checked={s.transfers.keepAwake} aria-label="Keep the computer awake" onclick={() => setTr('keepAwake', !s.transfers.keepAwake)}></button>
        </div>
        <div class="opt ex">
          <div class="t"><b>Skip these in folder transfers</b><small>One name or glob per line, like .git, node_modules or *.tmp</small></div>
          <textarea
            class="input mono"
            rows="4"
            value={s.transfers.exclude.join('\n')}
            onchange={(e) => setTr('exclude', [...new Set(e.currentTarget.value.split('\n').map((x) => x.trim()).filter(Boolean))])}
            aria-label="Excluded names"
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
          <div class="row"><Logo size={44} /><div><h2>Watermelon</h2><span class="mut">Fast, private SSH and SFTP</span></div></div>
          <div class="kv">
            <span>Version</span><b class="selectable">{store.app?.version ?? '—'}</b>
            <span>Platform</span><b>{store.app?.platform ?? '—'}</b>
            <span>License</span><b>MIT, open source</b>
          </div>
          <div class="banner ok">
            <Icon name="shield" />
            <span>No account and no telemetry. Your hosts, keys and passwords stay in an encrypted vault on this computer. Nothing leaves it unless you turn on sync, which is end-to-end encrypted, or the update check, which sends only the version and platform.</span>
          </div>
        </div>
      </div>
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
</style>
