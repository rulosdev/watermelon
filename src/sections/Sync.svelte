<script lang="ts">
  // Optional end-to-end encrypted sync through a folder the user already syncs, plus devices and pairing.
  import { onMount } from 'svelte';
  import { SvelteSet } from 'svelte/reactivity';
  import Icon from '../components/Icon.svelte';
  import Modal from '../components/Modal.svelte';
  import { api, copyText, errorMessage, pickFile } from '../lib/api';
  import { fmtAgo, store } from '../lib/state.svelte';
  import type * as T from '../lib/types';
  import HostsConfirm from './parts/HostsConfirm.svelte';
  import { plural } from './parts/HostsUtil';

  let status = $state<T.SyncStatus | null>(null);
  let loading = $state(true);
  let loadError = $state<string | null>(null);
  let busy = $state<string | null>(null);

  let pairing = $state<T.Pairing | null>(null);
  let renaming = $state(false);
  let newName = $state('');
  let revoking = $state<T.DeviceInfo | null>(null);
  let choosingKeys = $state(false);
  const keyPick = new SvelteSet<string>();

  let joinCode = $state('');
  let joinFolder = $state<string | null>(null);

  const cfg = $derived(status?.settings ?? null);
  const enabled = $derived(!!cfg?.enabled);
  const what = $derived(cfg?.what ?? null);
  const devices = $derived(
    [...(status?.devices ?? [])].sort((a, b) => (a.id === status?.thisDevice ? -1 : b.id === status?.thisDevice ? 1 : 0) || Number(a.revoked) - Number(b.revoked) || b.lastSeen - a.lastSeen),
  );
  const syncedKeys = $derived(what ? what.keys.filter((id) => store.keys.some((k) => k.id === id)).length : 0);

  onMount(load);

  async function load() {
    loading = true;
    loadError = null;
    try {
      status = await api.syncStatus();
    } catch (e) {
      loadError = errorMessage(e);
    } finally {
      loading = false;
    }
  }

  /** Keep store.settings.sync in step after the backend changed it. */
  async function refreshSettings() {
    try {
      store.settings = await api.settingsGet();
    } catch {
      /* the next settings change reloads it anyway */
    }
  }

  async function act(id: string, fn: () => Promise<void>) {
    if (busy) return;
    busy = id;
    try {
      await fn();
    } catch (e) {
      store.error('Sync', e);
    } finally {
      busy = null;
    }
  }

  const toggleSync = () =>
    act('toggle', async () => {
      if (!cfg) return;
      if (cfg.enabled) {
        status = await api.syncConfigure(false, null, null);
        pairing = null;
        store.toast('info', 'Sync is off', 'Everything stays on this device. The synced folder keeps its encrypted files until you delete them.');
      } else {
        let folder = cfg.folderPath;
        if (!folder) {
          folder = await pickFile({ directory: true, title: 'Choose a folder you already sync (Syncthing, Dropbox, iCloud Drive, OneDrive)' });
          if (!folder) return;
        }
        status = await api.syncConfigure(true, folder, cfg.what);
        store.toast('success', 'Sync is on', `Encrypted files go to ${folder}`);
      }
      await refreshSettings();
    });

  const changeFolder = () =>
    act('folder', async () => {
      if (!cfg) return;
      const folder = await pickFile({ directory: true, title: 'Choose the sync folder', defaultPath: cfg.folderPath ?? undefined });
      if (!folder) return;
      status = await api.syncConfigure(cfg.enabled, folder, null);
      await refreshSettings();
    });

  const setWhat = (patch: Partial<T.SyncWhat>) =>
    act('what', async () => {
      if (!cfg) return;
      status = await api.syncConfigure(cfg.enabled, null, { ...cfg.what, ...patch });
      await refreshSettings();
    });

  const syncNow = () =>
    act('now', async () => {
      const r = await api.syncNow();
      const changed = r.added + r.updated + r.deleted;
      store.toast('success', changed ? 'Synced' : 'Already up to date', changed ? `${r.added} added · ${r.updated} updated · ${r.deleted} removed` : undefined);
      if (r.warning) store.toast('warning', 'Some devices were skipped', r.warning);
      await load();
      await refreshSettings();
    });

  const addDevice = () =>
    act('pair', async () => {
      pairing = await api.syncPairing();
    });

  const saveName = () =>
    act('rename', async () => {
      const n = newName.trim();
      renaming = false;
      if (!n) return;
      await api.deviceRename(n);
      await store.patchSettings((s) => (s.deviceName = n));
      await load();
    });

  async function revoke(d: T.DeviceInfo) {
    try {
      await api.deviceRevoke(d.id);
      store.toast('success', `${d.name} revoked`, 'The sync key was rotated.');
      revoking = null;
      await load();
    } catch (e) {
      store.error('Device not revoked', e);
    }
  }

  const pickJoinFolder = async () => {
    const f = await pickFile({ directory: true, title: 'Choose the folder the other device syncs to' });
    if (f) joinFolder = f;
  };

  const join = () =>
    act('join', async () => {
      if (!joinCode.trim() || !joinFolder) return;
      const r = await api.syncJoin(joinCode.trim(), joinFolder);
      store.toast('success', 'Joined the sync', `${r.added} added · ${r.updated} updated`);
      joinCode = '';
      joinFolder = null;
      await load();
      await refreshSettings();
    });

  async function copyCode(code: string) {
    try {
      await copyText(code);
      store.toast('success', 'Code copied', 'It is only valid for a short time.');
    } catch (e) {
      store.error('Could not copy', e);
    }
  }

  function openKeys() {
    keyPick.clear();
    for (const id of what?.keys ?? []) keyPick.add(id);
    choosingKeys = true;
  }

  function platformName(p: string): string {
    return ({ linux: 'Linux', windows: 'Windows', macos: 'macOS', ios: 'iOS', android: 'Android' } as Record<string, string>)[p] ?? p;
  }

  const stale = (d: T.DeviceInfo) => Date.now() - d.lastSeen > 30 * 86400000;

  const WHAT: { k: 'hosts' | 'identities' | 'snippets' | 'settings' | 'history'; label: string; sub: string }[] = [
    { k: 'hosts', label: 'Hosts & folders', sub: 'Including tunnels and known host keys' },
    { k: 'identities', label: 'Identities', sub: 'Saved passwords go with them' },
    { k: 'snippets', label: 'Snippets', sub: '' },
    { k: 'settings', label: 'Settings & themes', sub: 'Shortcuts and highlight rules too' },
    { k: 'history', label: 'Command history', sub: 'Off by default: stays on each device' },
  ];
</script>

<div class="page">
  <div class="page-h">
    <h1>Sync &amp; devices</h1>
    <span class="sub">Off by default · end-to-end encrypted</span>
    <div class="acts">
      {#if enabled}
        <button class="btn" onclick={syncNow} disabled={!!busy}>{#if busy === 'now'}<span class="spinner"></span>{:else}<Icon name="sync" size={15} />{/if}Sync now</button>
      {/if}
      <span class="mut lbl">Sync</span>
      <button class="toggle" class:on={enabled} role="switch" aria-checked={enabled} aria-label="Sync" onclick={toggleSync} disabled={!status || !!busy}></button>
    </div>
  </div>

  {#if loading && !status}
    <div class="row mut"><span class="spinner"></span>Reading sync status…</div>
  {:else if loadError}
    <div class="banner err"><Icon name="alert" /><span class="grow">{loadError}</span><button class="btn sm" onclick={load}>Retry</button></div>
  {:else if status && cfg && what}
    {#if enabled}
      <div class="banner ok">
        <Icon name="lock" />
        <span>Everything is encrypted on this device before it leaves. The storage only ever sees encrypted files. {cfg.lastSync ? `Last sync ${fmtAgo(cfg.lastSync)}.` : 'Not synced yet.'}</span>
      </div>
      {#if !status.hasKey}<div class="banner warn"><Icon name="alert" />This device has no sync key yet. Sync once, or join from a device that already syncs.</div>{/if}
    {:else}
      <div class="banner">
        <Icon name="shield" class="acc" />
        <span>Sync is off and nothing leaves this computer. Turn it on to keep hosts, the keys you choose, snippets and settings the same on all your devices, through storage you already own. No account needed.</span>
      </div>
    {/if}

    <div class="cols">
      <div class="col c1">
        <div class="card">
          <div class="hd">Where to sync</div>
          <div class="radio on">
            <span class="rd"></span>
            <div class="grow">
              <b>A folder you already sync</b>
              <small>Syncthing, Dropbox, iCloud Drive, OneDrive</small>
              <div class="row fp"><code class="selectable ellipsis">{cfg.folderPath ?? 'No folder chosen'}</code><button class="btn sm" onclick={changeFolder} disabled={!!busy}>{cfg.folderPath ? 'Change…' : 'Choose…'}</button></div>
            </div>
          </div>
          {#each [['Self-hosted Watermelon server', 'Stores only encrypted blobs'], ['Git repository', 'Any host · encrypted files'], ['WebDAV', 'Nextcloud and similar']] as [t, sub] (t)}
            <div class="radio dis" aria-disabled="true">
              <span class="rd"></span>
              <div class="grow"><b>{t}</b><small>{sub}</small></div>
              <span class="chip off">coming later</span>
            </div>
          {/each}
        </div>

        {#if !enabled}
          <div class="card">
            <div class="hd">Join an existing sync</div>
            <div class="bd">
              <p class="mut">On a device that already syncs, open Sync &amp; devices and choose “Add a device”. Then type its code here and pick the same synced folder.</p>
              <div class="field">
                <label for="sy-code">Pairing code</label>
                <input id="sy-code" class="input mono" bind:value={joinCode} placeholder="WM1-XXXX-XXXX-XXXX-XXXX-XXXX" spellcheck="false" autocomplete="off" />
              </div>
              <div class="field">
                <span class="label">Synced folder</span>
                <div class="row"><code class="grow ellipsis selectable fpj">{joinFolder ?? 'Not chosen'}</code><button class="btn sm" onclick={pickJoinFolder}><Icon name="folder" size={13} />Choose…</button></div>
              </div>
              <div class="row"><span class="grow"></span><button class="btn pri" onclick={join} disabled={!joinCode.trim() || !joinFolder || !!busy}>{#if busy === 'join'}<span class="spinner"></span>{/if}Join</button></div>
            </div>
          </div>
        {/if}
      </div>

      <div class="card c2">
        <div class="hd">What to sync</div>
        {#each WHAT as w (w.k)}
          <div class="opt">
            <div class="t"><b>{w.label}</b>{#if w.sub}<small>{w.sub}</small>{/if}</div>
            <button class="toggle" class:on={what[w.k]} role="switch" aria-checked={what[w.k]} aria-label={w.label} disabled={!!busy} onclick={() => setWhat({ [w.k]: !what[w.k] })}></button>
          </div>
          {#if w.k === 'identities'}
            <div class="opt">
              <div class="t"><b>Private keys</b><small>{syncedKeys} of {store.keys.length} · chosen per key</small></div>
              <button class="btn sm" onclick={openKeys} disabled={!store.keys.length}>Choose…</button>
            </div>
          {/if}
        {/each}
      </div>

      <div class="card c3">
        <div class="hd">Devices<span class="mut">· {devices.filter((d) => !d.revoked).length}</span></div>
        <div class="list scroll">
          {#each devices as d (d.id)}
            {@const me = d.id === status.thisDevice}
            <div class="lr" class:rev={d.revoked}>
              <Icon name={me ? 'home' : 'monitor'} class={me ? 'acc' : ''} />
              <div class="grow">
                {#if me && renaming}
                  <input class="input nm" bind:value={newName} aria-label="Device name" onkeydown={(e) => { if (e.key === 'Enter') saveName(); if (e.key === 'Escape') { e.stopPropagation(); renaming = false; } }} />
                {:else}
                  <b>{d.name}</b>
                {/if}
                <small>{platformName(d.platform)} · Watermelon {d.appVersion}{me ? '' : ` · ${d.revoked ? 'revoked' : `seen ${fmtAgo(d.lastSeen)}`}`}</small>
              </div>
              {#if me}
                <span class="chip ok">this device</span>
                {#if renaming}
                  <button class="btn sm pri" onclick={saveName}>Save</button>
                {:else}
                  <button class="btn sm ghost" onclick={() => { newName = d.name; renaming = true; }}>Rename</button>
                {/if}
              {:else if d.revoked}
                <span class="chip off">revoked</span>
              {:else}
                {#if stale(d)}<span class="chip warn">stale</span>{/if}
                <button class="btn sm ghost danger" onclick={() => (revoking = d)}>Revoke</button>
              {/if}
            </div>
          {:else}
            <div class="empty"><p>Only this device so far.</p></div>
          {/each}
        </div>
        <div class="add">
          {#if pairing}
            <div class="pair">
              <div class="qr" aria-label="Pairing QR code">{@html pairing.qrSvg}</div>
              <div class="pinfo">
                <b>Scan or type this code on the new device</b>
                <div class="row code"><code class="selectable">{pairing.code}</code><button class="iconbtn" onclick={() => copyCode(pairing!.code)} aria-label="Copy pairing code" title="Copy"><Icon name="copy" size={14} /></button></div>
                <small class="mut">Then check that it shows the same confirmation code:</small>
                <span class="confirm selectable">{pairing.confirmation}</span>
                <button class="btn sm ghost" onclick={() => (pairing = null)}>Done</button>
              </div>
            </div>
          {:else}
            <div class="row">
              <div class="grow"><b>Add a device</b><small class="mut">{enabled ? 'Shows a QR code and a code to type on the new device' : 'Turn sync on first'}</small></div>
              <button class="btn sm" onclick={addDevice} disabled={!enabled || !!busy}>{#if busy === 'pair'}<span class="spinner"></span>{:else}<Icon name="plus" size={13} />{/if}Add a device</button>
            </div>
          {/if}
        </div>
      </div>
    </div>
  {/if}
</div>

{#if choosingKeys}
  <Modal title="Private keys to sync" icon="key" width={520} onclose={() => (choosingKeys = false)}>
    <p class="mut">Chosen keys are encrypted end-to-end like everything else and become usable on your other devices. Keys you don't pick never leave this computer.</p>
    <div class="list kl">
      {#each store.keys as k (k.id)}
        <button class="lr" role="checkbox" aria-checked={keyPick.has(k.id)} onclick={() => (keyPick.has(k.id) ? keyPick.delete(k.id) : keyPick.add(k.id))}>
          <span class="check" class:on={keyPick.has(k.id)}></span>
          <Icon name="key" />
          <div class="grow"><b>{k.name}</b><small>{k.label}{k.hasPassphrase ? ' · passphrase set' : ' · no passphrase'}</small></div>
          {#if !k.hasPassphrase}<span class="chip warn" title="Anyone who unlocks one of your devices can use it">no passphrase</span>{/if}
        </button>
      {/each}
    </div>
    {#snippet footer()}
      <span class="mut">{plural(keyPick.size, 'key')} selected</span>
      <span class="grow"></span>
      <button class="btn" onclick={() => (choosingKeys = false)}>Cancel</button>
      <button class="btn pri" onclick={() => { setWhat({ keys: [...keyPick] }); choosingKeys = false; }}>Save</button>
    {/snippet}
  </Modal>
{/if}

{#if revoking}
  {@const d = revoking}
  <HostsConfirm title="Revoke {d.name}?" confirmLabel="Revoke device" typeToConfirm={d.name} onconfirm={() => revoke(d)} oncancel={() => (revoking = null)}>
    <p>{d.name} stops syncing. The sync key is rotated, so that device can't read anything synced from now on, and your other devices pick up the new key on their next sync.</p>
    <p>What is already on {d.name} stays there. If the device was lost or stolen, also change your master password and rotate the keys it held.</p>
  </HostsConfirm>
{/if}

<style>
  .lbl { font-size: 12.5px; }
  .cols { display: flex; gap: 14px; flex-wrap: wrap; align-items: flex-start; }
  .c1 { flex: 1 1 300px; }
  .c2 { flex: 1 1 280px; }
  .c3 { flex: 1.05 1 320px; }
  .radio { display: flex; align-items: flex-start; gap: 11px; padding: 10px 14px; border-bottom: 1px solid var(--line2); font-size: 12.5px; }
  .radio:last-child { border-bottom: none; }
  .radio .rd { width: 16px; height: 16px; border-radius: 50%; border: 1.5px solid var(--muted); flex: none; margin-top: 1px; }
  .radio.on .rd { border: 5px solid var(--accent); }
  .radio.dis { opacity: 0.55; }
  .radio b { display: block; font-weight: 600; }
  .radio small { display: block; color: var(--muted); font-size: 11.5px; }
  .fp { margin-top: 6px; }
  .fp code, .fpj { font: 11.5px var(--mono); color: var(--fg); min-width: 0; flex: 1; }
  .lr.rev { opacity: 0.6; }
  .input.nm { height: 26px; width: 100%; }
  .add { padding: 12px 14px; border-top: 1px solid var(--line2); font-size: 12.5px; }
  .add small { display: block; font-size: 11.5px; }
  .pair { display: flex; gap: 14px; align-items: flex-start; }
  .qr { width: 132px; height: 132px; flex: none; border-radius: 8px; overflow: hidden; background: #fff; padding: 6px; }
  .qr :global(svg) { width: 100%; height: 100%; display: block; }
  .pinfo { display: flex; flex-direction: column; gap: 6px; min-width: 0; align-items: flex-start; }
  .code code { font: 600 12px var(--mono); word-break: break-all; }
  .confirm { font: 600 17px var(--mono); letter-spacing: 0.12em; color: var(--fg); }
  .kl { border: 1px solid var(--line); border-radius: var(--rad-s); max-height: 340px; overflow: auto; }
  .kl .lr { width: 100%; background: none; border: none; border-bottom: 1px solid var(--line2); color: var(--fg); text-align: left; cursor: pointer; }
</style>
