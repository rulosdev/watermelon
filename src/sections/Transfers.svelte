<script lang="ts">
  // Transfer queue, history and throughput. Live data comes from store.transfers.
  import { onMount, tick } from 'svelte';
  import Icon from '../components/Icon.svelte';
  import Modal from '../components/Modal.svelte';
  import Sparkline from '../components/Sparkline.svelte';
  import { api, isTauri, pickFiles, revealPath } from '../lib/api';
  import { profileKey, store, fmtBytes, fmtRate, fmtDuration, fmtAgo } from '../lib/state.svelte';
  import { fmtNumber, t } from '../lib/i18n.svelte';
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
  /** "2 active · 1 queued · 4 in parallel": separate phrases, each agreeing with its own count. */
  const queueSummary = $derived(
    [
      t('transfers.queue.active', { count: counts.running }),
      t('transfers.queue.queued', { count: counts.queued }),
      counts.paused ? t('transfers.queue.paused', { count: counts.paused }) : '',
      t('transfers.queue.parallel', { count: parallel }),
    ]
      .filter(Boolean)
      .join(' · '),
  );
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
  function route(x: TransferInfo): string {
    const [src, dst] = [shownName(x.source), shownName(x.dest)];
    if (x.direction === 'upload') return `${src} → ${x.hostLabel}:${dst}`;
    if (x.direction === 'download') return `${x.hostLabel}:${src} → ${dst}`;
    return `${x.hostLabel}:${src} → ${x.destHostLabel ?? t('transfers.theServer')}:${dst}`;
  }

  function dirIcon(t: TransferInfo): string {
    return t.direction === 'upload' ? 'upload' : t.direction === 'download' ? 'download' : 'swap';
  }

  /** "retry n/4", as the backend counts it (it writes the count into the error). */
  function retryLabel(x: TransferInfo): string {
    const m = /retry (\d+)\/(\d+)/.exec(x.error ?? '');
    if (m) return t('transfers.queue.retry', { n: Number(m[1]), max: Number(m[2]) });
    return t('transfers.queue.retry', { n: Math.min(Math.max(x.attempts, 1), MAX_RETRIES), max: MAX_RETRIES });
  }

  /** The error without the retry counter the badge already shows. */
  function errorText(t: TransferInfo): string | undefined {
    return t.error ? t.error.replace(/\s*[—-]\s*retry \d+\/\d+\s*$/, '') : undefined;
  }

  /** Where a finished transfer can be looked at: the server folder, or the local file. */
  function destination(x: TransferInfo): { label: string; icon: string; run: () => void } | null {
    if (x.state !== 'done') return null;
    if (x.direction === 'upload') return { label: t('transfers.history.openOn', { name: shownName(x.dest), host: x.hostLabel }), icon: 'folderOpen', run: () => store.openSftp(x.hostId, x.dest) };
    if (x.direction === 'remote' && x.destHostId) {
      const label = x.destHostLabel ? t('transfers.history.openOn', { name: shownName(x.dest), host: x.destHostLabel }) : t('transfers.history.openOnServer', { name: shownName(x.dest) });
      return { label, icon: 'folderOpen', run: () => store.openSftp(x.destHostId!, x.dest) };
    }
    if (x.direction === 'download' && isTauri) {
      const p = joinPath(x.dest, x.name);
      return { label: t('transfers.history.showInFolder'), icon: 'folderOpen', run: () => revealPath(p).catch((e) => store.error(t('transfers.error.openFolder'), e)) };
    }
    return null;
  }

  function took(x: TransferInfo): string {
    if (!x.startedAt || !x.finishedAt) return '';
    const secs = Math.max(0.1, (x.finishedAt - x.startedAt) / 1000);
    // fmtDuration rounds to whole seconds: under half a second would read "0 s"
    return Math.round(secs) < 1 ? t('transfers.history.underSecond') : fmtDuration(secs);
  }

  function limitLabel(kbps: number): string {
    return kbps ? fmtRate(kbps * 1024) : t('transfers.limit.none');
  }

  async function reloadList() {
    try {
      store.transfers = await api.transfersList();
    } catch (e) {
      store.error(t('transfers.error.refresh'), e);
    }
  }

  async function act(fn: () => Promise<unknown>, what: string) {
    try {
      await fn();
    } catch (e) {
      store.error(what, e);
    }
  }

  async function retry(x: TransferInfo) {
    await act(() => api.transferRetry(x.id), t('transfers.error.retry'));
    await reloadList();
  }

  async function cancel(x: TransferInfo) {
    if (x.bytesTotal > 100 * 1024 * 1024 && x.bytesDone > 0 && !(await store.confirm(t('transfers.cancel.title', { name: shownName(x.name) }), t('transfers.cancel.message', { done: fmtBytes(x.bytesDone), total: fmtBytes(x.bytesTotal) }), t('transfers.cancel.confirm'), true))) return;
    await act(() => api.transferCancel(x.id), t('transfers.error.cancel'));
  }

  async function pauseAll() {
    await act(() => api.transfersPauseAll(), t('transfers.error.pause'));
    store.toast('info', t('transfers.paused.title'), t('transfers.paused.body'));
  }

  async function resumeAll() {
    const paused = store.transfers.filter((x) => x.state === 'paused');
    const results = await Promise.allSettled(paused.map((x) => api.transferResume(x.id)));
    const failed = results.filter((r) => r.status === 'rejected').length;
    if (failed) store.toast('error', t('transfers.error.resumeSome', { count: failed }));
  }

  async function clearFinished() {
    await act(() => api.transfersClear(), t('transfers.error.clear'));
    await reloadList();
  }

  async function setLimit(v: string) {
    let kbps: number;
    if (v === 'custom') {
      const r = await store.ask({ title: t('transfers.limit.label'), message: t('transfers.limit.message'), input: limit ? fmtNumber(limit / 1024, { maximumFractionDigits: 2, useGrouping: false }) : '', placeholder: t('transfers.limit.placeholder'), confirm: t('transfers.limit.set') });
      if (r === null) return;
      const mb = Number(r.replace(',', '.'));
      if (!Number.isFinite(mb) || mb < 0) {
        store.toast('error', t('transfers.limit.invalid'));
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
    const picked = await pickFiles({ title: directory ? t('transfers.new.pickFolders') : t('transfers.new.pickFiles'), directory });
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
      store.toast('info', n.files.length === 1 ? t('transfers.new.startedOne', { name: shownName(baseName(n.files[0])) }) : t('transfers.new.startedMany', { count: n.files.length }), h ? t('transfers.new.toHost', { host: h.label, path: dest }) : t('transfers.new.toServer', { path: dest }));
      nt = null;
    } catch (e) {
      store.error(t('transfers.new.failed'), e);
      n.busy = false;
    }
  }
</script>

<div class="page">
  <div class="page-h">
    <h1>{t('transfers.title')}</h1>
    <span class="sub">{counts.running ? t('transfers.status.rate', { rate: fmtRate(counts.now) }) : counts.queued + counts.paused ? t('transfers.status.waiting') : t('transfers.status.idle')}</span>
    <div class="acts">
      <label class="lim" title={t('transfers.limit.title')}>
        <Icon name="filter" size={13} />
        <select class="input" value={LIMITS.includes(limit) ? String(limit) : 'current'} onchange={(e) => onLimit(e.currentTarget)} aria-label={t('transfers.limit.label')}>
          {#each LIMITS as l (l)}<option value={String(l)}>{l ? t('transfers.limit.option', { limit: limitLabel(l) }) : t('transfers.limit.optionNone')}</option>{/each}
          {#if !LIMITS.includes(limit)}<option value="current">{t('transfers.limit.option', { limit: limitLabel(limit) })}</option>{/if}
          <option value="custom">{t('transfers.limit.custom')}</option>
        </select>
      </label>
      <button class="btn" onclick={pauseAll} disabled={!counts.running && !counts.queued}><Icon name="pause" size={14} />{t('transfers.pauseAll')}</button>
      <button class="btn" onclick={resumeAll} disabled={!counts.paused}><Icon name="play" size={14} />{counts.paused ? t('transfers.resumeAllCount', { count: counts.paused }) : t('transfers.resumeAll')}</button>
      <button class="btn" onclick={clearFinished} disabled={!history.length}><Icon name="trash" size={14} />{t('transfers.clearFinished')}</button>
      <button class="btn pri" onclick={newTransfer}><Icon name="plus" size={14} />{t('transfers.newTransfer')}</button>
    </div>
  </div>

  <div class="tiles">
    <div class="card tile">
      <span class="lbl">{t('transfers.tiles.active')}</span>
      <span class="val">{fmtNumber(counts.running)}</span>
      <Sparkline values={activeS} />
    </div>
    <div class="card tile">
      <span class="lbl">{t('transfers.tiles.queued')}</span>
      <span class="val">{fmtNumber(counts.queued + counts.paused)}{#if counts.paused}<small>{t('transfers.tiles.paused', { count: counts.paused })}</small>{/if}</span>
      <Sparkline values={queuedS} />
    </div>
    <div class="card tile">
      <span class="lbl">{t('transfers.tiles.movedToday')}</span>
      <span class="val">{splitBytes(movedToday)[0]} <small>{splitBytes(movedToday)[1]}</small></span>
      <Sparkline values={movedS} />
    </div>
    <div class="card tile">
      <span class="lbl">{t('transfers.tiles.avgSpeed')}</span>
      <span class="val">{avgSpeed ? split(avgSpeed)[0] : '—'} <small>{avgSpeed ? split(avgSpeed)[1] : ''}</small></span>
      <Sparkline values={speed} />
    </div>
  </div>

  <div class="mid">
    <div class="card thr">
      <div class="hd">{t('transfers.throughput.title')}<span class="mut">{t('transfers.throughput.window')}</span><span class="grow"></span><span class="mut">{peak ? t('transfers.throughput.peak', { rate: fmtRate(peak) }) : ''}</span></div>
      <div class="chart">
        <Sparkline values={speed} height={118} />
        {#if !peak}<span class="idle mut">{t('transfers.throughput.idle')}</span>{/if}
      </div>
    </div>
    <div class="card hist">
      <div class="hd">{t('transfers.history.title')}<span class="grow"></span><span class="mut">{history.length ? t('transfers.history.finished', { count: history.length }) : ''}</span></div>
      <div class="list scroll">
        {#each history as x (x.id)}
          <div class="lr" in:riseIn animate:flip>
            {#if x.state === 'done'}
              <Icon name="check" size={15} class="okc" />
            {:else if x.state === 'failed'}
              <Icon name="alert" size={15} class="badc" />
            {:else}
              <Icon name="minus" size={15} class="mut" />
            {/if}
            <div class="grow">
              <b>{x.filesTotal > 1 ? t('transfers.history.nameFiles', { name: shownName(x.name), count: x.filesTotal }) : shownName(x.name)}</b>
              {#if x.state === 'failed' && x.error}
                <small class="errt" title={x.error}>{x.error}</small>
              {:else}
                <small>{x.direction === 'upload' ? '→' : x.direction === 'download' ? '←' : '⇄'} {#if x.state === 'cancelled'}{t('transfers.history.detailCancelled', { host: x.hostLabel, size: fmtBytes(x.bytesDone), ago: fmtAgo(x.finishedAt) })}{:else}{t('transfers.history.detail', { host: x.hostLabel, size: fmtBytes(x.state === 'done' ? x.bytesTotal : x.bytesDone), ago: fmtAgo(x.finishedAt) })}{/if}</small>
              {/if}
            </div>
            {#if x.checksumOk === true}<span class="chip ok" title={t('transfers.history.checksumOkTitle')}>{t('transfers.history.checksumOk')}</span>{/if}
            {#if x.checksumOk === false}<span class="chip">{t('transfers.history.checksumMismatch')}</span>{/if}
            {#if x.state === 'done'}
              {@const d = destination(x)}
              <span class="mut nowrap took">{took(x)}</span>
              {#if d}
                <button class="iconbtn" title={d.label} aria-label={d.label} onclick={d.run}><Icon name={d.icon} size={14} /></button>
              {/if}
            {:else}
              <button class="btn sm" onclick={() => retry(x)}><Icon name="refresh" size={13} />{t('common.actions.retry')}</button>
            {/if}
          </div>
        {:else}
          <div class="empty small"><p>{t('transfers.history.empty')}</p></div>
        {/each}
      </div>
    </div>
  </div>

  <div class="card queue">
    <div class="hd">
      {t('transfers.queue.title')}<span class="mut">· {queueSummary}</span>
      <span class="grow"></span>
      {#if limit}<span class="chip warn"><Icon name="filter" size={11} />{limitLabel(limit)}</span>{/if}
    </div>
    <div class="scroll qlist">
      {#each queue as x (x.id)}
        {@const retrying = !!x.error && x.state !== 'paused'}
        <div class="q" class:retry={retrying} class:paused={x.state === 'paused'} in:riseIn out:fadeOut animate:flip>
          <span class="qi" class:warnc={retrying}><Icon name={retrying ? 'sync' : dirIcon(x)} size={15} /></span>
          <div class="n">
            {shownName(x.name)}{#if x.filesTotal > 1}<span class="mut"> · {t('transfers.queue.files', { done: x.filesDone, count: x.filesTotal })}</span>{/if}
            <small title={route(x)}>{route(x)}</small>
          </div>
          <div class="pw" title={t('transfers.queue.progress', { done: fmtBytes(x.bytesDone), total: fmtBytes(x.bytesTotal) })}>
            <div class="pb" class:warn={retrying || x.state === 'paused'}><i style="width:{pct(x).toFixed(1)}%"></i></div>
            <span class="pp">{fmtNumber(pct(x), { maximumFractionDigits: 0 })}%</span>
          </div>
          <span class="st" title={errorText(x)}>
            {#if retrying}<span class="warnc">{retryLabel(x)}</span>{:else if x.state === 'paused'}<span>{t('transfers.queue.statePaused')}</span>{:else if x.state === 'queued'}<span>{t('transfers.queue.stateQueued')}</span>{:else if !x.speedBps}<span>{t('transfers.queue.starting')}</span>{/if}
            {#if x.speedBps > 0}<span class="spd" class:sub={retrying || x.state !== 'running'}>{fmtRate(x.speedBps)}</span>{/if}
          </span>
          <span class="nowrap">{x.state === 'running' && x.etaSecs != null ? fmtDuration(x.etaSecs) : '—'}</span>
          <span class="qa">
            {#if x.state === 'paused'}
              <button class="iconbtn" title={t('transfers.queue.resume')} onclick={() => act(() => api.transferResume(x.id), t('transfers.error.resume'))}><Icon name="play" size={14} /></button>
            {:else}
              <button class="iconbtn" title={t('transfers.queue.pause')} onclick={() => act(() => api.transferPause(x.id), t('transfers.error.pause'))}><Icon name="pause" size={14} /></button>
            {/if}
            <button class="iconbtn" title={t('common.actions.cancel')} onclick={() => cancel(x)}><Icon name="x" size={14} /></button>
          </span>
        </div>
      {:else}
        <div class="empty">
          <Icon name="swap" size={26} />
          <h3>{t('transfers.queue.emptyTitle')}</h3>
          <p>{t('transfers.queue.emptyBody')}</p>
          <button class="btn pri" onclick={newTransfer}><Icon name="plus" size={14} />{t('transfers.newTransfer')}</button>
        </div>
      {/each}
    </div>
  </div>
</div>

{#if nt}
  {@const n = nt}
  <Modal title={t('transfers.new.title')} icon="upload" width={600} onclose={() => (nt = null)}>
    <div class="field">
      <span class="label">{t('transfers.new.from')}</span>
      {#if n.files.length}
        <div class="card files">
          <div class="list scroll">
            {#each n.files as f (f)}
              <div class="lr">
                <Icon name="file" size={14} />
                <span class="grow mono ellipsis fp" title={f}>{f}</span>
                <button class="iconbtn" title={t('common.actions.remove')} onclick={() => (n.files = n.files.filter((x) => x !== f))}><Icon name="x" size={13} /></button>
              </div>
            {/each}
          </div>
        </div>
      {/if}
      <div class="row">
        <button class="btn" onclick={() => addFiles(false)}><Icon name="file" size={14} />{t('transfers.new.addFiles')}</button>
        <button class="btn" onclick={() => addFiles(true)}><Icon name="folder" size={14} />{t('transfers.new.addFolders')}</button>
        <span class="mut">{n.files.length ? t('common.count.selected', { count: n.files.length }) : t('transfers.new.noneSelected')}</span>
      </div>
    </div>
    <div class="grid2">
      <div class="field">
        <label for="wm-nt-host">{t('transfers.new.toServerLabel')}</label>
        <select id="wm-nt-host" class="input" bind:value={n.hostId} onchange={() => (n.dest = lastDir(n.hostId))}>
          {#each hosts as h (h.id)}<option value={h.id}>{store.conn[h.id]?.state === 'connected' ? t('transfers.new.hostConnected', { host: h.label }) : h.label}</option>{/each}
        </select>
      </div>
      <div class="field">
        <label for="wm-nt-conf">{t('transfers.new.conflictLabel')}</label>
        <select id="wm-nt-conf" class="input" bind:value={n.conflict}>
          <option value="ask">{t('transfers.new.conflict.ask')}</option>
          <option value="overwrite">{t('transfers.new.conflict.overwrite')}</option>
          <option value="skip">{t('transfers.new.conflict.skip')}</option>
          <option value="rename">{t('transfers.new.conflict.rename')}</option>
          <option value="newer">{t('transfers.new.conflict.newer')}</option>
        </select>
      </div>
    </div>
    <div class="field">
      <label for="wm-nt-dest">{t('transfers.new.destLabel')}</label>
      <input id="wm-nt-dest" class="input mono" bind:value={n.dest} placeholder={t('transfers.new.destPlaceholder')} spellcheck="false" />
      <span class="hint">{t('transfers.new.destHint')}</span>
    </div>
    {#snippet footer()}
      <span class="grow"></span>
      <button class="btn" onclick={() => (nt = null)}>{t('common.actions.cancel')}</button>
      <button class="btn pri" disabled={!n.files.length || !n.hostId || n.busy} onclick={startNew}>
        {#if n.busy}<span class="spinner"></span>{:else}<Icon name="upload" size={14} />{/if}{t('transfers.new.start')}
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
