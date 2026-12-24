<script lang="ts">
  // Saved tunnels (local -L, remote -R, dynamic SOCKS -D) with live status, plus a create/edit form.
  import { onMount, untrack } from 'svelte';
  import Icon from '../components/Icon.svelte';
  import Trans from '../components/Trans.svelte';
  import { api, errorKind, errorMessage, openUrl } from '../lib/api';
  import { t } from '../lib/i18n.svelte';
  import { fmtBytes, store } from '../lib/state.svelte';
  import type * as T from '../lib/types';
  import HostsConfirm from './parts/HostsConfirm.svelte';
  import { ENV_BADGE, TUNNEL_LETTER, deepCopy, hostPort, isLoopback, isValidPort, tunnelMapping } from './parts/HostsUtil';

  const blank = (hostId?: string): T.Tunnel => ({
    id: '',
    name: '',
    hostId: (hostId && store.hostById(hostId) ? hostId : null) ?? [...store.library.hosts].filter((h) => !h.archived).sort((a, b) => a.label.localeCompare(b.label))[0]?.id ?? '',
    kind: 'local',
    bindAddress: '127.0.0.1',
    bindPort: 8080,
    destHost: 'localhost',
    destPort: 80,
    autoStart: false,
    updatedAt: 0,
  });

  const first = blank();
  let draft = $state<T.Tunnel>(first);
  let original = $state(JSON.stringify(first));
  let error = $state<string | null>(null);
  let saving = $state(false);
  let starting = $state<Record<string, boolean>>({});
  let publicConfirm = $state<{ tunnel: T.Tunnel; message: string } | null>(null);
  let deleting = $state<T.Tunnel | null>(null);
  let nameEl: HTMLInputElement | undefined = $state();
  /** The name a preset filled in, so the next preset may replace it but a typed one stays. */
  let presetName = '';
  let lastPreset: Preset | null = null;

  type Preset = { label: string; kind: 'local' | 'dynamic'; port: number; bind?: number; hint: string };
  const PRESETS: Preset[] = [
    { label: 'PostgreSQL', kind: 'local', port: 5432, get hint() { return t('tunnels.presets.postgres'); } },
    { label: 'MySQL', kind: 'local', port: 3306, get hint() { return t('tunnels.presets.mysql'); } },
    { label: 'Redis', kind: 'local', port: 6379, get hint() { return t('tunnels.presets.onServer', { name: 'Redis' }); } },
    { label: 'MongoDB', kind: 'local', port: 27017, get hint() { return t('tunnels.presets.onServer', { name: 'MongoDB' }); } },
    { label: 'HTTP', kind: 'local', port: 80, bind: 8080, get hint() { return t('tunnels.presets.http80'); } },
    { label: 'HTTP', kind: 'local', port: 8080, get hint() { return t('tunnels.presets.http8080'); } },
    { label: 'Kubernetes API', kind: 'local', port: 6443, get hint() { return t('tunnels.presets.kubernetes'); } },
    { label: 'SOCKS', kind: 'dynamic', port: 1080, get hint() { return t('tunnels.presets.socks'); } },
  ];

  const hosts = $derived([...store.library.hosts].filter((h) => !h.archived || h.id === draft.hostId).sort((a, b) => a.label.localeCompare(b.label)));
  const tunnels = $derived([...store.tunnels].sort((a, b) => a.name.localeCompare(b.name)));
  const running = $derived(tunnels.filter((t) => store.tunnelStatus[t.id]?.status === 'running').length);
  const dirty = $derived(JSON.stringify(draft) !== original);
  const isNew = $derived(!draft.id);
  const draftRunning = $derived(!!draft.id && store.tunnelStatus[draft.id]?.status === 'running');
  const publicBind = $derived(!isLoopback(draft.bindAddress));

  const conflict = $derived.by(() => {
    if (!isValidPort(draft.bindPort)) return null;
    return (
      store.tunnels.find((t) => {
        if (t.id === draft.id || t.bindPort !== draft.bindPort) return false;
        const sameSide = (t.kind === 'remote') === (draft.kind === 'remote');
        if (!sameSide) return false;
        if (draft.kind === 'remote' && t.hostId !== draft.hostId) return false;
        const a = t.bindAddress || '127.0.0.1';
        const b = draft.bindAddress || '127.0.0.1';
        return a === b || a === '0.0.0.0' || b === '0.0.0.0' || a === '::' || b === '::';
      }) ?? null
    );
  });

  // keep the default host valid once the library has loaded
  onMount(() => {
    if (!draft.hostId && hosts.length) {
      draft.hostId = hosts[0].id;
      original = JSON.stringify(draft);
    }
  });

  function hostLabel(id: string): string {
    return store.hostById(id)?.label ?? t('tunnels.missingHost');
  }

  function edit(t: T.Tunnel) {
    draft = deepCopy(t);
    original = JSON.stringify(draft);
    error = null;
    presetName = '';
    lastPreset = null;
  }

  function newTunnel(hostId?: string) {
    draft = blank(hostId);
    original = JSON.stringify(draft);
    error = null;
    presetName = '';
    lastPreset = null;
    setTimeout(() => nameEl?.focus(), 20);
  }

  async function confirmLeave(): Promise<boolean> {
    if (!dirty) return true;
    return store.confirm(t('tunnels.discard.title'), draft.name.trim() ? t('tunnels.discard.named', { name: draft.name.trim() }) : isNew ? t('tunnels.discard.new') : t('tunnels.discard.this'), t('tunnels.discard.confirm'), true);
  }

  async function select(t: T.Tunnel) {
    if (t.id === draft.id) return;
    if (await confirmLeave()) edit(t);
  }

  async function startNew(hostId?: string) {
    if (await confirmLeave()) newTunnel(hostId);
  }

  // other pages open this one with { path: 'new' } or { path: 'new:<hostId>' }
  $effect(() => {
    const tab = store.tabs.find((t) => t.kind === 'section' && t.section === 'tunnels');
    const want = tab?.path;
    if (!tab || !want) return;
    tab.path = null;
    if (want === 'new' || want.startsWith('new:')) untrack(() => startNew(want.startsWith('new:') ? want.slice(4) : undefined));
  });

  /** The preferred local port, or a nearby one when a saved tunnel already listens there. */
  function freePort(want: number, kind: T.TunnelKind): number {
    const taken = new Set(store.tunnels.filter((t) => t.id !== draft.id && (t.kind === 'remote') === (kind === 'remote')).map((t) => t.bindPort));
    if (!taken.has(want)) return want;
    for (const p of [want + 10000, want + 1, want + 2, want + 3]) if (p <= 65535 && !taken.has(p)) return p;
    return want;
  }

  function presetOn(p: Preset): boolean {
    return p.kind === 'dynamic' ? draft.kind === 'dynamic' && draft.bindPort === 1080 : draft.kind === 'local' && draft.destPort === p.port;
  }

  function applyPreset(p: Preset) {
    draft.kind = p.kind;
    if (p.kind === 'dynamic') {
      draft.destHost = '';
      draft.destPort = 0;
      draft.bindPort = freePort(p.port, 'dynamic');
    } else {
      if (!draft.destHost.trim()) draft.destHost = 'localhost';
      draft.destPort = p.port;
      draft.bindPort = freePort(p.bind ?? p.port, 'local');
    }
    lastPreset = p;
    renamePreset(true);
    error = null;
  }

  /** Keeps a preset-made name in step with the host; a name the user typed is left alone. */
  function renamePreset(force = false) {
    const p = lastPreset;
    if (!p || !(force ? !draft.name.trim() || draft.name === presetName : draft.name === presetName)) return;
    const via = { label: p.label, host: hostLabel(draft.hostId) };
    draft.name = p.kind === 'dynamic' ? t('tunnels.presetNameProxy', via) : t('tunnels.presetName', via);
    presetName = draft.name;
  }

  function setKind(k: T.TunnelKind) {
    if (draft.kind === k) return;
    draft.kind = k;
    if (k === 'dynamic') {
      draft.destHost = '';
      draft.destPort = 0;
      if (draft.bindPort === 8080) draft.bindPort = 1080;
    } else {
      if (!draft.destHost) draft.destHost = 'localhost';
      if (!draft.destPort) draft.destPort = k === 'remote' ? 8080 : 80;
      if (draft.bindPort === 1080) draft.bindPort = k === 'remote' ? 9000 : 8080;
    }
  }

  function validate(): string | null {
    if (!draft.hostId || !store.hostById(draft.hostId)) return t('tunnels.validate.host');
    if (!isValidPort(draft.bindPort)) return t('tunnels.validate.bindPort');
    if (/\s/.test(draft.bindAddress)) return t('tunnels.validate.bindAddress');
    if (draft.kind !== 'dynamic') {
      if (!draft.destHost.trim()) return t('tunnels.validate.destHost');
      if (/\s/.test(draft.destHost.trim())) return t('tunnels.validate.destHostSpaces');
      if (!isValidPort(draft.destPort)) return t('tunnels.validate.destPort');
    }
    return null;
  }

  async function save(andStart: boolean) {
    error = validate();
    if (error || saving) return;
    saving = true;
    try {
      const copy = deepCopy($state.snapshot(draft) as T.Tunnel);
      copy.bindAddress = copy.bindAddress.trim() || '127.0.0.1';
      copy.destHost = copy.destHost.trim();
      copy.name = copy.name.trim() || defaultName(copy);
      const saved = await api.tunnelSave(copy);
      store.toast('success', isNew ? t('tunnels.saved.new', { name: saved.name }) : t('tunnels.saved.existing', { name: saved.name }), draftRunning ? t('tunnels.saved.restart') : undefined);
      edit(saved);
      if (andStart && store.tunnelStatus[saved.id]?.status !== 'running') await start(saved);
    } catch (e) {
      error = errorMessage(e);
    } finally {
      saving = false;
    }
  }

  function defaultName(tun: T.Tunnel): string {
    const h = hostLabel(tun.hostId);
    if (tun.kind === 'dynamic') return t('tunnels.defaultNameSocks', { host: h });
    return `${h} ${tun.destPort}`;
  }

  async function start(tun: T.Tunnel, allowPublic = false) {
    starting[tun.id] = true;
    try {
      const s = await api.tunnelStart(tun.id, allowPublic);
      store.tunnelStatus[s.id] = s;
    } catch (e) {
      if (!allowPublic && errorKind(e) === 'invalid' && /other machines/i.test(errorMessage(e))) {
        publicConfirm = { tunnel: tun, message: errorMessage(e) };
      } else {
        store.error(t('tunnels.startFailed', { name: tun.name }), e);
      }
    } finally {
      delete starting[tun.id];
    }
  }

  async function stop(tun: T.Tunnel) {
    starting[tun.id] = true;
    try {
      await api.tunnelStop(tun.id);
    } catch (e) {
      store.error(t('tunnels.stopFailed', { name: tun.name }), e);
    } finally {
      delete starting[tun.id];
    }
  }

  async function toggleAuto(tun: T.Tunnel) {
    try {
      // saves the stored tunnel with only the switch changed
      const saved = await api.tunnelSave({ ...deepCopy(tun), autoStart: !tun.autoStart });
      if (draft.id === tun.id) {
        // the form's other unsaved edits stay unsaved
        const base = JSON.parse(original) as T.Tunnel;
        base.autoStart = saved.autoStart;
        base.updatedAt = saved.updatedAt;
        original = JSON.stringify(base);
        draft.autoStart = saved.autoStart;
        draft.updatedAt = saved.updatedAt;
      }
    } catch (e) {
      store.error(t('tunnels.saveFailed'), e);
    }
  }

  function browserUrl(t: T.Tunnel, s: T.TunnelStatus | undefined): string {
    const addr = ['0.0.0.0', '::', ''].includes(t.bindAddress) ? '127.0.0.1' : t.bindAddress;
    // the tunnel only forwards bytes: a TLS port on the far side needs the browser to speak TLS
    const scheme = t.destPort === 443 || t.destPort === 8443 ? 'https' : 'http';
    return `${scheme}://${hostPort(addr, s?.boundPort ?? t.bindPort)}/`;
  }

  async function openBrowser(tun: T.Tunnel) {
    try {
      await openUrl(browserUrl(tun, store.tunnelStatus[tun.id]));
    } catch (e) {
      store.error(t('tunnels.browserFailed'), e);
    }
  }

  async function remove(tun: T.Tunnel) {
    const snap = deepCopy(tun);
    try {
      if (store.tunnelStatus[tun.id]?.status === 'running') await api.tunnelStop(tun.id);
      await api.tunnelDelete(tun.id);
      deleting = null;
      if (draft.id === tun.id) newTunnel();
      store.toast('success', t('tunnels.delete.done', { name: tun.name }), undefined, {
        label: t('common.actions.undo'),
        undoesDelete: true,
        run: () => {
          api.tunnelSave(snap).catch((e) => store.error(t('tunnels.delete.restoreFailed'), e));
        },
      });
    } catch (e) {
      store.error(t('tunnels.delete.failed'), e);
    }
  }

  function rowMenu(e: MouseEvent, tun: T.Tunnel) {
    const s = store.tunnelStatus[tun.id];
    const on = s?.status === 'running';
    store.openMenu(e, [
      { header: tun.name },
      on ? { label: t('common.actions.stop'), icon: 'pause', run: () => stop(tun) } : { label: t('common.actions.start'), icon: 'play', run: () => start(tun) },
      { label: t('tunnels.openBrowser'), icon: 'external', disabled: !on || tun.kind !== 'local', run: () => openBrowser(tun) },
      { label: t('common.actions.edit'), icon: 'edit', run: () => select(tun) },
      { label: tun.autoStart ? t('tunnels.autoStartOff') : t('tunnels.autoStart'), icon: 'bolt', run: () => toggleAuto(tun) },
      { separator: true },
      { label: t('tunnels.menuDelete'), icon: 'trash', danger: true, run: () => (deleting = tun) },
    ]);
  }

  const LISTEN: Record<T.TunnelKind, string> = {
    get local() { return t('tunnels.form.listenLocal'); },
    get remote() { return t('tunnels.form.listenRemote'); },
    get dynamic() { return t('tunnels.form.listenDynamic'); },
  };
  const DEST: Record<T.TunnelKind, string> = {
    get local() { return t('tunnels.form.destLocal'); },
    get remote() { return t('tunnels.form.destRemote'); },
    dynamic: '',
  };
</script>

<div class="page">
  <div class="page-h">
    <h1>{t('tunnels.title')}</h1>
    <span class="sub">{t('tunnels.count.saved', { count: tunnels.length })} · {t('tunnels.count.running', { count: running })}</span>
    <div class="acts"><button class="btn pri" onclick={() => startNew()}><Icon name="plus" size={15} />{t('tunnels.new')}</button></div>
  </div>

  <div class="cols">
    <div class="card lc">
      <div class="hd">{t('tunnels.list.title')}<span class="grow"></span><span class="mut">{t('tunnels.list.autoStart')}</span></div>
      {#if tunnels.length}
        <div class="scroll">
          {#each tunnels as tun (tun.id)}
            {@const s = store.tunnelStatus[tun.id]}
            {@const st = s?.status ?? 'stopped'}
            {@const h = store.hostById(tun.hostId)}
            {@const env = store.envOf(h)}
            {@const pub = !isLoopback(tun.bindAddress)}
            <div
              class="tun {st}"
              class:pub
              class:sel={draft.id === tun.id}
              role="button"
              tabindex="0"
              onclick={() => select(tun)}
              onkeydown={(e) => (e.key === 'Enter' || e.key === ' ') && e.target === e.currentTarget && (e.preventDefault(), select(tun))}
              oncontextmenu={(e) => rowMenu(e, tun)}
            >
              <span class="ty" title={t(`tunnels.kindTitle.${tun.kind}`)}>{TUNNEL_LETTER[tun.kind]}</span>
              <div class="mid">
                <b class="row">{tun.name}{#if env !== 'none'}<span class="badge {env}">{ENV_BADGE[env]}</span>{/if}</b>
                <small>{tunnelMapping(tun, h?.label ?? t('tunnels.missingHost'))}</small>
              </div>
              <div class="stc">
                {#if pub}<span class="chip warn" title={t('tunnels.list.public')}>⚠ {['0.0.0.0', '::'].includes(tun.bindAddress) ? t('tunnels.list.allInterfaces') : tun.bindAddress}</span>{/if}
                {#if st === 'running'}
                  <span class="chip ok" title={t('tunnels.list.traffic', { in: fmtBytes(s?.bytesIn), out: fmtBytes(s?.bytesOut) })}>
                    ● {s?.connections ? t('tunnels.list.connections', { count: s.connections }) : t('tunnels.list.idle')}{s && s.bytesIn + s.bytesOut > 0 ? ` · ↓${fmtBytes(s.bytesIn)} ↑${fmtBytes(s.bytesOut)}` : ''}
                  </span>
                {:else if st === 'starting'}
                  <span class="chip info"><span class="spinner sm"></span>{t('tunnels.list.starting')}</span>
                {:else if st === 'error'}
                  <span class="chip warn err" title={s?.error ?? ''}>{s?.error ? t('tunnels.list.errorDetail', { detail: s.error }) : t('tunnels.list.error')}</span>
                {:else}
                  <span class="chip off">{t('tunnels.list.stopped')}</span>
                {/if}
              </div>
              <button
                class="toggle"
                class:on={tun.autoStart}
                role="switch"
                aria-checked={tun.autoStart}
                aria-label={t('tunnels.autoStartNamed', { name: tun.name })}
                title={t('tunnels.autoStart')}
                onclick={(e) => { e.stopPropagation(); toggleAuto(tun); }}
              ></button>
              <div class="btns">
                {#if st === 'running' && tun.kind === 'local'}
                  <button class="iconbtn" title={t('tunnels.openUrl', { url: browserUrl(tun, s) })} aria-label={t('tunnels.openBrowser')} onclick={(e) => { e.stopPropagation(); openBrowser(tun); }}><Icon name="external" size={14} /></button>
                {/if}
                {#if st === 'running' || st === 'starting'}
                  <button class="btn sm" disabled={starting[tun.id]} onclick={(e) => { e.stopPropagation(); stop(tun); }}>{t('common.actions.stop')}</button>
                {:else}
                  <button class="btn sm pri" disabled={starting[tun.id]} onclick={(e) => { e.stopPropagation(); start(tun); }}>{#if starting[tun.id]}<span class="spinner sm"></span>{/if}{t('common.actions.start')}</button>
                {/if}
              </div>
            </div>
          {/each}
        </div>
      {:else}
        <div class="empty">
          <Icon name="tunnel" size={28} class="acc" />
          <h3>{t('tunnels.empty.title')}</h3>
          <p>{t('tunnels.empty.body')}</p>
          {#if store.library.hosts.length}<p class="faint">{t('tunnels.empty.hint')}</p>{/if}
        </div>
      {/if}
    </div>

    <div class="card rc">
      <div class="hd">{isNew ? t('tunnels.new') : t('tunnels.edit')}{#if dirty && !isNew}<span class="chip off">{t('tunnels.unsaved')}</span>{/if}{#if draftRunning}<span class="chip ok">{t('tunnels.running')}</span>{/if}</div>
      {#if !store.library.hosts.length}
        <div class="empty">
          <Icon name="server" size={22} />
          <p>{t('tunnels.noHosts')}</p>
          <button class="btn sm pri" onclick={() => store.newHost()}><Icon name="plus" size={13} />{t('tunnels.newHost')}</button>
        </div>
      {:else}
        <div class="bd form">
          <div class="field">
            <span class="label">{t('tunnels.form.startFrom')}</span>
            <div class="chips presets" role="group" aria-label={t('tunnels.form.presets')}>
              {#each PRESETS as p (p.label + p.port)}
                <button class:on={presetOn(p)} title={p.hint} onclick={() => applyPreset(p)}>{p.label}<span class="pp">{p.port}</span></button>
              {/each}
            </div>
          </div>
          <div class="field">
            <span class="label">{t('tunnels.form.type')}</span>
            <div class="seg" role="radiogroup" aria-label={t('tunnels.form.typeLabel')}>
              <button class:on={draft.kind === 'local'} role="radio" aria-checked={draft.kind === 'local'} onclick={() => setKind('local')} title="ssh -L">{t('tunnels.kind.local')}</button>
              <button class:on={draft.kind === 'remote'} role="radio" aria-checked={draft.kind === 'remote'} onclick={() => setKind('remote')} title="ssh -R">{t('tunnels.kind.remote')}</button>
              <button class:on={draft.kind === 'dynamic'} role="radio" aria-checked={draft.kind === 'dynamic'} onclick={() => setKind('dynamic')} title="ssh -D">{t('tunnels.kind.dynamic')}</button>
            </div>
          </div>
          <div class="field">
            <label for="tu-name">{t('tunnels.form.name')}</label>
            <input id="tu-name" bind:this={nameEl} class="input" bind:value={draft.name} placeholder={defaultName(draft)} />
          </div>
          <div class="field">
            <label for="tu-host">{t('tunnels.form.host')}</label>
            <select id="tu-host" class="input" bind:value={draft.hostId} onchange={() => renamePreset()}>
              {#each hosts as h (h.id)}<option value={h.id}>{store.envOf(h) === 'production' ? t('tunnels.form.hostProd', { name: h.label }) : h.label}</option>{/each}
            </select>
          </div>
          <div class="hp">
            <div class="field">
              <label for="tu-bind">{LISTEN[draft.kind]}</label>
              <input id="tu-bind" class="input mono" bind:value={draft.bindAddress} placeholder="127.0.0.1" />
            </div>
            <div class="field">
              <label for="tu-bport">{t('tunnels.form.port')}</label>
              <input id="tu-bport" class="input mono" type="number" min="1" max="65535" bind:value={draft.bindPort} />
            </div>
          </div>
          {#if draft.kind !== 'dynamic'}
            <div class="hp">
              <div class="field">
                <label for="tu-dest">{DEST[draft.kind]}</label>
                <input id="tu-dest" class="input mono" bind:value={draft.destHost} placeholder="localhost" />
              </div>
              <div class="field">
                <label for="tu-dport">{t('tunnels.form.port')}</label>
                <input id="tu-dport" class="input mono" type="number" min="1" max="65535" bind:value={draft.destPort} />
              </div>
            </div>
          {/if}

          {#if publicBind}
            <div class="banner warn">
              <Icon name="alert" />
              <span>{draft.kind === 'remote' ? t('tunnels.form.publicRemote', { addr: draft.bindAddress }) : t('tunnels.form.publicLocal', { addr: draft.bindAddress })}</span>
            </div>
          {:else}
            <div class="banner">
              <Icon name="shield" class="acc" />
              <span>{draft.kind === 'remote' ? t('tunnels.form.privateRemote') : t('tunnels.form.privateLocal')}</span>
            </div>
          {/if}
          {#if conflict}
            <div class="banner warn"><Icon name="alert" /><span>{t('tunnels.form.conflict', { port: String(draft.bindPort), name: conflict.name })}</span></div>
          {/if}

          <div class="card inner">
            <div class="opt">
              <div class="t"><b>{t('tunnels.autoStart')}</b><small>{t('tunnels.form.autoStartHint')}</small></div>
              <button class="toggle" class:on={draft.autoStart} role="switch" aria-checked={draft.autoStart} aria-label={t('tunnels.autoStart')} onclick={() => (draft.autoStart = !draft.autoStart)}></button>
            </div>
          </div>

          {#if error}<div class="banner err"><Icon name="alert" /><span class="selectable">{error}</span></div>{/if}

          <div class="acts">
            {#if !isNew}<button class="btn ghost danger" onclick={() => (deleting = store.tunnels.find((t) => t.id === draft.id) ?? null)}><Icon name="trash" size={14} />{t('common.actions.delete')}</button>{/if}
            <span class="grow"></span>
            {#if dirty || !isNew}<button class="btn" onclick={() => newTunnel(isNew ? draft.hostId : undefined)}>{isNew ? t('common.actions.clear') : t('common.actions.cancel')}</button>{/if}
            <button class="btn" onclick={() => save(false)} disabled={saving || (!dirty && !isNew)}>{t('common.actions.save')}</button>
            {#if !draftRunning}
              <button class="btn pri" onclick={() => save(true)} disabled={saving}>{#if saving}<span class="spinner"></span>{:else}<Icon name="check" size={14} />{/if}{t('tunnels.form.saveStart')}</button>
            {/if}
          </div>
        </div>
      {/if}
    </div>
  </div>
</div>

{#if publicConfirm}
  {@const pc = publicConfirm}
  {@const h = store.hostById(pc.tunnel.hostId)}
  {@const addr = hostPort(pc.tunnel.bindAddress, pc.tunnel.bindPort)}
  {@const dest = hostPort(pc.tunnel.destHost, pc.tunnel.destPort)}
  <HostsConfirm
    title={t('tunnels.public.title')}
    confirmLabel={t('tunnels.public.confirm')}
    typeToConfirm={store.envOf(h) === 'production' ? pc.tunnel.name : null}
    onconfirm={async () => {
      const t = pc.tunnel;
      publicConfirm = null;
      await start(t, true);
    }}
    oncancel={() => (publicConfirm = null)}
  >
    <p>{pc.message}</p>
    <p class="pubp">
      {#if pc.tunnel.kind === 'remote'}<Trans k="tunnels.public.bodyRemote" p={{ addr, host: h?.label ?? t('tunnels.public.theServer'), dest }} />
      {:else if pc.tunnel.kind === 'dynamic'}<Trans k="tunnels.public.bodyDynamic" p={{ addr }} />
      {:else}<Trans k="tunnels.public.bodyLocal" p={{ addr, dest }} />{/if}
    </p>
  </HostsConfirm>
{/if}

{#if deleting}
  {@const tun = deleting}
  <HostsConfirm title={t('tunnels.delete.title', { name: tun.name })} confirmLabel={t('tunnels.delete.confirm')} onconfirm={() => remove(tun)} oncancel={() => (deleting = null)}>
    <p>{store.tunnelStatus[tun.id]?.status === 'running' ? t('tunnels.delete.bodyRunning') : t('tunnels.delete.body')}</p>
  </HostsConfirm>
{/if}

<style>
  .cols { display: flex; gap: 14px; flex: 1; min-height: 0; flex-wrap: wrap; }
  .lc { flex: 1.55 1 460px; min-height: 240px; }
  .rc { flex: 1 1 320px; overflow: auto; }
  .tun { display: grid; grid-template-columns: 30px minmax(0, 1fr) auto auto auto; gap: 12px; align-items: center; padding: 11px 14px; border-bottom: 1px solid var(--line2); font-size: 12.5px; cursor: default; outline: none; }
  .tun:last-child { border-bottom: none; }
  .tun:hover { background: color-mix(in srgb, var(--fg) 3%, transparent); }
  .tun:focus-visible { box-shadow: inset 0 0 0 1px var(--accent); }
  .tun.sel { background: var(--soft2); box-shadow: inset 2px 0 0 var(--accent); }
  .ty { width: 28px; height: 28px; border-radius: var(--rad-s); display: grid; place-items: center; font: 700 12px var(--mono); background: var(--soft); color: var(--accent); }
  .tun.stopped .ty, .tun.error .ty { background: var(--line2); color: var(--muted); }
  .tun.pub .ty { background: rgba(227, 179, 65, 0.14); color: var(--warn); }
  .tun.stopped .mid { opacity: 0.8; }
  .mid { min-width: 0; }
  .mid b { font-weight: 650; white-space: nowrap; }
  .mid small { display: block; color: var(--muted); font: 11.5px var(--mono); white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
  .stc { display: flex; gap: 6px; align-items: center; justify-content: flex-end; min-width: 0; }
  .chip.err { max-width: 220px; overflow: hidden; text-overflow: ellipsis; }
  .btns { display: flex; gap: 4px; align-items: center; justify-content: flex-end; min-width: 64px; }
  .spinner.sm { width: 10px; height: 10px; border-width: 1.5px; }
  .form { gap: 13px; }
  .hp { display: grid; grid-template-columns: minmax(0, 1fr) 86px; gap: 12px; }
  .inner { border-radius: var(--rad-s); }
  .acts { display: flex; gap: 8px; align-items: center; }
  .presets { gap: 5px; }
  .presets button { display: inline-flex; align-items: center; gap: 5px; padding: 3px 9px; font-size: 11.5px; }
  .presets .pp { font: 10.5px var(--mono); opacity: 0.7; }
  .pubp :global(code) { font: inherit; font-family: var(--mono); }
</style>
