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
  import Editor from './sections/Editor.svelte';
  import Transfers from './sections/Transfers.svelte';
  import Tunnels from './sections/Tunnels.svelte';
  import Keys from './sections/Keys.svelte';
  import Snippets from './sections/Snippets.svelte';
  import Stats from './sections/Stats.svelte';
  import Agents from './sections/Agents.svelte';
  import Settings from './sections/Settings.svelte';
  import Sync from './sections/Sync.svelte';
  import { store } from './lib/state.svelte';
  import { actionFor, binding, pretty } from './lib/keys';
  import { api, isTauri } from './lib/api';
  import { fresh } from './lib/motion';

  let bootError = $state<string | null>(null);

  onMount(() => {
    store
      .init()
      .then(async () => {
        if (!isTauri) return;
        const cfg = await api.devSmoke();
        if (cfg) (await import('./lib/smoke')).runSmoke(cfg);
      })
      .catch((e) => (bootError = String(e?.message ?? e)));
  });

  // remember the open tabs (layout only) for the next launch
  $effect(() => {
    const snapshot = JSON.stringify(store.tabs.map((t) => [t.kind, t.hostId, t.section, t.path, t.companion, t.title, t.members]));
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

  function cycle(dir: number) {
    const tabs = store.tabs;
    if (!tabs.length) return;
    const i = tabs.findIndex((t) => t.id === store.activeTabId);
    store.activate(tabs[(i + dir + tabs.length) % tabs.length].id);
  }

  function onKey(e: KeyboardEvent) {
    if (!store.unlocked || showWelcome) return;
    const a = actionFor(e, store.settings);
    if (!a) return;
    const t = store.activeTab;
    const handled = (() => {
      switch (a) {
        case 'palette': store.paletteOpen = !store.paletteOpen; return true;
        case 'settings': store.openSection('settings'); return true;
        case 'shortcuts': store.openSection('settings', { path: 'keyboard' }); return true;
        case 'lock': store.lock(); return true;
        case 'newHost': store.newHost(); return true;
        case 'hosts': store.openSection('hosts'); return true;
        case 'transfers': store.openSection('transfers'); return true;
        case 'newLocal': store.openLocal(); return true;
        case 'closeTab': if (t) store.closeTab(t.id); return true;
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

  const recent = $derived([...store.library.hosts].filter((h) => h.lastUsed).sort((a, b) => (b.lastUsed ?? 0) - (a.lastUsed ?? 0)).slice(0, 6));
</script>

<svelte:window onkeydown={onKey} />

{#if bootError}
  <div class="boot"><Logo size={48} /><p>Watermelon could not start: {bootError}</p></div>
{:else if !store.booted}
  <div class="boot"><Logo size={48} /><span class="spinner"></span></div>
{:else if showWelcome}
  <Welcome />
{:else if showLock}
  <LockScreen />
{:else}
  <div class="shell">
    <header class="tb">
      <div class="brand"><Logo />Watermelon</div>
      <button class="search" onclick={() => (store.paletteOpen = true)}>
        <Icon name="search" size={15} /><span class="grow">Search hosts, files, commands…</span><span class="kbd">{pretty(binding(store.settings, 'palette'))}</span>
      </button>
      <div class="tbr">
        {#if !isTauri}<span class="chip warn" title="Running in a browser with sample data">Preview mode</span>{/if}
        <button class="btn sm ghost setbtn" class:on={store.activeTab?.kind === 'section' && store.activeTab.section === 'settings'} title="Settings ({pretty(binding(store.settings, 'settings'))})" onclick={() => store.openSection('settings')}><Icon name="gear" size={15} />Settings</button>
        <button class="iconbtn" title="Lock" onclick={() => store.lock()}><Icon name="lock" /></button>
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
                <Editor {tab} />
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
              <h2>Where to?</h2>
              <p class="mut">Pick a host on the left, press <span class="kbd">{pretty(binding(store.settings, 'palette'))}</span> to search, or start with one of these.</p>
              <div class="quick">
                <button class="btn" onclick={() => store.newHost()}><Icon name="plus" size={15} />New host</button>
                <button class="btn" onclick={() => store.openLocal()}><Icon name="term" size={15} />Local terminal</button>
                <button class="btn" onclick={() => store.openSection('hosts')}><Icon name="server" size={15} />All hosts</button>
                <button class="btn" onclick={() => store.openSection('files')}><Icon name="folder" size={15} />Files</button>
              </div>
              {#if recent.length}
                <div class="recent">
                  <div class="label">Recent</div>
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
{/if}

<Prompts />
<Overlays />

<style>
  .boot { position: fixed; inset: 0; display: flex; flex-direction: column; gap: 16px; align-items: center; justify-content: center; color: var(--muted); }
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
</style>
