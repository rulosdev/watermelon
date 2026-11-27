<script lang="ts">
  // Transfer queue, history and throughput. Live data comes from store.transfers.
  import { onMount, tick } from 'svelte';
  import Icon from '../components/Icon.svelte';
  import Modal from '../components/Modal.svelte';
  import Sparkline from '../components/Sparkline.svelte';
  import { api, isTauri, pickFiles, revealPath } from '../lib/api';
  import { profileKey, store, fmtBytes, fmtRate, fmtDuration, fmtAgo } from '../lib/state.svelte';
  import type { TransferInfo, TransferRequest } from '../lib/types';
  import { baseName, joinPath, shownName } from './parts/SftpFiles';
  import { fadeOut, flip, riseIn } from '../lib/motion';

  const SAMPLES = 120;
  /** The backend tries a file 5 times: the first attempt and up to 4 retries. */
  const MAX_RETRIES = 4;
  const LIMITS = [0, 512, 1024, 2048, 5120, 10240, 25600, 51200, 102400];

  let speed = $state.raw<number[]>([0, 0]);
  let activeS = $state.raw<number[]>([0, 0]);
  let queuedS = $state.raw<number[]>([0, 0]);
  let movedS = $state.raw<number[]>([0, 0]);

  type Conflict = NonNullable<TransferRequest['conflict']>;
  let nt = $state<{ files: string[]; hostId: string; dest: string; conflict: Conflict; busy: boolean } | null>(null);

  const isLive = (t: TransferInfo) => t.state === 'running' || t.state === 'queued' || t.state === 'paused';

  const queue = $derived(
    store.transfers
      .filter(isLive)
      .sort((a, b) => rank(a) - rank(b) || (a.startedAt ?? 0) - (b.startedAt ?? 0)),
  );
  const history = $derived(
    store.transfers.filter((t) => !isLive(t)).sort((a, b) => (b.finishedAt ?? b.startedAt ?? 0) - (a.finishedAt ?? a.startedAt ?? 0)),
  );
  const counts = $derived.by(() => {
    let running = 0;
    let queued = 0;
    let paused = 0;
    let now = 0;
    for (const t of store.transfers) {
      if (t.state === 'running') {
        running++;
        now += t.speedBps;
      } else if (t.state === 'queued') queued++;
      else if (t.state === 'paused') paused++;
    }
    return { running, queued, paused, now };
  });
  const movedToday = $derived.by(() => {
    const start = new Date();
    start.setHours(0, 0, 0, 0);
    const t0 = start.getTime();
    let sum = 0;
    for (const t of store.transfers) if (t.state === 'done' && (t.finishedAt ?? 0) >= t0) sum += t.bytesDone;
    return sum;
  });
  const avgSpeed = $derived.by(() => {
    const live = speed.filter((v) => v > 0);
    if (live.length) return live.reduce((a, b) => a + b, 0) / live.length;
    let bytes = 0;
    let ms = 0;
    for (const t of store.transfers) {
      if (t.state === 'done' && t.startedAt && t.finishedAt && t.finishedAt > t.startedAt) {
        bytes += t.bytesDone;
        ms += t.finishedAt - t.startedAt;
      }
    }
    return ms ? (bytes / ms) * 1000 : 0;
  });
  const peak = $derived(Math.max(0, ...speed));
  const limit = $derived(store.settings?.transfers.bandwidthLimitKbps ?? 0);
  const parallel = $derived(store.settings?.transfers.parallelFiles ?? 4);
  const hosts = $derived([...store.library.hosts].filter((h) => !h.archived).sort((a, b) => Number(store.conn[b.id]?.state === 'connected') - Number(store.conn[a.id]?.state === 'connected') || a.label.localeCompare(b.label)));

  function rank(t: TransferInfo): number {
    return t.state === 'running' ? 0 : t.state === 'paused' ? 1 : 2;
  }

  function push(arr: number[], v: number): number[] {
    const next = arr.length >= SAMPLES ? arr.slice(arr.length - SAMPLES + 1) : arr.slice();
    next.push(v);
    return next;
  }

  function sample() {
    const c = counts;
    speed = push(speed, c.now);
    activeS = push(activeS, c.running);
    queuedS = push(queuedS, c.queued + c.paused);
    movedS = push(movedS, movedToday);
  }

  onMount(() => {
    sample();
    const t = setInterval(sample, 1000);
    return () => clearInterval(t);
  });

  // ------------------------------------------------------------ helpers

  function split(rate: number): [string, string] {
    const s = fmtRate(rate);
    const i = s.indexOf(' ');
    return i > 0 ? [s.slice(0, i), s.slice(i + 1)] : [s, ''];
  }

  function splitBytes(n: number): [string, string] {
    const s = fmtBytes(n);
    const i = s.indexOf(' ');
    return i > 0 ? [s.slice(0, i), s.slice(i + 1)] : [s, ''];
  }

  function pct(t: TransferInfo): number {
    if (t.state === 'done') return 100;
    return t.bytesTotal ? Math.min(100, (t.bytesDone / t.bytesTotal) * 100) : 0;
  }

  /** Paths come from servers: control, bidi and invisible characters are shown escaped. */
  function route(t: TransferInfo): string {
    const [src, dst] = [shownName(t.source), shownName(t.dest)];
    if (t.direction === 'upload') return `${src} → ${t.hostLabel}:${dst}`;
    if (t.direction === 'download') return `${t.hostLabel}:${src} → ${dst}`;
    return `${t.hostLabel}:${src} → ${t.destHostLabel ?? 'the server'}:${dst}`;
  }

  function dirIcon(t: TransferInfo): string {
    return t.direction === 'upload' ? 'upload' : t.direction === 'download' ? 'download' : 'swap';
  }

  /** "retry n/4", as the backend counts it (it writes the count into the error). */
  function retryLabel(t: TransferInfo): string {
    const m = /retry (\d+)\/(\d+)/.exec(t.error ?? '');
    if (m) return `retry ${m[1]}/${m[2]}`;
    return `retry ${Math.min(Math.max(t.attempts, 1), MAX_RETRIES)}/${MAX_RETRIES}`;
  }

  /** The error without the retry counter the badge already shows. */
  function errorText(t: TransferInfo): string | undefined {
    return t.error ? t.error.replace(/\s*[—-]\s*retry \d+\/\d+\s*$/, '') : undefined;
  }

  /** Where a finished transfer can be looked at: the server folder, or the local file. */
  function destination(t: TransferInfo): { label: string; icon: string; run: () => void } | null {
    if (t.state !== 'done') return null;
    if (t.direction === 'upload') return { label: `Open ${shownName(t.dest)} on ${t.hostLabel}`, icon: 'folderOpen', run: () => store.openSftp(t.hostId, t.dest) };
    if (t.direction === 'remote' && t.destHostId) return { label: `Open ${shownName(t.dest)} on ${t.destHostLabel ?? 'the server'}`, icon: 'folderOpen', run: () => store.openSftp(t.destHostId!, t.dest) };
    if (t.direction === 'download' && isTauri) {
      const p = joinPath(t.dest, t.name);
      return { label: 'Show in folder', icon: 'folderOpen', run: () => revealPath(p).catch((e) => store.error('Could not open the folder', e)) };
    }
    return null;
  }

  function took(t: TransferInfo): string {
    if (!t.startedAt || !t.finishedAt) return '';
    return fmtDuration(Math.max(0.1, (t.finishedAt - t.startedAt) / 1000)).replace(/^0 s$/, '< 1 s');
  }

  function limitLabel(kbps: number): string {
    return kbps ? fmtRate(kbps * 1024) : 'No limit';
  }

  async function reloadList() {
    try {
      store.transfers = await api.transfersList();
    } catch (e) {
      store.error('Could not refresh transfers', e);
    }
  }

  async function act(fn: () => Promise<unknown>, what: string) {
    try {
      await fn();
    } catch (e) {
      store.error(what, e);
    }
  }

  async function retry(t: TransferInfo) {
    await act(() => api.transferRetry(t.id), 'Could not retry');
    await reloadList();
  }

  async function cancel(t: TransferInfo) {
    if (t.bytesTotal > 100 * 1024 * 1024 && t.bytesDone > 0 && !(await store.confirm(`Cancel ${shownName(t.name)}?`, `${fmtBytes(t.bytesDone)} of ${fmtBytes(t.bytesTotal)} are done.`, 'Cancel transfer', true))) return;
    await act(() => api.transferCancel(t.id), 'Could not cancel');
  }

  async function pauseAll() {
    await act(() => api.transfersPauseAll(), 'Could not pause');
    store.toast('info', 'Transfers paused', 'Resume them from the queue, or all at once with Resume all.');
  }

  async function resumeAll() {
    const paused = store.transfers.filter((t) => t.state === 'paused');
    const results = await Promise.allSettled(paused.map((t) => api.transferResume(t.id)));
    const failed = results.filter((r) => r.status === 'rejected').length;
    if (failed) store.toast('error', `${failed} transfer${failed === 1 ? '' : 's'} could not resume`);
  }

  async function clearFinished() {
    await act(() => api.transfersClear(), 'Could not clear the history');
    await reloadList();
  }

  async function setLimit(v: string) {
    let kbps: number;
    if (v === 'custom') {
      const r = await store.ask({ title: 'Bandwidth limit', message: 'Megabytes per second for all transfers together. 0 removes the limit.', input: limit ? String(+(limit / 1024).toFixed(2)) : '', placeholder: 'e.g. 20', confirm: 'Set limit' });
      if (r === null) return;
      const mb = Number(r.replace(',', '.'));
      if (!Number.isFinite(mb) || mb < 0) {
        store.toast('error', 'Enter a number of megabytes per second');
        return;
      }
      kbps = Math.round(mb * 1024);
    } else kbps = Number(v);
    await store.patchSettings((s) => {
      s.transfers.bandwidthLimitKbps = kbps;
    });
  }

  async function onLimit(el: HTMLSelectElement) {
    await setLimit(el.value);
    await tick();
    el.value = LIMITS.includes(limit) ? String(limit) : 'current';
  }

  // ------------------------------------------------------------ new transfer

  function lastDir(hostId: string): string {
    try {
      return localStorage.getItem(profileKey(`lastDir.${hostId}`)) ?? '';
    } catch {
      return '';
    }
  }

  function newTransfer() {
    const connected = hosts.find((h) => store.conn[h.id]?.state === 'connected');
    const hostId = connected?.id ?? hosts[0]?.id ?? '';
    nt = { files: [], hostId, dest: hostId ? lastDir(hostId) : '', conflict: store.settings?.transfers.conflictDefault ?? 'ask', busy: false };
  }

  async function addFiles(directory: boolean) {
    const n = nt;
    if (!n) return;
    const picked = await pickFiles({ title: directory ? 'Folders to upload' : 'Files to upload', directory });
    if (picked.length) n.files = [...new Set([...n.files, ...picked])];
  }

  async function startNew() {
    const n = nt;
    if (!n || !n.files.length || !n.hostId || n.busy) return;
    n.busy = true;
    try {
      const dest = n.dest.trim() || (await api.sftpHome(n.hostId));
      await api.transferStart({ hostId: n.hostId, direction: 'upload', sources: [...n.files], destDir: dest, conflict: n.conflict });
      const h = store.hostById(n.hostId);
      store.toast('info', n.files.length === 1 ? `Uploading ${shownName(baseName(n.files[0]))}` : `Uploading ${n.files.length} items`, `To ${h?.label ?? 'the server'}: ${dest}`);
      nt = null;
    } catch (e) {
      store.error('The upload could not start', e);
      n.busy = false;
    }
  }
</script>

<div class="page">
  <div class="page-h">
    <h1>Transfers</h1>
    <span class="sub">{counts.running ? `${fmtRate(counts.now)} right now` : counts.queued + counts.paused ? 'Waiting' : 'Idle'}</span>
    <div class="acts">
      <label class="lim" title="Bandwidth limit for all transfers">
        <Icon name="filter" size={13} />
        <select class="input" value={LIMITS.includes(limit) ? String(limit) : 'current'} onchange={(e) => onLimit(e.currentTarget)} aria-label="Bandwidth limit">
          {#each LIMITS as l (l)}<option value={String(l)}>{l ? `Limit: ${limitLabel(l)}` : 'Limit: none'}</option>{/each}
          {#if !LIMITS.includes(limit)}<option value="current">Limit: {limitLabel(limit)}</option>{/if}
          <option value="custom">Custom…</option>
        </select>
      </label>
      <button class="btn" onclick={pauseAll} disabled={!counts.running && !counts.queued}><Icon name="pause" size={14} />Pause all</button>
      <button class="btn" onclick={resumeAll} disabled={!counts.paused}><Icon name="play" size={14} />Resume all{counts.paused ? ` (${counts.paused})` : ''}</button>
      <button class="btn" onclick={clearFinished} disabled={!history.length}><Icon name="trash" size={14} />Clear finished</button>
      <button class="btn pri" onclick={newTransfer}><Icon name="plus" size={14} />New transfer</button>
    </div>
  </div>

  <div class="tiles">
    <div class="card tile">
      <span class="lbl">Active</span>
      <span class="val">{counts.running}</span>
      <Sparkline values={activeS} />
    </div>
    <div class="card tile">
      <span class="lbl">Queued</span>
      <span class="val">{counts.queued + counts.paused}{#if counts.paused}<small>{counts.paused} paused</small>{/if}</span>
      <Sparkline values={queuedS} />
    </div>
    <div class="card tile">
      <span class="lbl">Moved today</span>
      <span class="val">{splitBytes(movedToday)[0]} <small>{splitBytes(movedToday)[1]}</small></span>
      <Sparkline values={movedS} />
    </div>
    <div class="card tile">
      <span class="lbl">Average speed</span>
      <span class="val">{avgSpeed ? split(avgSpeed)[0] : '—'} <small>{avgSpeed ? split(avgSpeed)[1] : ''}</small></span>
      <Sparkline values={speed} />
    </div>
  </div>

  <div class="mid">
    <div class="card thr">
      <div class="hd">Throughput<span class="mut">· last 2 minutes</span><span class="grow"></span><span class="mut">{peak ? `peak ${fmtRate(peak)}` : ''}</span></div>
      <div class="chart">
        <Sparkline values={speed} height={118} />
        {#if !peak}<span class="idle mut">Nothing moving right now</span>{/if}
      </div>
    </div>
    <div class="card hist">
      <div class="hd">History<span class="grow"></span><span class="mut">{history.length ? `${history.length} finished` : ''}</span></div>
      <div class="list scroll">
        {#each history as t (t.id)}
          <div class="lr" in:riseIn animate:flip>
            {#if t.state === 'done'}
              <Icon name="check" size={15} class="okc" />
            {:else if t.state === 'failed'}
              <Icon name="alert" size={15} class="badc" />
            {:else}
              <Icon name="minus" size={15} class="mut" />
            {/if}
            <div class="grow">
              <b>{shownName(t.name)}{t.filesTotal > 1 ? ` (${t.filesTotal.toLocaleString()} files)` : ''}</b>
              {#if t.state === 'failed' && t.error}
                <small class="errt" title={t.error}>{t.error}</small>
              {:else}
                <small>{t.direction === 'upload' ? '→' : t.direction === 'download' ? '←' : '⇄'} {t.hostLabel} · {fmtBytes(t.state === 'done' ? t.bytesTotal : t.bytesDone)}{t.state === 'cancelled' ? ' · cancelled' : ''} · {fmtAgo(t.finishedAt)}</small>
              {/if}
            </div>
            {#if t.checksumOk === true}<span class="chip ok" title="SHA-256 matched on both sides">checksum ok</span>{/if}
            {#if t.checksumOk === false}<span class="chip">checksum mismatch</span>{/if}
            {#if t.state === 'done'}
              {@const d = destination(t)}
              <span class="mut nowrap took">{took(t)}</span>
              {#if d}
                <button class="iconbtn" title={d.label} aria-label={d.label} onclick={d.run}><Icon name={d.icon} size={14} /></button>
              {/if}
            {:else}
              <button class="btn sm" onclick={() => retry(t)}><Icon name="refresh" size={13} />Retry</button>
            {/if}
          </div>
        {:else}
          <div class="empty small"><p>Finished transfers show up here.</p></div>
        {/each}
      </div>
    </div>
  </div>

  <div class="card queue">
    <div class="hd">
      Queue<span class="mut">· {counts.running} active · {counts.queued} queued{counts.paused ? ` · ${counts.paused} paused` : ''} · {parallel} in parallel</span>
      <span class="grow"></span>
      {#if limit}<span class="chip warn"><Icon name="filter" size={11} />{limitLabel(limit)}</span>{/if}
    </div>
    <div class="scroll qlist">
      {#each queue as t (t.id)}
        {@const retrying = !!t.error && t.state !== 'paused'}
        <div class="q" class:retry={retrying} class:paused={t.state === 'paused'} in:riseIn out:fadeOut animate:flip>
          <span class="qi" class:warnc={retrying}><Icon name={retrying ? 'sync' : dirIcon(t)} size={15} /></span>
          <div class="n">
            {shownName(t.name)}{#if t.filesTotal > 1}<span class="mut"> · {t.filesDone.toLocaleString()}/{t.filesTotal.toLocaleString()} files</span>{/if}
            <small title={route(t)}>{route(t)}</small>
          </div>
          <div class="pw" title="{fmtBytes(t.bytesDone)} of {fmtBytes(t.bytesTotal)}">
            <div class="pb" class:warn={retrying || t.state === 'paused'}><i style="width:{pct(t).toFixed(1)}%"></i></div>
            <span class="pp">{pct(t).toFixed(0)}%</span>
          </div>
          <span class="st" title={errorText(t)}>
            {#if retrying}<span class="warnc">{retryLabel(t)}</span>{:else if t.state === 'paused'}<span>paused</span>{:else if t.state === 'queued'}<span>queued</span>{:else if !t.speedBps}<span>starting…</span>{/if}
            {#if t.speedBps > 0}<span class="spd" class:sub={retrying || t.state !== 'running'}>{fmtRate(t.speedBps)}</span>{/if}
          </span>
          <span class="nowrap">{t.state === 'running' && t.etaSecs != null ? fmtDuration(t.etaSecs) : '—'}</span>
          <span class="qa">
            {#if t.state === 'paused'}
              <button class="iconbtn" title="Resume" onclick={() => act(() => api.transferResume(t.id), 'Could not resume')}><Icon name="play" size={14} /></button>
            {:else}
              <button class="iconbtn" title="Pause" onclick={() => act(() => api.transferPause(t.id), 'Could not pause')}><Icon name="pause" size={14} /></button>
            {/if}
            <button class="iconbtn" title="Cancel" onclick={() => cancel(t)}><Icon name="x" size={14} /></button>
          </span>
        </div>
      {:else}
        <div class="empty">
          <Icon name="swap" size={26} />
          <h3>No transfers in the queue</h3>
          <p>Drag files between panes in a Files tab, or start one here. Transfers keep running after their tab closes.</p>
          <button class="btn pri" onclick={newTransfer}><Icon name="plus" size={14} />New transfer</button>
        </div>
      {/each}
    </div>
  </div>
</div>

{#if nt}
  {@const n = nt}
  <Modal title="New upload" icon="upload" width={600} onclose={() => (nt = null)}>
    <div class="field">
      <span class="label">From this computer</span>
      {#if n.files.length}
        <div class="card files">
          <div class="list scroll">
            {#each n.files as f (f)}
              <div class="lr">
                <Icon name="file" size={14} />
                <span class="grow mono ellipsis fp" title={f}>{f}</span>
                <button class="iconbtn" title="Remove" onclick={() => (n.files = n.files.filter((x) => x !== f))}><Icon name="x" size={13} /></button>
              </div>
            {/each}
          </div>
        </div>
      {/if}
      <div class="row">
        <button class="btn" onclick={() => addFiles(false)}><Icon name="file" size={14} />Add files…</button>
        <button class="btn" onclick={() => addFiles(true)}><Icon name="folder" size={14} />Add folders…</button>
        <span class="mut">{n.files.length ? `${n.files.length} selected` : 'Nothing selected yet'}</span>
      </div>
    </div>
    <div class="grid2">
      <div class="field">
        <label for="wm-nt-host">To server</label>
        <select id="wm-nt-host" class="input" bind:value={n.hostId} onchange={() => (n.dest = lastDir(n.hostId))}>
          {#each hosts as h (h.id)}<option value={h.id}>{h.label}{store.conn[h.id]?.state === 'connected' ? ' · connected' : ''}</option>{/each}
        </select>
      </div>
      <div class="field">
        <label for="wm-nt-conf">If a file already exists</label>
        <select id="wm-nt-conf" class="input" bind:value={n.conflict}>
          <option value="ask">Ask me</option>
          <option value="overwrite">Replace it</option>
          <option value="skip">Skip it</option>
          <option value="rename">Keep both (rename)</option>
          <option value="newer">Replace only if older</option>
        </select>
      </div>
    </div>
    <div class="field">
      <label for="wm-nt-dest">Folder on the server</label>
      <input id="wm-nt-dest" class="input mono" bind:value={n.dest} placeholder="Home folder" spellcheck="false" />
      <span class="hint">Leave empty for the home folder. The last folder you opened on this server is filled in.</span>
    </div>
    {#snippet footer()}
      <span class="grow"></span>
      <button class="btn" onclick={() => (nt = null)}>Cancel</button>
      <button class="btn pri" disabled={!n.files.length || !n.hostId || n.busy} onclick={startNew}>
        {#if n.busy}<span class="spinner"></span>{:else}<Icon name="upload" size={14} />{/if}Start upload
      </button>
    {/snippet}
  </Modal>
{/if}

<style>
  .lim { display: flex; align-items: center; gap: 6px; color: var(--muted); }
  .lim select { width: 160px; height: 30px; }
  .tiles { display: grid; grid-template-columns: repeat(4, minmax(0, 1fr)); gap: 12px; flex: none; }
  .tile { padding: 12px 14px; gap: 4px; }
  .tile .lbl { font-size: 10.5px; color: var(--muted); text-transform: uppercase; letter-spacing: 0.07em; font-weight: 650; }
  .tile .val { font-size: 21px; font-weight: 720; letter-spacing: -0.02em; font-variant-numeric: tabular-nums; white-space: nowrap; }
  .tile .val small { font-size: 12px; color: var(--muted); font-weight: 500; letter-spacing: 0; margin-left: 4px; }
  .mid { display: flex; gap: 14px; height: 196px; flex: none; min-height: 0; }
  .thr { flex: 1.4; }
  .hist { flex: 1; }
  .chart { flex: 1; min-height: 0; padding: 12px 12px 8px; position: relative; display: flex; align-items: flex-end; }
  .idle { position: absolute; inset: 0; display: grid; place-items: center; font-size: 12px; }
  .hist .list { flex: 1; min-height: 0; }
  .hist .lr :global(.okc) { color: var(--ok); flex: none; }
  .hist .lr :global(.badc) { color: var(--danger); flex: none; }
  .hist .lr .errt { color: var(--danger); }
  .took { font-size: 11.5px; }
  .empty.small { padding: 24px 14px; }
  .queue { flex: 1; min-height: 220px; }
  .qlist { flex: 1; min-height: 0; display: flex; flex-direction: column; }
  .q { display: grid; grid-template-columns: 20px minmax(0, 1.7fr) minmax(0, 1.2fr) 86px 58px 56px; gap: 14px; align-items: center; padding: 8px 14px; font-size: 12.5px; color: var(--muted); border-bottom: 1px solid var(--line2); }
  .q:last-child { border-bottom: none; }
  .q .qi { color: var(--accent); display: grid; place-items: center; }
  .q .n { color: var(--fg); white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
  .q .n small { display: block; color: var(--muted); font: 11px var(--mono); overflow: hidden; text-overflow: ellipsis; }
  .q .pw { display: flex; align-items: center; gap: 8px; min-width: 0; }
  .q .pb { height: 6px; }
  .q .pp { font-size: 11px; width: 30px; text-align: right; font-variant-numeric: tabular-nums; }
  .q.paused { opacity: 0.8; }
  .q .qa { display: flex; justify-content: flex-end; }
  .q .st { display: flex; flex-direction: column; line-height: 1.25; white-space: nowrap; min-width: 0; }
  .q .st .spd { font-variant-numeric: tabular-nums; }
  .q .st .spd.sub { font-size: 11px; opacity: 0.8; }
  .warnc { color: var(--warn) !important; }
  .files { max-height: 180px; }
  .files .lr { padding: 6px 8px 6px 12px; }
  .files .lr :global(svg) { color: var(--muted); flex: none; }
  .fp { font-size: 12px; }
</style>
