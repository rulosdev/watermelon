<script lang="ts">
  // Optional end-to-end encrypted sync through a folder the user already syncs, plus devices and pairing.
  import { onMount } from 'svelte';
  import { SvelteSet } from 'svelte/reactivity';
  import Icon from '../components/Icon.svelte';
  import Modal from '../components/Modal.svelte';
  import { api, errorMessage, pickFile } from '../lib/api';
  import { fmtAgo, store } from '../lib/state.svelte';
  import type * as T from '../lib/types';
  import HostsConfirm from './parts/HostsConfirm.svelte';
  import { plural } from './parts/HostsUtil';

  let status = $state<T.SyncStatus | null>(null);
  let loading = $state(true);
  let loadError = $state<string | null>(null);
  let busy = $state<string | null>(null);

  let renaming = $state(false);
  let newName = $state('');
  let revoking = $state<T.DeviceInfo | null>(null);
  /** Revoke the devices it added too (on by default). */
  let revokeAdded = $state(true);
  let leaving = $state(false);
  let choosingKeys = $state(false);
  const keyPick = new SvelteSet<string>();

  let joinFolder = $state<string | null>(null);
  /** Sync was just turned off: offer to delete this device's file from the folder. */
  let offerRemove = $state(false);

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
        offerRemove = !!cfg.folderPath;
        store.toast('info', 'Sync is off', 'Everything stays on this device.');
      } else {
        let folder = cfg.folderPath;
        if (!folder) {
          folder = await pickFile({ directory: true, title: 'Choose a folder you already sync (Syncthing, Dropbox, iCloud Drive, OneDrive)' });
          if (!folder) return;
        }
        status = await api.syncConfigure(true, folder, cfg.what);
        offerRemove = false;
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

  // The code, and the check of the device that asks to join, happen in the Watermelon
  // (secure) window: nothing here ever holds the code.
  const addDevice = () =>
    act('pair', async () => {
      const r = await api.syncPair();
      store.toast('success', `${r.name} added`, 'It syncs with this device from now on.');
      await load();
    });

  const removeOwnFile = () =>
    act('remove', async () => {
      const removed = await api.syncRemoveSnapshot();
      offerRemove = false;
      store.toast('success', removed ? "This device's file was deleted" : 'There was no file to delete', removed ? 'What your other devices already merged stays on them.' : undefined);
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

  /** The devices `id` added, the ones those added, and so on (this device excepted). */
  function addedBy(id: string): T.DeviceInfo[] {
    const out: T.DeviceInfo[] = [];
    const frontier = [id];
    while (frontier.length) {
      const cur = frontier.pop()!;
      for (const d of status?.devices ?? []) {
        if (d.addedBy === cur && !d.revoked && d.id !== status?.thisDevice && d.id !== id && !out.includes(d)) {
          out.push(d);
          frontier.push(d.id);
        }
      }
    }
    return out;
  }

  const nameOf = (id: string | null) => (id ? status?.devices.find((d) => d.id === id)?.name : undefined);
  /** On an older key than this device: it hasn't synced since the key changed. */
  const oldKey = (d: T.DeviceInfo) => !!status && d.epoch > 0 && d.epoch < status.epoch;

  function startRevoke(d: T.DeviceInfo) {
    revokeAdded = true;
    revoking = d;
  }

  async function revoke(d: T.DeviceInfo) {
    try {
      const also = revokeAdded ? addedBy(d.id) : [];
      await api.deviceRevoke(d.id, revokeAdded);
      store.toast('success', also.length ? `${d.name} and ${plural(also.length, 'device')} it added revoked` : `${d.name} revoked`, 'The sync key was rotated. Your other devices switch to the new one on their next sync.');
      revoking = null;
      await load();
    } catch (e) {
      store.error('Device not revoked', e);
    }
  }

  const leave = () =>
    act('leave', async () => {
      await api.syncLeave();
      leaving = false;
      store.toast('info', 'Left the sync', "This device's files were deleted from the folder. Everything synced so far stays here.");
      await load();
      await refreshSettings();
    });

  const pickJoinFolder = async () => {
    const f = await pickFile({ directory: true, title: 'Choose the folder the other device syncs to' });
    if (f) joinFolder = f;
  };

  // The code is typed in the Watermelon window, which then shows this device's code to
  // compare with the other device.
  const join = () =>
    act('join', async () => {
      if (!joinFolder) return;
      const r = await api.syncJoin(joinFolder);
      store.toast('success', 'Joined the sync', `${r.added} added · ${r.updated} updated`);
      if (r.warning) store.toast('warning', 'Some devices were skipped', r.warning);
      joinFolder = null;
      await load();
      await refreshSettings();
    });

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
      {#if status.removed}
        <div class="banner warn">
          <Icon name="alert" />
          <span class="grow">{status.removedBy ? `“${status.removedBy}”` : 'Another device'} removed this one from sync, so it no longer syncs. Everything stays on this device. To sync again, leave this sync, then join from a device that syncs.</span>
          <button class="btn sm" onclick={() => (leaving = true)} disabled={!!busy}>Leave this sync</button>
        </div>
      {:else if status.waiting}
        <div class="banner warn"><Icon name="alert" /><span>This device doesn't have the newest sync key yet, so it keeps its changes to itself until one of your other devices gives it the key (on their next sync).</span></div>
      {:else if !status.hasKey}
        <div class="banner warn"><Icon name="alert" />This device isn't in a sync yet. Sync now starts one, or join from a device that already syncs.</div>
      {/if}
    {:else}
      <div class="banner">
        <Icon name="shield" class="acc" />
        <span>Sync is off and nothing leaves this computer. Turn it on to keep hosts, the keys you choose, snippets and settings the same on all your devices, through storage you already own. No account needed.</span>
      </div>
      {#if offerRemove}
        <div class="banner">
          <Icon name="trash" />
          <span class="grow">The sync folder still holds this device's encrypted file. Delete it? Your other devices keep what they already merged.</span>
          <button class="btn sm" onclick={removeOwnFile} disabled={!!busy}>{#if busy === 'remove'}<span class="spinner"></span>{/if}Delete it</button>
          <button class="btn sm ghost" onclick={() => (offerRemove = false)}>Keep it</button>
        </div>
      {/if}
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

        {#if !enabled || !status.hasKey}
          <div class="card">
            <div class="hd">Join an existing sync</div>
            <div class="bd">
              <p class="mut">On a device that already syncs, open Sync &amp; devices and choose “Add a device”. Here, pick the same synced folder and choose Join: you type the code in the Watermelon window, which then shows a code to compare with the other device.</p>
              <div class="field">
                <span class="label">Synced folder</span>
                <div class="row"><code class="grow ellipsis selectable fpj">{joinFolder ?? 'Not chosen'}</code><button class="btn sm" onclick={pickJoinFolder} disabled={!!busy}><Icon name="folder" size={13} />Choose…</button></div>
              </div>
              {#if busy === 'join'}
                <div class="row mut wait"><span class="spinner"></span><span>Type the code in the Watermelon window, then check that both devices show the same code.</span></div>
              {/if}
              <div class="row"><span class="grow"></span><button class="btn pri" onclick={join} disabled={!joinFolder || !!busy}>{#if busy === 'join'}<span class="spinner"></span>{/if}Join</button></div>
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
                {#if !d.revoked && (me ? status.fingerprint : d.fingerprint)}
                  <small class="fpr" title="Fingerprint of its sync keys"><code class="selectable">{me ? status.fingerprint : d.fingerprint}</code>{#if nameOf(d.addedBy)} · added by {nameOf(d.addedBy)}{/if}</small>
                {/if}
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
                {#if oldKey(d)}<span class="chip warn" title="It hasn't synced since the sync key changed">old key</span>{:else if stale(d)}<span class="chip warn">stale</span>{/if}
                <button class="btn sm ghost danger" onclick={() => startRevoke(d)}>Revoke</button>
              {/if}
            </div>
          {:else}
            <div class="empty"><p>Only this device so far.</p></div>
          {/each}
        </div>
        <div class="add">
          {#if busy === 'pair'}
            <div class="row wait">
              <span class="spinner"></span>
              <div class="grow"><b>Waiting for the new device</b><small class="mut">The code is in the Watermelon window. Keep it open until the new device asks to join; you confirm it there.</small></div>
            </div>
          {:else}
            <div class="row">
              <div class="grow"><b>Add a device</b><small class="mut">{enabled ? 'Asks for your master password, then shows a code and a QR code in the Watermelon window' : 'Turn sync on first'}</small></div>
              <button class="btn sm" onclick={addDevice} disabled={!enabled || status.removed || !!busy}><Icon name="plus" size={13} />Add a device</button>
            </div>
          {/if}
          {#if status.hasKey && !status.removed}
            <div class="row leave"><span class="grow"></span><button class="btn sm ghost" onclick={() => (leaving = true)} disabled={!!busy}>Leave this sync</button></div>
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
  {@const also = addedBy(d.id)}
  <HostsConfirm title="Revoke {d.name}?" confirmLabel="Revoke device" typeToConfirm={d.name} onconfirm={() => revoke(d)} oncancel={() => (revoking = null)}>
    <p>{d.name} stops syncing. A new sync key is made for your other devices, which switch to it on their next sync. {d.name} can't read anything synced from then on, and nothing it writes is merged.</p>
    {#if also.length}
      <button class="lr also" role="checkbox" aria-checked={revokeAdded} onclick={() => (revokeAdded = !revokeAdded)}>
        <span class="check" class:on={revokeAdded}></span>
        <span class="grow">Also revoke the {also.length === 1 ? 'device' : 'devices'} it added: {also.map((x) => x.name).join(', ')}</span>
      </button>
    {/if}
    <p>What is already on {d.name} stays there. Once every device shows the new key here (no “old key” left), change the saved passwords and rotate the private keys it had, especially if it was lost or stolen. Also stop sharing the sync folder with it.</p>
  </HostsConfirm>
{/if}

{#if leaving}
  <HostsConfirm title="Leave this sync?" confirmLabel="Leave" onconfirm={leave} oncancel={() => (leaving = false)}>
    <p>This device stops syncing and its encrypted files are deleted from the sync folder. Everything synced so far stays on this device, and your other devices keep what they have.</p>
    <p>To sync again, join from a device that syncs (Add a device there).</p>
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
  .wait { gap: 10px; align-items: flex-start; }
  .leave { margin-top: 8px; }
  .fpr { display: block; font-size: 11px; color: var(--muted); }
  .fpr code { font: 11px var(--mono); }
  .lr.also { width: 100%; background: none; border: 1px solid var(--line2); border-radius: var(--rad-s); color: var(--fg); text-align: left; cursor: pointer; margin: 4px 0 8px; }
  .wait .spinner { margin-top: 2px; flex: none; }
  .kl { border: 1px solid var(--line); border-radius: var(--rad-s); max-height: 340px; overflow: auto; }
  .kl .lr { width: 100%; background: none; border: none; border-bottom: 1px solid var(--line2); color: var(--fg); text-align: left; cursor: pointer; }
</style>
