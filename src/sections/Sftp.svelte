<script lang="ts">
  // Dual-pane file manager: this computer (or another server) on the left, a server on the right.
  import FilePane from '../components/FilePane.svelte';
  import Icon from '../components/Icon.svelte';
  import Modal from '../components/Modal.svelte';
  import { api, copyText, errorMessage, pickFiles } from '../lib/api';
  import { store, tabTitle, fmtBytes, fmtRate, fmtDuration, fmtAgo, type Tab } from '../lib/state.svelte';
  import { t } from '../lib/i18n.svelte';
  import type { Host } from '../lib/types';
  import { baseName, parentPath, shownName } from './parts/SftpFiles';
  import { queryHint, effectiveUser, hostAddress, hostScore, matchesQuery, parseHostQuery } from './parts/HostsUtil';

  let { tab }: { tab: Tab } = $props();

  /** The store's tab object; written through the store rather than the prop. */
  const self = (): Tab => store.tabs.find((t) => t.id === tab.id) ?? tab;

  type PaneApi = ReturnType<typeof FilePane>;

  let leftHost = $state<string | null>(null);
  let leftPath = $state('');
  let rightPath = $state('');
  let leftSel = $state.raw<string[]>([]);
  let rightSel = $state.raw<string[]>([]);
  let focused = $state<'left' | 'right'>('right');
  let leftPane = $state<PaneApi>();
  let rightPane = $state<PaneApi>();
  /** The toolbar filter: it applies to both panes, and empties when a pane changes its own. */
  let filter = $state('');
  const paneFilter = { left: '', right: '' };

  let picking = $state<'left' | 'right' | null>(null);
  let pickQuery = $state('');

  let search = $state<{ pattern: string; dir: string; busy: boolean; results: string[] | null; error: string | null } | null>(null);

  const rightHost = $derived(tab.hostId ?? null);
  const host = $derived(store.hostById(rightHost));
  const env = $derived(store.envOf(host));
  const prod = $derived(env === 'production');
  const leftLabel = $derived(leftHost ? (store.hostById(leftHost)?.label ?? t('sftp.server')) : t('sftp.local'));
  const leftRemote = $derived(leftHost !== null);

  // the same search as everywhere else: free text plus tag:, user:, env:, folder:, port:, is:
  const hostsSorted = $derived.by(() => {
    const lib = store.library;
    const pq = parseHostQuery(pickQuery);
    const connected = (h: Host) => store.conn[h.id]?.state === 'connected';
    const ranked = pq.text.length > 0; // rank by how well the free text matches
    return lib.hosts
      .filter((h) => !h.archived && matchesQuery(lib, h, pq, { connected }))
      .map((h) => ({ h, s: ranked ? hostScore(lib, h, pq) : 0 }))
      .sort(
        (x, y) =>
          y.s - x.s ||
          Number(connected(y.h)) - Number(connected(x.h)) ||
          Number(y.h.favorite) - Number(x.h.favorite) ||
          (y.h.lastUsed ?? 0) - (x.h.lastUsed ?? 0) ||
          x.h.label.localeCompare(y.h.label),
      )
      .map((x) => x.h);
  });

  // transfers that touch the hosts shown here
  const xfers = $derived.by(() => {
    const ids = new Set([rightHost, leftHost].filter((x): x is string => !!x));
    const live = store.transfers.filter((t) => ids.has(t.hostId) && (t.state === 'running' || t.state === 'queued' || t.state === 'paused'));
    const running = live.filter((t) => t.state === 'running');
    let done = 0;
    let total = 0;
    let speed = 0;
    let eta = 0;
    for (const t of live) {
      done += t.bytesDone;
      total += t.bytesTotal;
    }
    for (const t of running) {
      speed += t.speedBps;
      eta = Math.max(eta, t.etaSecs ?? 0);
    }
    const lastDone = store.transfers
      .filter((t) => ids.has(t.hostId) && t.state === 'done' && t.finishedAt)
      .sort((a, b) => (b.finishedAt ?? 0) - (a.finishedAt ?? 0))[0];
    return { live, running, pct: total ? Math.min(100, (done / total) * 100) : 0, speed, eta, lastDone, head: running[0] ?? live[0] };
  });

  function choose(id: string | null) {
    const side = picking;
    picking = null;
    pickQuery = '';
    if (side === 'left') {
      leftHost = id;
      leftPath = '';
      leftSel = [];
      return;
    }
    if (!id) return;
    const h = store.hostById(id);
    const live = self();
    live.hostId = id;
    live.path = null;
    rightPath = '';
    rightSel = [];
    if (live.kind === 'sftp' && h) live.title = h.label;
  }

  function addHost() {
    picking = null; // the host editor opens over the picker otherwise
    store.newHost();
  }

  function focusedPane(): PaneApi | undefined {
    return focused === 'left' ? leftPane : rightPane;
  }

  async function upload() {
    if (leftSel.length) {
      leftPane?.sendSelection();
      return;
    }
    if (leftRemote || !rightHost) {
      store.toast('info', t('sftp.upload.selectLeftFirst'));
      return;
    }
    const files = await pickFiles({ title: t('sftp.upload.pickTitle', { path: rightPath }) });
    if (!files.length || !rightPath) return;
    try {
      await api.transferStart({ hostId: rightHost, direction: 'upload', sources: files, destDir: rightPath });
      store.toast('info', files.length === 1 ? t('sftp.upload.startedOne', { name: shownName(baseName(files[0])) }) : t('sftp.upload.startedMany', { count: files.length }), host ? t('sftp.upload.toHost', { host: host.label, path: rightPath }) : t('sftp.upload.toServer', { path: rightPath }), {
        label: t('sftp.xbar.transfers'),
        run: () => store.openSection('transfers'),
      });
    } catch (e) {
      store.error(t('sftp.upload.failed'), e);
    }
  }

  function download() {
    if (!rightPane?.sendSelection()) store.toast('info', host ? t('sftp.download.selectFirst', { host: host.label }) : t('sftp.download.selectFirstServer'));
  }

  function permissions() {
    const p = focused === 'left' && leftRemote ? leftPane : rightPane;
    if (!p?.editPermissions()) store.toast('info', t('sftp.perm.selectFirst'), t('sftp.perm.remoteOnly'));
  }

  function refreshAll() {
    leftPane?.refresh();
    rightPane?.refresh();
  }

  function setFilter(v: string) {
    filter = v;
    leftPane?.setFilter(v);
    rightPane?.setFilter(v);
  }

  function onPaneFilter(side: 'left' | 'right', f: string) {
    paneFilter[side] = f;
    if (paneFilter.left === filter && paneFilter.right === filter) return;
    filter = paneFilter.left === paneFilter.right ? paneFilter.left : '';
  }

  function openSearch() {
    if (!rightHost) return;
    search = { pattern: '', dir: rightPath || '/', busy: false, results: null, error: null };
  }

  async function runSearch() {
    const s = search;
    const h = rightHost;
    if (!s || !h || !s.pattern.trim() || s.busy) return;
    s.busy = true;
    s.error = null;
    try {
      const results = await api.sftpSearch(h, s.dir.trim() || '/', s.pattern.trim());
      if (search === s) s.results = results;
    } catch (e) {
      if (search === s) s.error = errorMessage(e);
    } finally {
      s.busy = false;
    }
  }

  function reveal(p: string) {
    search = null;
    focused = 'right';
    rightPane?.reveal(p);
  }

  function hostLine(h: Host): string {
    const u = effectiveUser(store.library, h).user;
    return `${u ? u + '@' : ''}${hostAddress(h, store.library)}`;
  }

  function autofocus(node: HTMLInputElement) {
    node.focus();
  }
</script>

{#snippet hostList(includeLocal: boolean)}
  <div class="pick">
    <div class="psearch">
      <Icon name="search" size={14} />
      <input class="pinput" placeholder={t('sftp.pick.searchPlaceholder')} title={queryHint()} bind:value={pickQuery} use:autofocus aria-label={t('sftp.pick.searchAria', { hint: queryHint() })} spellcheck="false" />
    </div>
    <div class="list plist scroll">
      {#if includeLocal}
        <button class="lr" class:sel={leftHost === null && picking === 'left'} onclick={() => choose(null)}>
          <Icon name="home" size={16} />
          <div class="grow"><b>{t('sftp.pick.thisComputer')}</b><small>{t('sftp.pick.localFiles')}</small></div>
        </button>
      {/if}
      {#each hostsSorted as h (h.id)}
        {@const e = store.envOf(h)}
        {@const c = store.conn[h.id]?.state}
        <button class="lr" onclick={() => choose(h.id)}>
          <span class="dot {c === 'connected' ? '' : c === 'connecting' || c === 'authenticating' || c === 'reconnecting' ? 'warn' : 'off'}"></span>
          <div class="grow">
            <b>{h.label}{#if e !== 'none'}<span class="badge {e}">{e === 'production' ? 'prod' : e}</span>{/if}</b>
            <small class="mono">{hostLine(h)}</small>
          </div>
          <span class="mut when">{c === 'connected' ? t('sftp.pick.connected') : h.lastUsed ? fmtAgo(h.lastUsed) : ''}</span>
        </button>
      {:else}
        <div class="empty">
          <p>{pickQuery ? t('sftp.pick.noMatch') : t('sftp.pick.noHosts')}</p>
          {#if !pickQuery}<button class="btn sm" onclick={addHost}><Icon name="plus" size={13} />{t('sftp.newHost')}</button>{/if}
        </div>
      {/each}
    </div>
  </div>
{/snippet}

{#if tab.kind === 'sftp' && tab.deferred}
  <div class="deferred">
    <Icon name="folder" size={28} />
    <b>{tabTitle(tab)}</b>
    <span class="mut">{tab.path ? t('sftp.deferred.restoredPath', { path: shownName(tab.path) }) : t('sftp.deferred.restored')}</span>
    <button class="btn pri" onclick={() => store.updateTab(tab.id, { deferred: false })}><Icon name="bolt" size={14} />{t('common.actions.open')}</button>
  </div>
{:else if !rightHost}
  <div class="page">
    <div class="page-h">
      <h1>{t('sftp.title')}</h1>
      <span class="sub">{t('sftp.subtitle')}</span>
      <div class="acts"><button class="btn" onclick={() => store.newHost()}><Icon name="plus" size={14} />{t('sftp.newHost')}</button></div>
    </div>
    <div class="card pickcard">
      {@render hostList(false)}
    </div>
  </div>
{:else}
  <div class="sftp">
    <div class="tool">
      <button class="btn pri" onclick={upload} title={leftRemote ? t('sftp.tool.copyRightTitle', { host: host?.label ?? t('sftp.server') }) : t('sftp.tool.uploadTitle', { host: host?.label ?? t('sftp.server') })}>
        <Icon name={leftRemote ? 'right' : 'upload'} size={14} />{leftRemote ? t('sftp.tool.copyRight') : t('common.actions.upload')}
      </button>
      <button class="btn" onclick={download} disabled={!rightSel.length} title={leftRemote ? t('sftp.tool.copyLeftTitle', { target: leftLabel }) : t('sftp.tool.downloadTitle')}>
        <Icon name={leftRemote ? 'left' : 'download'} size={14} />{leftRemote ? t('sftp.tool.copyLeft') : t('common.actions.download')}
      </button>
      <span class="sep"></span>
      <button class="btn ghost" onclick={() => focusedPane()?.newFolder()}><Icon name="folder" size={14} />{t('sftp.tool.newFolder')}</button>
      <button class="btn ghost" onclick={permissions}><Icon name="perm" size={14} />{t('sftp.tool.permissions')}</button>
      <button class="btn ghost" onclick={refreshAll}><Icon name="refresh" size={14} />{t('common.actions.refresh')}</button>
      <div class="tright">
        <div class="fbox">
          <Icon name="filter" size={14} />
          <input placeholder={t('sftp.tool.filterPlaceholder')} value={filter} oninput={(e) => setFilter(e.currentTarget.value)} aria-label={t('sftp.tool.filterAria')} spellcheck="false" />
          {#if filter}<button class="iconbtn" title={t('common.actions.clear')} onclick={() => setFilter('')}><Icon name="x" size={12} /></button>{/if}
        </div>
        <button class="btn ghost" onclick={openSearch} title={t('sftp.tool.searchTitle')}><Icon name="search" size={14} />{t('sftp.tool.search')}</button>
      </div>
    </div>

    <div class="dual">
      <div class="side" class:focus={focused === 'left'} onpointerdown={() => (focused = 'left')} onfocusin={() => (focused = 'left')} role="presentation">
        <FilePane
          bind:this={leftPane}
          hostId={leftHost}
          label={leftLabel}
          peer={rightPath ? { hostId: rightHost, path: rightPath } : null}
          onpath={(p) => (leftPath = p)}
          onselect={(s) => (leftSel = s)}
          onfilter={(f) => onPaneFilter('left', f)}
          onlabel={() => (picking = 'left')}
        />
      </div>
      <div class="mid">
        <button class="arrow" title={t('sftp.tool.sendRight')} disabled={!leftSel.length || !rightPath} onclick={() => leftPane?.sendSelection()}>
          <Icon name="right" size={15} />
        </button>
        <button class="arrow" title={t('sftp.tool.sendLeft')} disabled={!rightSel.length || !leftPath} onclick={() => rightPane?.sendSelection()}>
          <Icon name="left" size={15} />
        </button>
      </div>
      <div class="side rem" class:prod class:focus={focused === 'right'} onpointerdown={() => (focused = 'right')} onfocusin={() => (focused = 'right')} role="presentation">
        <FilePane
          bind:this={rightPane}
          hostId={rightHost}
          path={tab.path ?? null}
          label={host?.label ?? t('sftp.server')}
          peer={leftPath ? { hostId: leftHost, path: leftPath } : null}
          onpath={(p) => {
            rightPath = p;
            self().path = p;
          }}
          onselect={(s) => (rightSel = s)}
          onfilter={(f) => onPaneFilter('right', f)}
          onlabel={() => (picking = 'right')}
        />
      </div>
    </div>

    <div class="xbar">
      {#if xfers.head}
        {@const x = xfers.head}
        <Icon name={x.direction === 'upload' ? 'upload' : x.direction === 'download' ? 'download' : 'swap'} size={15} class="acc" />
        <span class="ellipsis xname">{xfers.live.length > 1 ? t('sftp.xbar.andMore', { name: shownName(x.name), count: xfers.live.length - 1 }) : shownName(x.name)}</span>
        <div class="pb"><i style="width:{xfers.pct.toFixed(1)}%"></i></div>
        <span class="mut">
          {#if xfers.running.length}{xfers.eta ? t('sftp.xbar.rateEta', { rate: fmtRate(xfers.speed), eta: fmtDuration(xfers.eta) }) : fmtRate(xfers.speed)}{:else if x.state === 'paused'}{t('sftp.xbar.paused')}{:else}{t('sftp.xbar.queued')}{/if}
        </span>
      {:else}
        <Icon name="swap" size={15} class="mut" />
        <span class="mut ellipsis">
          {xfers.lastDone ? t('sftp.xbar.last', { name: shownName(xfers.lastDone.name), size: fmtBytes(xfers.lastDone.bytesTotal), ago: fmtAgo(xfers.lastDone.finishedAt) }) : t('sftp.xbar.idle')}
        </span>
      {/if}
      <span class="grow"></span>
      <button class="btn ghost sm" onclick={() => store.openSection('transfers')}><Icon name="swap" size={13} />{xfers.live.length ? t('sftp.xbar.queue', { count: xfers.live.length }) : t('sftp.xbar.transfers')}</button>
    </div>
  </div>
{/if}

{#if picking}
  <Modal title={picking === 'left' ? t('sftp.pick.titleLeft') : t('sftp.pick.titleRight')} icon="server" width={520} onclose={() => ((picking = null), (pickQuery = ''))}>
    {@render hostList(picking === 'left')}
  </Modal>
{/if}

{#if search}
  {@const s = search}
  <Modal title={host ? t('sftp.search.titleHost', { host: host.label }) : t('sftp.search.titleServer')} icon="search" width={680} onclose={() => (search = null)}>
    <div class="row">
      <div class="field grow">
        <label for="wm-sftp-q">{t('sftp.search.nameLabel')}</label>
        <input id="wm-sftp-q" class="input" bind:value={s.pattern} placeholder={t('sftp.search.namePlaceholder')} onkeydown={(e) => e.key === 'Enter' && runSearch()} use:autofocus spellcheck="false" />
      </div>
      <div class="field grow">
        <label for="wm-sftp-d">{t('sftp.search.folderLabel')}</label>
        <input id="wm-sftp-d" class="input mono" bind:value={s.dir} onkeydown={(e) => e.key === 'Enter' && runSearch()} spellcheck="false" />
      </div>
      <button class="btn pri sbtn" disabled={!s.pattern.trim() || s.busy} onclick={runSearch}>
        {#if s.busy}<span class="spinner"></span>{:else}<Icon name="search" size={14} />{/if}{t('common.actions.search')}
      </button>
    </div>
    {#if s.error}
      <div class="banner err"><Icon name="alert" size={14} />{s.error}</div>
    {:else if s.results}
      <div class="mut rcount">
        {s.results.length ? (s.results.length >= 500 ? t('sftp.search.resultsCapped', { count: s.results.length }) : t('sftp.search.results', { count: s.results.length })) : t('sftp.search.nothing')}
        {#if s.results.length >= 500}{t('sftp.search.capped', { count: 500 })}{/if}
      </div>
      {#if s.results.length}
        <div class="card results">
          <div class="list scroll">
            {#each s.results as r (r)}
              <div class="lr">
                <Icon name="file" size={15} />
                <div class="grow"><b class="mono rn">{shownName(baseName(r))}</b><small class="mono">{shownName(parentPath(r))}</small></div>
                <button class="btn sm ghost" title={t('sftp.search.copyPath')} onclick={() => copyText(r).then(() => store.toast('success', t('sftp.search.pathCopied')))}><Icon name="copy" size={13} /></button>
                <button class="btn sm" onclick={() => reveal(r)}><Icon name="folderOpen" size={13} />{t('sftp.search.reveal')}</button>
              </div>
            {/each}
          </div>
        </div>
      {/if}
    {:else}
      <p class="mut">{t('sftp.search.hint')}</p>
    {/if}
  </Modal>
{/if}

<style>
  .sftp { flex: 1; min-height: 0; display: flex; flex-direction: column; }
  .deferred { flex: 1; display: flex; flex-direction: column; align-items: center; justify-content: center; gap: 10px; color: var(--muted); padding: 24px; text-align: center; }
  .deferred b { color: var(--fg); font-size: 15px; }
  .tool { display: flex; align-items: center; flex-wrap: wrap; gap: 8px 6px; padding: 10px 14px; border-bottom: 1px solid var(--line); flex: none; min-width: 0; }
  .tool .sep { width: 1px; height: 20px; background: var(--line); margin: 0 4px; flex: none; }
  /* stays on the right, also when narrow windows wrap it to a second row */
  .tright { display: flex; align-items: center; gap: 6px; margin-left: auto; min-width: 0; }
  .fbox { display: flex; align-items: center; gap: 7px; height: 30px; width: 200px; flex: 0 1 200px; min-width: 110px; padding: 0 6px 0 10px; border-radius: var(--rad-s); background: var(--inp); border: 1px solid var(--line); color: var(--muted); }
  .fbox:focus-within { border-color: var(--accent); box-shadow: 0 0 0 3px var(--soft); }
  .fbox input { flex: 1; min-width: 0; background: none; border: none; outline: none; color: var(--fg); font-size: 12.5px; user-select: text; -webkit-user-select: text; }
  .fbox input::placeholder { color: var(--faint); }
  .fbox .iconbtn { width: 20px; height: 20px; }

  .dual { flex: 1; min-height: 0; display: grid; grid-template-columns: minmax(0, 1fr) 38px minmax(0, 1fr); }
  .side { display: flex; flex-direction: column; min-width: 0; min-height: 0; position: relative; overflow: hidden; }
  .side.rem.prod::before { content: ''; position: absolute; left: 0; right: 0; top: 0; height: 2px; background: var(--accent); z-index: 4; pointer-events: none; }
  .mid { display: flex; flex-direction: column; align-items: center; justify-content: center; gap: 10px; border-left: 1px solid var(--line); border-right: 1px solid var(--line); background: var(--panel); }
  .arrow { width: 28px; height: 28px; border-radius: 7px; border: 1px solid var(--line); background: var(--card); color: var(--muted); display: grid; place-items: center; cursor: pointer; }
  .arrow:hover:not(:disabled) { color: var(--accent); border-color: color-mix(in srgb, var(--accent) 50%, var(--line)); }
  .arrow:disabled { opacity: 0.35; cursor: default; }

  .xbar { display: flex; align-items: center; gap: 12px; padding: 7px 14px; border-top: 1px solid var(--line); font-size: 12px; flex: none; white-space: nowrap; min-width: 0; }
  .xbar .pb { max-width: 260px; }
  .xname { max-width: 320px; }

  .pickcard { flex: 1; min-height: 0; max-width: 720px; }
  .pick { display: flex; flex-direction: column; min-height: 0; flex: 1; }
  .psearch { display: flex; align-items: center; gap: 8px; padding: 10px 14px; border-bottom: 1px solid var(--line); color: var(--muted); flex: none; }
  .pinput { flex: 1; background: none; border: none; outline: none; color: var(--fg); font-size: 13px; user-select: text; -webkit-user-select: text; }
  .plist { flex: 1; min-height: 0; max-height: 60vh; }
  .plist .lr { width: 100%; background: none; border: none; border-bottom: 1px solid var(--line2); text-align: left; cursor: pointer; color: var(--fg); }
  .plist .lr :global(svg) { color: var(--muted); }
  .plist .lr b .badge { margin-left: 7px; vertical-align: 1px; }
  .plist .when { font-size: 11.5px; flex: none; }
  .sbtn { align-self: flex-end; height: 32px; }
  .rcount { font-size: 12px; }
  .results { max-height: 46vh; }
  .results .lr :global(svg) { color: var(--muted); flex: none; }
  .rn { font-size: 12.5px; }
</style>
