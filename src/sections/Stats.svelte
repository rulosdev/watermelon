<script lang="ts">
  // Server stats over an exec channel. Polls every 5 s only while this tab is shown
  // and the window is visible.
  import { untrack } from 'svelte';
  import Icon from '../components/Icon.svelte';
  import Modal from '../components/Modal.svelte';
  import Sparkline from '../components/Sparkline.svelte';
  import { api, copyText, errorKind, errorMessage } from '../lib/api';
  import { fmtNumber, t } from '../lib/i18n.svelte';
  import { store, fmtBytes, fmtRate, fmtDuration, fmtAgo, type Tab, type MenuItem } from '../lib/state.svelte';
  import type { Disk, Host, ServerStats, Service } from '../lib/types';
  import { queryHint, matchesQuery, parseHostQuery, userAtHost } from './parts/HostsUtil';

  let { tab }: { tab: Tab } = $props();

  /** The store's tab object; written through the store rather than the prop. */
  const self = (): Tab => store.tabs.find((t) => t.id === tab.id) ?? tab;

  const INTERVAL = 5000;
  const KEEP = 180; // 15 minutes
  type Series = { cpu: number[]; mem: number[]; disk: number[]; rx: number[]; tx: number[]; load: number[] };
  type Action = 'start' | 'stop' | 'restart' | 'reload';
  const empty = (): Series => ({ cpu: [], mem: [], disk: [], rx: [], tx: [], load: [] });

  let stats = $state.raw<ServerStats | null>(null);
  let err = $state<{ msg: string; kind: string } | null>(null);
  let loading = $state(false);
  let userPaused = $state(false);
  let visible = $state(document.visibilityState === 'visible');
  let lastAt = $state(0);
  let now = $state(Date.now());
  let hist = $state.raw<Series>(empty());
  let busySvc = $state<string | null>(null);
  let logs = $state<{ name: string; text: string | null; error: string | null } | null>(null);
  let pickQuery = $state('');
  let seq = 0;
  /** Polling stops on errors that another try won't fix by itself; the banner offers the way out. */
  let halted = $state<'notConnected' | 'cancelled' | 'auth' | 'hostKey' | null>(null);
  let failures = $state(0);
  let connecting = $state(false);

  const hostId = $derived(tab.statsHost ?? null);
  const host = $derived(store.hostById(hostId));
  const env = $derived(store.envOf(host));
  const isActive = $derived(store.activeTabId === tab.id);
  const running = $derived(!!hostId && isActive && visible && !userPaused && !halted);
  const pausedReason = $derived(
    halted ? (halted === 'notConnected' || halted === 'cancelled' ? t('stats.paused.stoppedNotConnected') : t('stats.paused.stopped')) : userPaused ? t('stats.paused.paused') : !visible ? t('stats.paused.windowHidden') : !isActive ? t('stats.paused.tabHidden') : '',
  );
  const connState = $derived(hostId ? store.conn[hostId]?.state : undefined);
  const root = $derived(stats ? rootDisk(stats.disks) : null);
  const memPct = $derived(stats && stats.memTotal ? (stats.memUsed / stats.memTotal) * 100 : 0);
  const unreachable = $derived(!!err && ['connection', 'timeout', 'ssh', 'hostKey', 'auth'].includes(err.kind));

  const hostsSorted = $derived.by(() => {
    const pq = parseHostQuery(pickQuery);
    const on = (h: Host) => store.conn[h.id]?.state === 'connected';
    return store.library.hosts
      .filter((h) => !h.archived && matchesQuery(store.library, h, pq, { connected: on }))
      .sort((a, b) => Number(on(b)) - Number(on(a)) || (b.lastUsed ?? 0) - (a.lastUsed ?? 0) || a.label.localeCompare(b.label));
  });

  /** A number with a fixed count of decimals, written for the language. */
  function num(n: number, digits = 0): string {
    return fmtNumber(n, { minimumFractionDigits: digits, maximumFractionDigits: digits });
  }

  function rootDisk(disks: Disk[]): Disk | null {
    return disks.find((d) => d.mount === '/') ?? disks[0] ?? null;
  }

  function push(arr: number[], v: number | null): number[] {
    if (v == null || !Number.isFinite(v)) return arr;
    const next = arr.length >= KEEP ? arr.slice(arr.length - KEEP + 1) : arr.slice();
    next.push(v);
    return next;
  }

  function split(s: string): [string, string] {
    const i = s.indexOf(' ');
    return i > 0 ? [s.slice(0, i), s.slice(i + 1)] : [s, ''];
  }

  async function poll(h: string) {
    const my = ++seq;
    loading = true;
    try {
      const s = await api.serverStats(h);
      if (my !== seq || h !== hostId) return;
      stats = s;
      err = null;
      lastAt = Date.now();
      const d = rootDisk(s.disks);
      hist = {
        cpu: push(hist.cpu, s.cpuPercent),
        mem: push(hist.mem, s.memTotal ? (s.memUsed / s.memTotal) * 100 : null),
        disk: push(hist.disk, d && d.size ? (d.used / d.size) * 100 : null),
        rx: push(hist.rx, s.netRxBps),
        tx: push(hist.tx, s.netTxBps),
        load: push(hist.load, s.load[0]),
      };
      failures = 0;
      halted = null;
    } catch (e) {
      if (my !== seq) return;
      const msg = errorMessage(e);
      const kind = errorKind(e);
      err = { msg, kind };
      if (kind === 'notConnected' || /not connected|no (open )?connection/i.test(msg)) halted = 'notConnected';
      else if (kind === 'cancelled' || /^cancelled$/i.test(msg)) halted = 'cancelled';
      else if (kind === 'auth' || kind === 'hostKey') halted = kind;
      else failures++;
    } finally {
      if (my === seq) loading = false;
    }
  }

  function refresh() {
    if (!hostId) return;
    halted = null;
    poll(hostId);
  }

  /** Opens the connection the stats are read over, then starts polling again. */
  async function connectNow() {
    const h = hostId;
    if (!h || connecting) return;
    connecting = true;
    try {
      await api.connectionConnect(h);
      if (h === hostId) {
        halted = null;
        err = null;
        await poll(h);
      }
    } catch (e) {
      if (h === hostId) err = { msg: errorMessage(e), kind: errorKind(e) };
      const label = store.hostById(h)?.label;
      store.error(label ? t('stats.errors.connect', { name: label }) : t('stats.errors.connectUnknown'), e);
    } finally {
      connecting = false;
    }
  }

  // a connection opened elsewhere (a terminal, SFTP) brings the stats back
  $effect(() => {
    if (connState === 'connected' && untrack(() => halted === 'notConnected' || halted === 'cancelled')) {
      untrack(() => {
        halted = null;
        refresh();
      });
    }
  });

  // a different host starts from scratch
  $effect(() => {
    void hostId;
    untrack(() => {
      seq++;
      stats = null;
      err = null;
      lastAt = 0;
      loading = false;
      halted = null;
      failures = 0;
      hist = empty();
    });
  });

  // polling loop
  $effect(() => {
    if (!running || !hostId) return;
    const h = hostId;
    let stopped = false;
    let timer: ReturnType<typeof setTimeout> | undefined;
    // after failures that may pass (timeouts, a dropped link) wait longer between tries
    const delay = () => Math.min(60_000, INTERVAL * 2 ** Math.min(untrack(() => failures), 4));
    const loop = async () => {
      await poll(h);
      if (!stopped && !untrack(() => halted)) timer = setTimeout(loop, delay());
    };
    const since = Date.now() - untrack(() => lastAt);
    timer = setTimeout(loop, since >= INTERVAL ? 0 : INTERVAL - since);
    return () => {
      stopped = true;
      clearTimeout(timer);
    };
  });

  // "updated 3 s ago"
  $effect(() => {
    if (!isActive) return;
    const t = setInterval(() => (now = Date.now()), 1000);
    return () => clearInterval(t);
  });

  function chooseHost(id: string) {
    pickQuery = '';
    self().statsHost = id;
  }

  function switchMenu(ev: MouseEvent) {
    const items: MenuItem[] = [{ header: t('stats.menu.showFor') }];
    for (const h of hostsSorted.slice(0, 14)) {
      items.push({ label: h.label, icon: store.conn[h.id]?.state === 'connected' ? 'dot' : 'server', disabled: h.id === hostId, run: () => chooseHost(h.id) });
    }
    items.push({ separator: true }, { label: t('stats.menu.allHosts'), icon: 'search', run: () => (self().statsHost = null) });
    store.openMenu(ev, items);
  }

  // ------------------------------------------------------------ services

  function svcName(s: Service): string {
    return s.name.replace(/\.service$/, '');
  }

  async function service(s: Service, action: Action) {
    const h = hostId;
    if (!h || busySvc) return;
    if (env === 'production') {
      const ok = await store.confirm(
        t(`stats.service.confirm.${action}`, { name: s.name, host: host?.label ?? t('stats.thisServer') }),
        t(`stats.service.prodWarning.${action === 'stop' || action === 'start' ? action : 'other'}`),
        t(`stats.service.verb.${action}`),
        true,
      );
      if (!ok) return;
    }
    busySvc = s.name;
    try {
      const out = await api.serviceAction(h, s.name, action);
      store.toast('success', t(`stats.service.done.${action}`, { name: s.name }), out.trim().slice(0, 300) || undefined);
      await poll(h);
    } catch (e) {
      store.error(t(`stats.service.failed.${action}`, { name: s.name }), e);
    } finally {
      busySvc = null;
    }
  }

  function svcMenu(ev: MouseEvent, s: Service) {
    const activeNow = s.state === 'active';
    store.openMenu(ev, [
      { header: s.name },
      { label: t('stats.service.verb.restart'), icon: 'sync', disabled: !activeNow, run: () => service(s, 'restart') },
      { label: t('stats.service.verb.reload'), icon: 'refresh', disabled: !activeNow, run: () => service(s, 'reload') },
      activeNow ? { label: t('stats.service.verb.stop'), icon: 'pause', danger: true, run: () => service(s, 'stop') } : { label: t('stats.service.verb.start'), icon: 'play', run: () => service(s, 'start') },
      { separator: true },
      { label: t('stats.service.logs'), icon: 'history', run: () => showLogs(s) },
    ]);
  }

  async function showLogs(s: Service) {
    const h = hostId;
    if (!h) return;
    logs = { name: s.name, text: null, error: null };
    try {
      const text = await api.serviceLogs(h, s.name);
      if (logs?.name === s.name) logs = { ...logs, text };
    } catch (e) {
      if (logs?.name === s.name) logs = { ...logs, error: errorMessage(e) };
    }
  }

  function svcChip(s: Service): string {
    if (s.state === 'active') return 'ok';
    if (s.state === 'failed') return '';
    if (s.state === 'activating' || s.state === 'reloading' || s.state === 'deactivating') return 'warn';
    return 'off';
  }

  function autofocus(node: HTMLInputElement) {
    node.focus();
  }
</script>

<svelte:document onvisibilitychange={() => (visible = document.visibilityState === 'visible')} />

{#if !hostId}
  <div class="page">
    <div class="page-h">
      <h1>{t('stats.title')}</h1>
      <span class="sub">{t('stats.intro')}</span>
    </div>
    <div class="card pickcard">
      <div class="psearch">
        <Icon name="search" size={14} />
        <input class="pinput" placeholder={t('stats.pick.placeholder')} title={queryHint()} bind:value={pickQuery} use:autofocus aria-label={t('stats.pick.searchLabel')} spellcheck="false" />
      </div>
      <div class="list scroll">
        {#each hostsSorted as h (h.id)}
          {@const e = store.envOf(h)}
          {@const c = store.conn[h.id]?.state}
          <button class="lr" onclick={() => chooseHost(h.id)}>
            <span class="dot {c === 'connected' ? '' : 'off'}"></span>
            <div class="grow">
              <b>{h.label}{#if e !== 'none'}<span class="badge {e}">{e === 'production' ? 'prod' : e}</span>{/if}</b>
              <small class="mono">{userAtHost(store.library, h)}</small>
            </div>
            <span class="mut when">{c === 'connected' ? t('stats.pick.connected') : h.lastUsed ? fmtAgo(h.lastUsed) : ''}</span>
            <Icon name="chev" size={14} />
          </button>
        {:else}
          <div class="empty">
            <p>{pickQuery ? t('stats.pick.noMatch') : t('stats.pick.noHosts')}</p>
            {#if !pickQuery}<button class="btn sm" onclick={() => store.newHost()}><Icon name="plus" size={13} />{t('stats.pick.newHost')}</button>{/if}
          </div>
        {/each}
      </div>
    </div>
  </div>
{:else}
  <div class="page">
    <div class="page-h">
      <h1 class="hh">
        <button class="hostbtn" onclick={switchMenu} title={t('stats.switchHost')}>{host?.label ?? t('stats.unknownHost')}<Icon name="chevd" size={14} /></button>
        {#if env !== 'none'}<span class="badge {env}">{env === 'production' ? 'prod' : env}</span>{/if}
      </h1>
      <span class="sub">
        {#if stats}
          {t('stats.summary', { os: stats.osName || stats.osId || 'Linux', uptime: fmtDuration(stats.uptimeSecs), count: stats.cores })}
        {:else}
          {t('stats.readOverSsh')}
        {/if}
      </span>
      <div class="acts">
        {#if pausedReason}
          <span class="chip off"><Icon name="pause" size={11} />{pausedReason}</span>
        {:else if loading}
          <span class="spinner"></span>
        {:else if lastAt}
          <span class="mut upd">{t('stats.updated', { s: Math.max(0, Math.round((now - lastAt) / 1000)) })}</span>
        {/if}
        <button class="btn" onclick={() => (userPaused = !userPaused)}>
          <Icon name={userPaused ? 'play' : 'pause'} size={14} />{userPaused ? t('stats.resume') : t('stats.pause')}
        </button>
        <button class="btn" onclick={refresh} disabled={loading}><Icon name="refresh" size={14} />{t('common.actions.refresh')}</button>
      </div>
    </div>

    {#if err}
      <div class="banner err">
        <Icon name="alert" size={15} />
        <span class="grow">
          {halted === 'notConnected'
            ? host?.label ? t('stats.banner.notConnected', { name: host.label }) : t('stats.banner.notConnectedUnknown')
            : halted === 'cancelled'
              ? t('stats.banner.cancelled')
              : unreachable
                ? host?.label ? t('stats.banner.unreachable', { name: host.label, error: err.msg }) : t('stats.banner.unreachableUnknown', { error: err.msg })
                : t('stats.banner.readFailed', { error: err.msg })}
          {#if stats && lastAt}<span class="mut"> · {t('stats.banner.stale', { ago: fmtAgo(lastAt) })}</span>{/if}
        </span>
        {#if (halted === 'notConnected' || halted === 'cancelled') && connState !== 'connected'}
          <button class="btn sm pri" onclick={connectNow} disabled={connecting || loading}>{#if connecting}<span class="spinner"></span>{:else}<Icon name="term" size={12} />{/if}{t('common.actions.connect')}</button>
        {:else}
          <button class="btn sm pri" onclick={refresh} disabled={loading}>{#if loading}<span class="spinner"></span>{:else}<Icon name="refresh" size={12} />{/if}{t('common.actions.retry')}</button>
        {/if}
      </div>
      {#if halted}<p class="mut haltnote">{halted === 'notConnected' || halted === 'cancelled' ? t('stats.halt.notConnected') : halted === 'auth' ? t('stats.halt.auth') : t('stats.halt.hostKey')}</p>{:else if failures > 1}<p class="mut haltnote">{t('stats.halt.retrying', { s: Math.round(Math.min(60_000, INTERVAL * 2 ** Math.min(failures, 4)) / 1000) })}</p>{/if}
    {/if}

    {#if !stats}
      {#if !err}
        <div class="empty"><span class="spinner"></span><p>{t('stats.reading', { host: host?.label ?? t('stats.theServer') })}</p></div>
      {/if}
    {:else}
      {@const s = stats}
      <div class="tiles" class:stale={!!err}>
        <div class="card tile">
          <span class="lbl">CPU</span>
          {#if s.cpuPercent == null}
            <span class="val">— <small>{t('stats.tile.measuring')}</small></span>
          {:else}
            <span class="val">{num(s.cpuPercent)} <small>{t('stats.tile.cpuOf', { count: s.cores })}</small></span>
          {/if}
          <Sparkline values={hist.cpu.length > 1 ? hist.cpu : [0, 0]} />
        </div>
        <div class="card tile">
          <span class="lbl">{t('stats.tile.memory')}</span>
          <span class="val">{split(fmtBytes(s.memUsed))[0]} <small>{split(fmtBytes(s.memUsed))[1]} / {fmtBytes(s.memTotal)}</small></span>
          <Sparkline values={hist.mem.length > 1 ? hist.mem : [0, 0]} />
        </div>
        <div class="card tile">
          <span class="lbl">{t('stats.tile.disk', { mount: root?.mount ?? '/' })}</span>
          {#if root && root.size}
            <span class="val">{num((root.used / root.size) * 100)} <small>{t('stats.tile.diskFree', { size: fmtBytes(root.size - root.used) })}</small></span>
          {:else}
            <span class="val">—</span>
          {/if}
          <Sparkline values={hist.disk.length > 1 ? hist.disk : [0, 0]} />
        </div>
        <div class="card tile">
          <span class="lbl">{t('stats.tile.network')}</span>
          {#if s.netRxBps == null}
            <span class="val">— <small>{t('stats.tile.measuring')}</small></span>
          {:else}
            <span class="val">{split(fmtRate(s.netRxBps))[0]} <small>{split(fmtRate(s.netRxBps))[1]} ↓ · {fmtRate(s.netTxBps)} ↑</small></span>
          {/if}
          <Sparkline values={hist.rx.length > 1 ? hist.rx : [0, 0]} second={hist.tx.length > 1 ? hist.tx : null} />
        </div>
        <div class="card tile">
          <span class="lbl">{t('stats.tile.load')}</span>
          <span class="val">{num(s.load[0], 2)} <small>{num(s.load[1], 2)} {num(s.load[2], 2)}</small></span>
          <Sparkline values={hist.load.length > 1 ? hist.load : [0, 0]} />
        </div>
      </div>

      <div class="r1">
        <div class="card chartc">
          <div class="hd">{t('stats.chart.title')}<span class="mut">· {t('stats.chart.legend')}</span><span class="grow"></span><span class="mut">{t('stats.chart.memory', { pct: num(memPct) })}{s.swapTotal ? ` · ${t('stats.chart.swap', { used: fmtBytes(s.swapUsed), total: fmtBytes(s.swapTotal) })}` : ''}</span></div>
          <div class="chart">
            {#if hist.cpu.length > 1 || hist.mem.length > 1}
              <Sparkline values={hist.cpu.length > 1 ? hist.cpu : hist.mem.map(() => 0)} second={hist.mem.length > 1 ? hist.mem : null} height={124} />
            {:else}
              <span class="mut wait">{t('stats.chart.waiting')}</span>
            {/if}
          </div>
        </div>
        <div class="card svcs">
          <div class="hd">{t('stats.services.title')}<span class="mut">· systemd</span><span class="grow"></span><span class="mut">{s.services.length}</span></div>
          <div class="scroll">
            {#each s.services as svc (svc.name)}
              <div class="svc">
                <span class="dot {svc.state === 'active' ? '' : svc.state === 'failed' ? 'bad' : 'off'}"></span>
                <div class="grow sn"><b title={svc.name}>{svcName(svc)}</b><small title={svc.description}>{svc.description}</small></div>
                <span class="chip {svcChip(svc)}">{svc.sub || svc.state}</span>
                {#if busySvc === svc.name}
                  <span class="spinner"></span>
                {:else if svc.state === 'active'}
                  <button class="btn ghost sm act" onclick={() => service(svc, 'restart')} disabled={!!busySvc}><Icon name="sync" size={12} />{t('stats.service.verb.restart')}</button>
                {:else}
                  <button class="btn ghost sm act" onclick={() => service(svc, 'start')} disabled={!!busySvc}><Icon name="play" size={12} />{t('stats.service.verb.start')}</button>
                {/if}
                <button class="btn ghost sm lg" onclick={() => showLogs(svc)}>{t('stats.service.logs')}</button>
                <button class="iconbtn" title={t('stats.more')} onclick={(e) => svcMenu(e, svc)}><Icon name="more" size={14} /></button>
              </div>
            {:else}
              <div class="empty small"><p>{t('stats.services.none')}</p></div>
            {/each}
          </div>
        </div>
      </div>

      <div class="r2">
        <div class="card disks">
          <div class="hd">{t('stats.disks.title')}<span class="grow"></span><span class="mut">{s.disks.length}</span></div>
          <div class="scroll">
            <table class="tbl">
              <colgroup><col /><col style="width:64px" /><col style="width:78px" /><col style="width:130px" /></colgroup>
              <thead><tr><th>{t('stats.disks.mount')}</th><th>{t('stats.disks.fs')}</th><th>{t('stats.disks.size')}</th><th>{t('stats.disks.used')}</th></tr></thead>
              <tbody>
                {#each s.disks as d (d.mount)}
                  {@const p = d.size ? (d.used / d.size) * 100 : 0}
                  <tr>
                    <td class="mono" title={d.mount}>{d.mount}</td>
                    <td>{d.fs}</td>
                    <td>{fmtBytes(d.size)}</td>
                    <td>
                      <div class="use" title={t('stats.disks.usedTitle', { size: fmtBytes(d.used) })}>
                        <div class="pb" class:warn={p >= 80 && p < 92}><i style="width:{p.toFixed(1)}%;{p >= 92 ? 'background:var(--danger)' : ''}"></i></div>
                        <span>{num(p)}%</span>
                      </div>
                    </td>
                  </tr>
                {/each}
              </tbody>
            </table>
          </div>
        </div>
        <div class="card procs">
          <div class="hd">{t('stats.procs.title')}<span class="grow"></span><span class="mut">{t('stats.procs.byCpu')}</span></div>
          <div class="scroll">
            <table class="tbl">
              <colgroup><col style="width:72px" /><col style="width:96px" /><col style="width:66px" /><col style="width:66px" /><col /></colgroup>
              <thead><tr><th>{t('stats.procs.pid')}</th><th>{t('stats.procs.user')}</th><th>{t('stats.procs.cpu')}</th><th>{t('stats.procs.mem')}</th><th>{t('stats.procs.command')}</th></tr></thead>
              <tbody>
                {#each s.processes as p (p.pid)}
                  <tr>
                    <td class="mono">{p.pid}</td>
                    <td title={p.user}>{p.user}</td>
                    <td>{num(p.cpu, 1)}%</td>
                    <td>{num(p.mem, 1)}%</td>
                    <td class="mono cmd" title={p.command}>{p.command}</td>
                  </tr>
                {:else}
                  <tr><td colspan="5" class="mut">{t('stats.procs.none')}</td></tr>
                {/each}
              </tbody>
            </table>
          </div>
        </div>
      </div>
    {/if}
  </div>
{/if}

{#if logs}
  {@const l = logs}
  <Modal title={t('stats.logs.title', { name: l.name })} icon="history" width={920} onclose={() => (logs = null)}>
    {#if l.error}
      <div class="banner err"><Icon name="alert" size={14} />{l.error}</div>
    {:else if l.text === null}
      <div class="row"><span class="spinner"></span><span class="mut">{t('stats.logs.reading')}</span></div>
    {:else}
      <pre class="logs selectable">{l.text || t('stats.logs.empty')}</pre>
    {/if}
    {#snippet footer()}
      <span class="mut">{t('stats.logs.source')}</span>
      <span class="grow"></span>
      <button class="btn" onclick={() => { const svc = stats?.services.find((x) => x.name === l.name); if (svc) showLogs(svc); }}><Icon name="refresh" size={14} />{t('common.actions.refresh')}</button>
      <button class="btn" disabled={!l.text} onclick={() => l.text && copyText(l.text).then(() => store.toast('success', t('stats.logs.copied')))}><Icon name="copy" size={14} />{t('common.actions.copy')}</button>
      <button class="btn pri" onclick={() => (logs = null)}>{t('common.actions.close')}</button>
    {/snippet}
  </Modal>
{/if}

<style>
  .hh { display: flex; align-items: center; gap: 8px; }
  .hostbtn { display: flex; align-items: center; gap: 6px; background: none; border: 1px solid transparent; border-radius: var(--rad-s); padding: 2px 6px; margin-left: -6px; font: inherit; color: inherit; cursor: pointer; }
  .hostbtn:hover { border-color: var(--line); background: color-mix(in srgb, var(--fg) 5%, transparent); }
  .hostbtn :global(svg) { color: var(--muted); }
  .upd { font-size: 12px; white-space: nowrap; }
  .tiles { display: grid; grid-template-columns: repeat(5, minmax(0, 1fr)); gap: 12px; flex: none; }
  .tiles.stale { opacity: 0.6; }
  .tile { padding: 12px 14px; gap: 4px; }
  .tile .lbl { font-size: 10.5px; color: var(--muted); text-transform: uppercase; letter-spacing: 0.07em; font-weight: 650; white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
  .tile .val { font-size: 21px; font-weight: 720; letter-spacing: -0.02em; font-variant-numeric: tabular-nums; white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
  .tile .val small { font-size: 12px; color: var(--muted); font-weight: 500; letter-spacing: 0; }
  .r1 { display: flex; gap: 14px; height: 196px; flex: none; min-height: 0; }
  .chartc { flex: 1.45; }
  .svcs { flex: 1; container: services / inline-size; }
  .chart { flex: 1; min-height: 0; padding: 12px 12px 8px; display: flex; align-items: flex-end; }
  .wait { margin: auto; font-size: 12px; }
  .svcs .scroll { flex: 1; }
  .svc { display: flex; align-items: center; gap: 8px; padding: 6px 10px 6px 14px; border-bottom: 1px solid var(--line2); font-size: 12.5px; min-width: 0; }
  .svc:last-child { border-bottom: none; }
  .sn { min-width: 0; }
  .sn b { display: block; font-weight: 600; white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
  .sn small { display: block; color: var(--muted); font-size: 11px; white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
  /* In a narrow card the name stays and the buttons go one by one: the ⋯ menu has them all. */
  @container services (max-width: 400px) {
    .svc .lg { display: none; }
  }
  @container services (max-width: 320px) {
    .svc .act { display: none; }
  }
  .r2 { display: flex; gap: 14px; flex: 1; min-height: 200px; }
  .disks { flex: 1; }
  .procs { flex: 1.6; }
  .r2 .scroll { flex: 1; }
  .use { display: flex; align-items: center; gap: 8px; }
  .use span { width: 34px; text-align: right; font-variant-numeric: tabular-nums; }
  .cmd { font-size: 12px; }
  .empty.small { padding: 20px 14px; }
  .haltnote { font-size: 11.5px; margin: -6px 0 0 4px; flex: none; }
  .logs { font: 11.5px/1.55 var(--mono); white-space: pre-wrap; word-break: break-all; max-height: 62vh; overflow: auto; padding: 10px 12px; border: 1px solid var(--line); border-radius: var(--rad-s); background: var(--tbg); color: var(--tfg); margin: 0; }
  .pickcard { flex: 1; min-height: 0; max-width: 720px; }
  .psearch { display: flex; align-items: center; gap: 8px; padding: 10px 14px; border-bottom: 1px solid var(--line); color: var(--muted); flex: none; }
  .pinput { flex: 1; background: none; border: none; outline: none; color: var(--fg); font-size: 13px; user-select: text; -webkit-user-select: text; }
  .pickcard .scroll { flex: 1; }
  .pickcard .lr { width: 100%; background: none; border: none; border-bottom: 1px solid var(--line2); text-align: left; cursor: pointer; color: var(--fg); }
  .pickcard .lr :global(svg) { color: var(--muted); }
  .pickcard .lr b .badge { margin-left: 7px; vertical-align: 1px; }
  .when { font-size: 11.5px; flex: none; }
</style>
