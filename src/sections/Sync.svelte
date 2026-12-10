<script lang="ts">
  // Optional end-to-end encrypted sync through a folder the user already syncs, plus devices and pairing.
  import { onMount } from 'svelte';
  import { SvelteSet } from 'svelte/reactivity';
  import Icon from '../components/Icon.svelte';
  import Modal from '../components/Modal.svelte';
  import { api, errorMessage, pickFile } from '../lib/api';
  import { fmtList, t } from '../lib/i18n.svelte';
  import { fmtAgo, store } from '../lib/state.svelte';
  import type * as T from '../lib/types';
  import HostsConfirm from './parts/HostsConfirm.svelte';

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
      store.error(t('sync.errorTitle'), e);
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
        store.toast('info', t('sync.offToast'), t('sync.offToastDetail'));
      } else {
        let folder = cfg.folderPath;
        if (!folder) {
          folder = await pickFile({ directory: true, title: t('sync.pickFolder') });
          if (!folder) return;
        }
        status = await api.syncConfigure(true, folder, cfg.what);
        offerRemove = false;
        store.toast('success', t('sync.onToast'), t('sync.onToastDetail', { folder }));
      }
      await refreshSettings();
    });

  const changeFolder = () =>
    act('folder', async () => {
      if (!cfg) return;
      const folder = await pickFile({ directory: true, title: t('sync.pickSyncFolder'), defaultPath: cfg.folderPath ?? undefined });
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
      store.toast('success', changed ? t('sync.synced') : t('sync.upToDate'), changed ? t('sync.syncedDetail', { added: r.added, updated: r.updated, deleted: r.deleted }) : undefined);
      if (r.warning) store.toast('warning', t('sync.devicesSkipped'), r.warning);
      await load();
      await refreshSettings();
    });

  // The code, and the check of the device that asks to join, happen in the Watermelon
  // (secure) window: nothing here ever holds the code.
  const addDevice = () =>
    act('pair', async () => {
      const r = await api.syncPair();
      store.toast('success', t('sync.deviceAdded', { name: r.name }), t('sync.deviceAddedDetail'));
      await load();
    });

  const removeOwnFile = () =>
    act('remove', async () => {
      const removed = await api.syncRemoveSnapshot();
      offerRemove = false;
      store.toast('success', removed ? t('sync.fileDeleted') : t('sync.noFile'), removed ? t('sync.fileDeletedDetail') : undefined);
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
      store.toast('success', also.length ? t('sync.revokedWithAdded', { name: d.name, count: also.length }) : t('sync.revoked', { name: d.name }), t('sync.revokedDetail'));
      revoking = null;
      await load();
    } catch (e) {
      store.error(t('sync.revokeFailed'), e);
    }
  }

  const leave = () =>
    act('leave', async () => {
      await api.syncLeave();
      leaving = false;
      store.toast('info', t('sync.left'), t('sync.leftDetail'));
      await load();
      await refreshSettings();
    });

  const pickJoinFolder = async () => {
    const f = await pickFile({ directory: true, title: t('sync.pickJoinFolder') });
    if (f) joinFolder = f;
  };

  // The code is typed in the Watermelon window, which then shows this device's code to
  // compare with the other device.
  const join = () =>
    act('join', async () => {
      if (!joinFolder) return;
      const r = await api.syncJoin(joinFolder);
      store.toast('success', t('sync.joined'), t('sync.joinedDetail', { added: r.added, updated: r.updated }));
      if (r.warning) store.toast('warning', t('sync.devicesSkipped'), r.warning);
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

  // label and sub are getters, so they follow the UI language
  const WHAT: { k: 'hosts' | 'identities' | 'snippets' | 'settings' | 'history'; label: string; sub: string }[] = [
    { k: 'hosts', get label() { return t('sync.what.hosts.label'); }, get sub() { return t('sync.what.hosts.sub'); } },
    { k: 'identities', get label() { return t('sync.what.identities.label'); }, get sub() { return t('sync.what.identities.sub'); } },
    { k: 'snippets', get label() { return t('sync.what.snippets.label'); }, sub: '' },
    { k: 'settings', get label() { return t('sync.what.settings.label'); }, get sub() { return t('sync.what.settings.sub'); } },
    { k: 'history', get label() { return t('sync.what.history.label'); }, get sub() { return t('sync.what.history.sub'); } },
  ];
</script>

<div class="page">
  <div class="page-h">
    <h1>{t('sync.title')}</h1>
    <span class="sub">{t('sync.sub')}</span>
    <div class="acts">
      {#if enabled}
        <button class="btn" onclick={syncNow} disabled={!!busy}>{#if busy === 'now'}<span class="spinner"></span>{:else}<Icon name="sync" size={15} />{/if}{t('sync.syncNow')}</button>
      {/if}
      <span class="mut lbl">{t('sync.toggle')}</span>
      <button class="toggle" class:on={enabled} role="switch" aria-checked={enabled} aria-label={t('sync.toggle')} onclick={toggleSync} disabled={!status || !!busy}></button>
    </div>
  </div>

  {#if loading && !status}
    <div class="row mut"><span class="spinner"></span>{t('sync.reading')}</div>
  {:else if loadError}
    <div class="banner err"><Icon name="alert" /><span class="grow">{loadError}</span><button class="btn sm" onclick={load}>{t('common.actions.retry')}</button></div>
  {:else if status && cfg && what}
    {#if enabled}
      <div class="banner ok">
        <Icon name="lock" />
        <span>{cfg.lastSync ? t('sync.on.encryptedLast', { ago: fmtAgo(cfg.lastSync) }) : t('sync.on.encryptedNever')}</span>
      </div>
      {#if status.removed}
        <div class="banner warn">
          <Icon name="alert" />
          <span class="grow">{status.removedBy ? t('sync.on.removedBy', { name: status.removedBy }) : t('sync.on.removedByUnknown')}</span>
          <button class="btn sm" onclick={() => (leaving = true)} disabled={!!busy}>{t('sync.on.leave')}</button>
        </div>
      {:else if status.waiting}
        <div class="banner warn"><Icon name="alert" /><span>{t('sync.on.waiting')}</span></div>
      {:else if !status.hasKey}
        <div class="banner warn"><Icon name="alert" />{t('sync.on.noKey')}</div>
      {/if}
    {:else}
      <div class="banner">
        <Icon name="shield" class="acc" />
        <span>{t('sync.off.intro')}</span>
      </div>
      {#if offerRemove}
        <div class="banner">
          <Icon name="trash" />
          <span class="grow">{t('sync.off.removeOffer')}</span>
          <button class="btn sm" onclick={removeOwnFile} disabled={!!busy}>{#if busy === 'remove'}<span class="spinner"></span>{/if}{t('sync.off.deleteIt')}</button>
          <button class="btn sm ghost" onclick={() => (offerRemove = false)}>{t('sync.off.keepIt')}</button>
        </div>
      {/if}
    {/if}

    <div class="cols">
      <div class="col c1">
        <div class="card">
          <div class="hd">{t('sync.where.title')}</div>
          <div class="radio on">
            <span class="rd"></span>
            <div class="grow">
              <b>{t('sync.where.folder')}</b>
              <small>{t('sync.where.folderHint')}</small>
              <div class="row fp"><code class="selectable ellipsis">{cfg.folderPath ?? t('sync.where.noFolder')}</code><button class="btn sm" onclick={changeFolder} disabled={!!busy}>{cfg.folderPath ? t('sync.where.change') : t('common.actions.choose')}</button></div>
            </div>
          </div>
          {#each [[t('sync.where.server'), t('sync.where.serverHint')], [t('sync.where.git'), t('sync.where.gitHint')], [t('sync.where.webdav'), t('sync.where.webdavHint')]] as [name, sub] (name)}
            <div class="radio dis" aria-disabled="true">
              <span class="rd"></span>
              <div class="grow"><b>{name}</b><small>{sub}</small></div>
              <span class="chip off">{t('sync.where.later')}</span>
            </div>
          {/each}
        </div>

        {#if !enabled || !status.hasKey}
          <div class="card">
            <div class="hd">{t('sync.join.title')}</div>
            <div class="bd">
              <p class="mut">{t('sync.join.intro')}</p>
              <div class="field">
                <span class="label">{t('sync.join.folder')}</span>
                <div class="row"><code class="grow ellipsis selectable fpj">{joinFolder ?? t('sync.join.notChosen')}</code><button class="btn sm" onclick={pickJoinFolder} disabled={!!busy}><Icon name="folder" size={13} />{t('common.actions.choose')}</button></div>
              </div>
              {#if busy === 'join'}
                <div class="row mut wait"><span class="spinner"></span><span>{t('sync.join.waiting')}</span></div>
              {/if}
              <div class="row"><span class="grow"></span><button class="btn pri" onclick={join} disabled={!joinFolder || !!busy}>{#if busy === 'join'}<span class="spinner"></span>{/if}{t('sync.join.button')}</button></div>
            </div>
          </div>
        {/if}
      </div>

      <div class="card c2">
        <div class="hd">{t('sync.what.title')}</div>
        {#each WHAT as w (w.k)}
          <div class="opt">
            <div class="t"><b>{w.label}</b>{#if w.sub}<small>{w.sub}</small>{/if}</div>
            <button class="toggle" class:on={what[w.k]} role="switch" aria-checked={what[w.k]} aria-label={w.label} disabled={!!busy} onclick={() => setWhat({ [w.k]: !what[w.k] })}></button>
          </div>
          {#if w.k === 'identities'}
            <div class="opt">
              <div class="t"><b>{t('sync.what.privateKeys')}</b><small>{t('sync.what.privateKeysHint', { synced: syncedKeys, total: store.keys.length })}</small></div>
              <button class="btn sm" onclick={openKeys} disabled={!store.keys.length}>{t('common.actions.choose')}</button>
            </div>
          {/if}
        {/each}
      </div>

      <div class="card c3">
        <div class="hd">{t('sync.devices.title')}<span class="mut">· {devices.filter((d) => !d.revoked).length}</span></div>
        <div class="list scroll">
          {#each devices as d (d.id)}
            {@const me = d.id === status.thisDevice}
            <div class="lr" class:rev={d.revoked}>
              <Icon name={me ? 'home' : 'monitor'} class={me ? 'acc' : ''} />
              <div class="grow">
                {#if me && renaming}
                  <input class="input nm" bind:value={newName} aria-label={t('sync.devices.nameLabel')} onkeydown={(e) => { if (e.key === 'Enter') saveName(); if (e.key === 'Escape') { e.stopPropagation(); renaming = false; } }} />
                {:else}
                  <b>{d.name}</b>
                {/if}
                <small>{platformName(d.platform)} · Watermelon {d.appVersion}{me ? '' : ` · ${d.revoked ? t('sync.devices.revoked') : t('sync.devices.seen', { ago: fmtAgo(d.lastSeen) })}`}</small>
                {#if !d.revoked && (me ? status.fingerprint : d.fingerprint)}
                  <small class="fpr" title={t('sync.devices.fingerprintTitle')}><code class="selectable">{me ? status.fingerprint : d.fingerprint}</code>{#if nameOf(d.addedBy)} · {t('sync.devices.addedBy', { name: nameOf(d.addedBy) })}{/if}</small>
                {/if}
              </div>
              {#if me}
                <span class="chip ok">{t('sync.devices.thisDevice')}</span>
                {#if renaming}
                  <button class="btn sm pri" onclick={saveName}>{t('common.actions.save')}</button>
                {:else}
                  <button class="btn sm ghost" onclick={() => { newName = d.name; renaming = true; }}>{t('common.actions.rename')}</button>
                {/if}
              {:else if d.revoked}
                <span class="chip off">{t('sync.devices.revoked')}</span>
              {:else}
                {#if oldKey(d)}<span class="chip warn" title={t('sync.devices.oldKeyTitle')}>{t('sync.devices.oldKey')}</span>{:else if stale(d)}<span class="chip warn">{t('sync.devices.stale')}</span>{/if}
                <button class="btn sm ghost danger" onclick={() => startRevoke(d)}>{t('sync.devices.revoke')}</button>
              {/if}
            </div>
          {:else}
            <div class="empty"><p>{t('sync.devices.onlyThis')}</p></div>
          {/each}
        </div>
        <div class="add">
          {#if busy === 'pair'}
            <div class="row wait">
              <span class="spinner"></span>
              <div class="grow"><b>{t('sync.devices.pairWaiting')}</b><small class="mut">{t('sync.devices.pairWaitingHint')}</small></div>
            </div>
          {:else}
            <div class="row">
              <div class="grow"><b>{t('sync.devices.add')}</b><small class="mut">{enabled ? t('sync.devices.addHint') : t('sync.devices.addOff')}</small></div>
              <button class="btn sm" onclick={addDevice} disabled={!enabled || status.removed || !!busy}><Icon name="plus" size={13} />{t('sync.devices.add')}</button>
            </div>
          {/if}
          {#if status.hasKey && !status.removed}
            <div class="row leave"><span class="grow"></span><button class="btn sm ghost" onclick={() => (leaving = true)} disabled={!!busy}>{t('sync.on.leave')}</button></div>
          {/if}
        </div>
      </div>
    </div>
  {/if}
</div>

{#if choosingKeys}
  <Modal title={t('sync.keys.title')} icon="key" width={520} onclose={() => (choosingKeys = false)}>
    <p class="mut">{t('sync.keys.intro')}</p>
    <div class="list kl">
      {#each store.keys as k (k.id)}
        <button class="lr" role="checkbox" aria-checked={keyPick.has(k.id)} onclick={() => (keyPick.has(k.id) ? keyPick.delete(k.id) : keyPick.add(k.id))}>
          <span class="check" class:on={keyPick.has(k.id)}></span>
          <Icon name="key" />
          <div class="grow"><b>{k.name}</b><small>{k.label} · {k.hasPassphrase ? t('sync.keys.passphraseSet') : t('sync.keys.noPassphrase')}</small></div>
          {#if !k.hasPassphrase}<span class="chip warn" title={t('sync.keys.noPassphraseTitle')}>{t('sync.keys.noPassphrase')}</span>{/if}
        </button>
      {/each}
    </div>
    {#snippet footer()}
      <span class="mut">{t('sync.keys.selected', { count: keyPick.size })}</span>
      <span class="grow"></span>
      <button class="btn" onclick={() => (choosingKeys = false)}>{t('common.actions.cancel')}</button>
      <button class="btn pri" onclick={() => { setWhat({ keys: [...keyPick] }); choosingKeys = false; }}>{t('common.actions.save')}</button>
    {/snippet}
  </Modal>
{/if}

{#if revoking}
  {@const d = revoking}
  {@const also = addedBy(d.id)}
  <HostsConfirm title={t('sync.revokeDialog.title', { name: d.name })} confirmLabel={t('sync.revokeDialog.confirm')} typeToConfirm={d.name} onconfirm={() => revoke(d)} oncancel={() => (revoking = null)}>
    <p>{t('sync.revokeDialog.body', { name: d.name })}</p>
    {#if also.length}
      <button class="lr also" role="checkbox" aria-checked={revokeAdded} onclick={() => (revokeAdded = !revokeAdded)}>
        <span class="check" class:on={revokeAdded}></span>
        <span class="grow">{t('sync.revokeDialog.also', { count: also.length, list: fmtList(also.map((x) => x.name)) })}</span>
      </button>
    {/if}
    <p>{t('sync.revokeDialog.after', { name: d.name })}</p>
  </HostsConfirm>
{/if}

{#if leaving}
  <HostsConfirm title={t('sync.leaveDialog.title')} confirmLabel={t('sync.leaveDialog.confirm')} onconfirm={leave} oncancel={() => (leaving = false)}>
    <p>{t('sync.leaveDialog.body')}</p>
    <p>{t('sync.leaveDialog.again')}</p>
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
