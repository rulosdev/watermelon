<script lang="ts">
  import { onDestroy, onMount } from 'svelte';
  import Logo from './components/Logo.svelte';
  import Icon from './components/Icon.svelte';
  import Sidebar from './components/Sidebar.svelte';
  import TabBar from './components/TabBar.svelte';
  import StatusBar from './components/StatusBar.svelte';
  import CommandPalette from './components/CommandPalette.svelte';
  import Prompts from './components/Prompts.svelte';
  import Overlays from './components/Overlays.svelte';
  import Workspace from './sections/Workspace.svelte';
  import Broadcast from './sections/Broadcast.svelte';
  import LockScreen from './sections/LockScreen.svelte';
  import Welcome from './sections/Welcome.svelte';
  import HostEditor from './sections/HostEditor.svelte';
  import Hosts from './sections/Hosts.svelte';
  import Sftp from './sections/Sftp.svelte';
  // CodeMirror is most of the bundle: loaded the first time a file is opened.
  const loadEditor = () => import('./sections/Editor.svelte');
  import Transfers from './sections/Transfers.svelte';
  import Tunnels from './sections/Tunnels.svelte';
  import Keys from './sections/Keys.svelte';
  import Snippets from './sections/Snippets.svelte';
  import Stats from './sections/Stats.svelte';
  import Agents from './sections/Agents.svelte';
  import Settings from './sections/Settings.svelte';
  import Sync from './sections/Sync.svelte';
  import { store } from './lib/state.svelte';
  import { actionFor, binding, comboFromEvent, pretty, terminalTakes } from './lib/keys';
  import { api, isTauri } from './lib/api';
  import { watchUpdates } from './lib/updates';
  import { fresh } from './lib/motion';
  import { anyModalOpen } from './lib/modalStack';
  import { fmtList, t, tParts } from './lib/i18n.svelte';

  let bootError = $state<string | null>(null);

  onMount(() => {
    // Quitting with unsaved editor changes asks first.
    let unlistenClose: (() => void) | undefined;
    if (isTauri) {
      import('@tauri-apps/api/window').then(async ({ getCurrentWindow }) => {
        const win = getCurrentWindow();
        unlistenClose = await win.onCloseRequested(async (event) => {
          const dirty = store.tabs.filter((t) => store.isDirty(t));
          const running = store.runningIn(store.tabs);
          if (!dirty.length && !running.length) return;
          event.preventDefault();
          const lines = [
            ...(dirty.length ? [t('app.close.unsavedMessage', { count: dirty.length, names: fmtList(dirty.map((d) => d.title.slice(2))) })] : []),
            // the commands stay out of t(): shown exactly as typed
            ...(running.length ? [`${t('app.quit.stillRunning')}\n${running.slice(0, 4).join('\n')}${running.length > 4 ? `\n${t('app.close.more', { count: running.length - 4 })}` : ''}`] : []),
          ];
          const ok = await store.confirm(
            dirty.length ? t('app.quit.unsavedTitle', { count: dirty.length }) : t('app.quit.runningTitle'),
            lines.join('\n\n'),
            t('app.quit.anyway'),
            true,
          );
          if (ok) await win.destroy();
        });
      });
    }
    store
      .init()
      .then(async () => {
        watchUpdates().catch(() => {});
        if (!isTauri) return;
        const cfg = await api.devSmoke();
        if (cfg) (await import('./lib/smoke')).runSmoke(cfg);
      })
      .catch((e) => (bootError = String(e?.message ?? e)));
    return () => unlistenClose?.();
  });

  // remember the open tabs (layout only) for the next launch
  $effect(() => {
    const snapshot = JSON.stringify(store.tabs.map((t) => [t.kind, t.hostId, t.section, t.path, t.companion, t.split, t.title, t.members, t.statsHost, t.shell]));
    void store.activeTabId;
    void snapshot;
    const id = setTimeout(() => store.saveSession(), 400);
    return () => clearTimeout(id);
  });
  onDestroy(() => store.destroy());

  const showWelcome = $derived(
    store.booted && (store.setupRunning || !store.app?.vaultExists || (store.unlocked && store.settings && !store.settings.onboarded)),
  );
  const showLock = $derived(store.booted && !!store.app?.vaultExists && !store.unlocked);
  // Once the app has been open, it stays mounted under the lock screen: terminals keep
  // their sessions and editors their unsaved text. It is hidden and inert meanwhile.
  let everOpen = $state(false);
  $effect(() => {
    if (store.unlocked && !showWelcome) everOpen = true;
    // no vault (started over): nothing of the old workspace may stay mounted
    if (store.booted && !store.app?.vaultExists) everOpen = false;
  });
  const live = $derived(store.unlocked && !showWelcome && !showLock);

  // back from the lock screen: put the cursor back in the terminal that was in front
  let wasLive = false;
  $effect(() => {
    const now = live;
    if (now && !wasLive) {
      setTimeout(() => {
        const ta = document.querySelector<HTMLElement>('.layer .view:not(.hidden) .xterm-helper-textarea');
        if (ta && (document.activeElement === document.body || !document.activeElement)) ta.focus();
      }, 120);
    }
    wasLive = now;
  });

  function cycle(dir: number) {
    const tabs = store.tabs;
    if (!tabs.length) return;
    const i = tabs.findIndex((t) => t.id === store.activeTabId);
    store.activate(tabs[(i + dir + tabs.length) % tabs.length].id);
  }

  function onKey(e: KeyboardEvent) {
    if (!live) return;
    // already handled where it was typed (the code editor's own keys: Ctrl+Shift+L selects
    // matches there, Ctrl+/ comments a line) — not an app shortcut as well
    if (e.defaultPrevented) return;
    // Ctrl+1…8: that tab; Ctrl+9: the last one
    if (e.ctrlKey && !e.shiftKey && !e.altKey && !e.metaKey && /^[1-9]$/.test(e.key) && !store.paletteOpen && !anyModalOpen()) {
      const tabs = store.tabs;
      const target = e.key === '9' ? tabs[tabs.length - 1] : tabs[Number(e.key) - 1];
      if (target) {
        store.activate(target.id);
        e.preventDefault();
      }
      return;
    }
    const a = actionFor(e, store.settings);
    if (!a) return;
    // keys typed in a terminal belong to the shell unless they're combos it never sees
    // (the terminal lets them through to xterm, but the event still bubbles up here)
    if (e.target instanceof Element && e.target.closest('.xterm') && !terminalTakes(comboFromEvent(e))) return;
    // dialogs own the keyboard; the palette only answers its own toggle
    if (store.askDialog || anyModalOpen()) return;
    if (store.paletteOpen && a !== 'palette' && a !== 'paletteAlt') return;
    const t = store.activeTab;
    const handled = (() => {
      switch (a) {
        case 'palette':
        case 'paletteAlt': store.paletteOpen = !store.paletteOpen; return true;
        case 'reopenTab': store.reopenTab(); return true;
        case 'splitTerminal':
          if (t && (t.kind === 'terminal' || t.kind === 'local')) t.split = !t.split;
          return true;
        case 'settings': store.openSection('settings'); return true;
        case 'shortcuts': store.openSection('settings', { path: 'keyboard' }); return true;
        case 'lock': store.lock(); return true;
        case 'newHost': store.newHost(); return true;
        case 'hosts': store.openSection('hosts'); return true;
        case 'transfers': store.openSection('transfers'); return true;
        case 'newLocal': store.openLocal(); return true;
        case 'closeTab': if (t) store.requestClose([t.id]); return true;
        case 'nextTab': cycle(1); return true;
        case 'prevTab': cycle(-1); return true;
        case 'toggleFiles':
          if (t && (t.kind === 'terminal' || t.kind === 'local')) t.companion = !t.companion;
          return true;
        case 'openSftp': store.openSftpHere(); return true;
        case 'broadcast': store.broadcastHere(); return true;
        default: return false; // terminal-scoped actions are handled by the terminal
      }
    })();
    if (handled) {
      e.preventDefault();
      e.stopPropagation();
    }
  }

  // saved workspaces for the home screen (read again each time it shows)
  let workspaces = $state<import('./lib/types').Workspace[]>([]);
  $effect(() => {
    if (!live || store.tabs.length) return;
    api.workspacesList().then((w) => (workspaces = [...w].sort((a, b) => b.updatedAt - a.updatedAt).slice(0, 6))).catch(() => {});
  });

  const recent = $derived([...store.library.hosts].filter((h) => h.lastUsed && !h.archived).sort((a, b) => (b.lastUsed ?? 0) - (a.lastUsed ?? 0)).slice(0, 6));
</script>

<svelte:window onkeydown={onKey} />

{#if bootError}
  <div class="boot"><Logo size={48} /><p>{t('app.boot.failed', { error: bootError })}</p></div>
{:else if !store.booted}
  <div class="boot"><Logo size={48} /><span class="spinner"></span></div>
{:else}
  {#if showWelcome}<Welcome />{/if}
  {#if showLock}<LockScreen />{/if}
  {#if everOpen || live}
  <div class="layer" class:dormant={!live} inert={!live} aria-hidden={!live}>
  <div class="shell">
    <header class="tb">
      <div class="brand"><Logo />Watermelon</div>
      <button class="search" onclick={() => (store.paletteOpen = true)}>
        <Icon name="search" size={15} /><span class="grow">{t('app.header.search')}</span><span class="kbd">{pretty(binding(store.settings, 'palette'))}</span>
      </button>
      <div class="tbr">
        {#if !isTauri}<span class="chip warn" title={t('app.header.previewTitle')}>{t('app.header.preview')}</span>{/if}
        <button class="btn sm ghost setbtn" class:on={store.activeTab?.kind === 'section' && store.activeTab.section === 'settings'} title={t('app.withShortcut', { label: t('app.sections.settings'), key: pretty(binding(store.settings, 'settings')) })} onclick={() => store.openSection('settings')}><Icon name="gear" size={15} />{t('app.sections.settings')}</button>
        <button class="iconbtn" title={t('app.lock')} onclick={() => store.lock()}><Icon name="lock" /></button>
      </div>
    </header>
    <div class="body">
      <Sidebar />
      <main class="mn">
        <TabBar />
        <div class="content">
          {#each store.tabs as tab (tab.id)}
            {@const active = tab.id === store.activeTabId}
            <div class="view" class:hidden={!active} use:fresh>
              {#if tab.kind === 'terminal' || tab.kind === 'local'}
                <Workspace {tab} {active} />
              {:else if tab.kind === 'grid'}
                <Broadcast {tab} {active} />
              {:else if tab.kind === 'sftp'}
                <Sftp {tab} />
              {:else if tab.kind === 'editor'}
                {#await loadEditor()}
                  <div class="lazy"><span class="spinner"></span></div>
                {:then { default: Editor }}
                  <Editor {tab} />
                {:catch e}
                  <div class="lazy mut">{t('app.editorFailed', { error: String(e?.message ?? e) })}</div>
                {/await}
              {:else if tab.section === 'hosts'}
                <Hosts />
              {:else if tab.section === 'files'}
                <Sftp {tab} />
              {:else if tab.section === 'transfers'}
                <Transfers />
              {:else if tab.section === 'tunnels'}
                <Tunnels />
              {:else if tab.section === 'keys'}
                <Keys />
              {:else if tab.section === 'snippets'}
                <Snippets />
              {:else if tab.section === 'stats'}
                <Stats {tab} />
              {:else if tab.section === 'agents'}
                <Agents />
              {:else if tab.section === 'settings'}
                <Settings />
              {:else if tab.section === 'sync'}
                <Sync />
              {/if}
            </div>
          {/each}
          {#if !store.tabs.length}
            <div class="home">
              <Logo size={64} />
              <h2>{t('app.home.title')}</h2>
              <p class="mut">{#each tParts('app.home.hint', { key: pretty(binding(store.settings, 'palette')) }) as part, i (i)}{#if part.tag}<span class="kbd">{part.text}</span>{:else}{part.text}{/if}{/each}</p>
              <div class="quick">
                <button class="btn" onclick={() => store.newHost()}><Icon name="plus" size={15} />{t('app.newHost')}</button>
                <button class="btn" onclick={() => store.openLocal()}><Icon name="term" size={15} />{t('app.localTerminal')}</button>
                <button class="btn" onclick={() => store.openSection('hosts')}><Icon name="server" size={15} />{t('app.home.allHosts')}</button>
                <button class="btn" onclick={() => store.openSection('files')}><Icon name="folder" size={15} />{t('app.sections.files')}</button>
              </div>
              {#if workspaces.length}
                <div class="recent">
                  <div class="label">{t('app.home.workspaces')}</div>
                  <div class="wss">
                    {#each workspaces as w (w.id)}
                      {@const n = ((w.layout as { tabs?: unknown[] } | null)?.tabs ?? []).length}
                      <button class="ws" onclick={() => store.openWorkspace(w)} title={t('app.home.openTabs', { count: n })}>
                        <Icon name="grid" size={14} /><span class="ellipsis">{w.name}</span><span class="mut">{n}</span>
                      </button>
                    {/each}
                  </div>
                </div>
              {/if}
              {#if recent.length}
                <div class="recent">
                  <div class="label">{t('app.home.recent')}</div>
                  {#each recent as h (h.id)}
                    <button class="rh" onclick={() => store.connect(h.id)}>
                      <span class="dot {store.conn[h.id]?.state === 'connected' ? '' : 'off'}"></span>
                      <span class="grow ellipsis">{h.label}</span>
                      <span class="mut mono">{h.user ? h.user + '@' : ''}{h.address}</span>
                    </button>
                  {/each}
                </div>
              {/if}
            </div>
          {/if}
        </div>
        <StatusBar />
      </main>
    </div>
  </div>
  <HostEditor />
  <CommandPalette />
  </div>
  {/if}
{/if}

<Prompts />
<Overlays />

<style>
  .boot { position: fixed; inset: 0; display: flex; flex-direction: column; gap: 16px; align-items: center; justify-content: center; color: var(--muted); }
  .layer { height: 100%; }
  /* under the lock screen: kept alive, not painted */
  .layer.dormant { visibility: hidden; }
  .shell { height: 100%; display: flex; flex-direction: column; animation: wm-fade var(--t-slow) var(--ease-out); }
  .tb { height: 42px; flex: none; display: flex; align-items: center; gap: 16px; padding: 0 12px 0 14px; background: var(--chrome); border-bottom: 1px solid var(--line); }
  .brand { display: flex; align-items: center; gap: 8px; font-weight: 650; letter-spacing: -0.01em; width: 210px; flex: none; }
  .search { flex: 0 1 460px; margin: 0 auto; display: flex; align-items: center; gap: 8px; height: 28px; padding: 0 9px; border-radius: 7px; background: var(--panel); border: 1px solid var(--line); color: var(--muted); font-size: 12.5px; cursor: pointer; text-align: left; transition: border-color var(--t-fast) var(--ease-out), color var(--t-fast) var(--ease-out); }
  .search:hover { border-color: color-mix(in srgb, var(--muted) 40%, var(--line)); color: var(--fg); }
  .tbr { width: 210px; flex: none; display: flex; justify-content: flex-end; align-items: center; gap: 4px; }
  .setbtn { gap: 6px; }
  .setbtn.on { color: var(--fg); background: var(--soft); }
  .body { flex: 1; min-height: 0; display: flex; }
  .mn { flex: 1; min-width: 0; display: flex; flex-direction: column; }
  .content { flex: 1; min-height: 0; position: relative; }
  /* fades in every time it is shown (display:none → flex restarts the animation) */
  .view { position: absolute; inset: 0; display: flex; flex-direction: column; overflow: hidden; animation: wm-fade var(--t-base) var(--ease-out); }
  .lazy { flex: 1; display: grid; place-items: center; }
  .home { position: absolute; inset: 0; display: flex; flex-direction: column; align-items: center; justify-content: center; gap: 12px; text-align: center; padding: 30px; }
  .home > :global(*) { animation: wm-rise var(--t-slow) var(--ease-out) backwards; }
  .home > :global(:nth-child(2)) { animation-delay: var(--stagger); }
  .home > :global(:nth-child(3)) { animation-delay: calc(var(--stagger) * 2); }
  .home > :global(:nth-child(4)) { animation-delay: calc(var(--stagger) * 3); }
  .home > :global(:nth-child(5)) { animation-delay: calc(var(--stagger) * 4); }
  .home h2 { font-size: 22px; letter-spacing: -0.02em; }
  .quick { display: flex; gap: 8px; flex-wrap: wrap; justify-content: center; margin-top: 6px; }
  .recent { margin-top: 18px; width: min(460px, 100%); text-align: left; }
  .recent .label { margin: 0 0 6px 10px; }
  .rh { display: flex; align-items: center; gap: 10px; width: 100%; padding: 8px 10px; border-radius: 8px; background: none; border: none; cursor: pointer; color: var(--fg); font-size: 13px; text-align: left; transition: background-color var(--t-fast) var(--ease-out); }
  .rh:hover { background: var(--soft2); }
  .rh .mono { font-size: 11.5px; }
  .wss { display: flex; flex-wrap: wrap; gap: 6px; padding: 0 4px; }
  .ws { display: inline-flex; align-items: center; gap: 7px; max-width: 220px; height: 30px; padding: 0 11px; border-radius: 8px; background: var(--card); border: 1px solid var(--line); color: var(--fg); font-size: 12.5px; cursor: pointer; transition: border-color var(--t-fast) var(--ease-out), background-color var(--t-fast) var(--ease-out); }
  .ws:hover { border-color: color-mix(in srgb, var(--accent) 50%, var(--line)); background: var(--soft2); }
  .ws .mut { font-size: 11px; font-variant-numeric: tabular-nums; }
</style>
