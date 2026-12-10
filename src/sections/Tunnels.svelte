<script lang="ts">
  // Saved tunnels (local -L, remote -R, dynamic SOCKS -D) with live status, plus a create/edit form.
  import { onMount, untrack } from 'svelte';
  import Icon from '../components/Icon.svelte';
  import { api, errorKind, errorMessage, openUrl } from '../lib/api';
  import { fmtBytes, store } from '../lib/state.svelte';
  import type * as T from '../lib/types';
  import HostsConfirm from './parts/HostsConfirm.svelte';
  import { ENV_BADGE, TUNNEL_LETTER, deepCopy, hostPort, isLoopback, isValidPort, plural, tunnelMapping } from './parts/HostsUtil';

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
    { label: 'PostgreSQL', kind: 'local', port: 5432, hint: 'Database on the server, at localhost:5432 here' },
    { label: 'MySQL', kind: 'local', port: 3306, hint: 'MySQL or MariaDB on the server' },
    { label: 'Redis', kind: 'local', port: 6379, hint: 'Redis on the server' },
    { label: 'MongoDB', kind: 'local', port: 27017, hint: 'MongoDB on the server' },
    { label: 'HTTP', kind: 'local', port: 80, bind: 8080, hint: 'A web server on port 80, opened here on 8080' },
    { label: 'HTTP', kind: 'local', port: 8080, hint: 'An app or dashboard on port 8080' },
    { label: 'Kubernetes API', kind: 'local', port: 6443, hint: 'kubectl through the server; point kubeconfig at https://127.0.0.1:6443' },
    { label: 'SOCKS', kind: 'dynamic', port: 1080, hint: 'Browse through the server: a SOCKS5 proxy at 127.0.0.1:1080' },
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
    return store.hostById(id)?.label ?? 'missing host';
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
    return store.confirm('Discard changes?', `Your changes to ${draft.name.trim() ? `“${draft.name.trim()}”` : isNew ? 'the new tunnel' : 'this tunnel'} haven't been saved.`, 'Discard', true);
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
    draft.name = `${p.label}${p.kind === 'dynamic' ? ' proxy' : ''} via ${hostLabel(draft.hostId)}`;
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
    if (!draft.hostId || !store.hostById(draft.hostId)) return 'Pick the host the tunnel goes through.';
    if (!isValidPort(draft.bindPort)) return 'The listening port must be between 1 and 65535.';
    if (/\s/.test(draft.bindAddress)) return "The listening address can't contain spaces.";
    if (draft.kind !== 'dynamic') {
      if (!draft.destHost.trim()) return 'Enter the destination host.';
      if (/\s/.test(draft.destHost.trim())) return "The destination host can't contain spaces.";
      if (!isValidPort(draft.destPort)) return 'The destination port must be between 1 and 65535.';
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
      store.toast('success', isNew ? `Tunnel “${saved.name}” saved` : `Saved “${saved.name}”`, draftRunning ? 'Restart it to apply the changes.' : undefined);
      edit(saved);
      if (andStart && store.tunnelStatus[saved.id]?.status !== 'running') await start(saved);
    } catch (e) {
      error = errorMessage(e);
    } finally {
      saving = false;
    }
  }

  function defaultName(t: T.Tunnel): string {
    const h = hostLabel(t.hostId);
    if (t.kind === 'dynamic') return `SOCKS via ${h}`;
    return `${h} ${t.destPort}`;
  }

  async function start(t: T.Tunnel, allowPublic = false) {
    starting[t.id] = true;
    try {
      const s = await api.tunnelStart(t.id, allowPublic);
      store.tunnelStatus[s.id] = s;
    } catch (e) {
      if (!allowPublic && errorKind(e) === 'invalid' && /other machines/i.test(errorMessage(e))) {
        publicConfirm = { tunnel: t, message: errorMessage(e) };
      } else {
        store.error(`Could not start ${t.name}`, e);
      }
    } finally {
      delete starting[t.id];
    }
  }

  async function stop(t: T.Tunnel) {
    starting[t.id] = true;
    try {
      await api.tunnelStop(t.id);
    } catch (e) {
      store.error(`Could not stop ${t.name}`, e);
    } finally {
      delete starting[t.id];
    }
  }

  async function toggleAuto(t: T.Tunnel) {
    try {
      // saves the stored tunnel with only the switch changed
      const saved = await api.tunnelSave({ ...deepCopy(t), autoStart: !t.autoStart });
      if (draft.id === t.id) {
        // the form's other unsaved edits stay unsaved
        const base = JSON.parse(original) as T.Tunnel;
        base.autoStart = saved.autoStart;
        base.updatedAt = saved.updatedAt;
        original = JSON.stringify(base);
        draft.autoStart = saved.autoStart;
        draft.updatedAt = saved.updatedAt;
      }
    } catch (e) {
      store.error('Tunnel not saved', e);
    }
  }

  function browserUrl(t: T.Tunnel, s: T.TunnelStatus | undefined): string {
    const addr = ['0.0.0.0', '::', ''].includes(t.bindAddress) ? '127.0.0.1' : t.bindAddress;
    // the tunnel only forwards bytes: a TLS port on the far side needs the browser to speak TLS
    const scheme = t.destPort === 443 || t.destPort === 8443 ? 'https' : 'http';
    return `${scheme}://${hostPort(addr, s?.boundPort ?? t.bindPort)}/`;
  }

  async function openBrowser(t: T.Tunnel) {
    try {
      await openUrl(browserUrl(t, store.tunnelStatus[t.id]));
    } catch (e) {
      store.error('Could not open the browser', e);
    }
  }

  async function remove(t: T.Tunnel) {
    const snap = deepCopy(t);
    try {
      if (store.tunnelStatus[t.id]?.status === 'running') await api.tunnelStop(t.id);
      await api.tunnelDelete(t.id);
      deleting = null;
      if (draft.id === t.id) newTunnel();
      store.toast('success', `Deleted “${t.name}”`, undefined, {
        label: 'Undo',
        run: () => {
          api.tunnelSave(snap).catch((e) => store.error('Tunnel not restored', e));
        },
      });
    } catch (e) {
      store.error('Tunnel not deleted', e);
    }
  }

  function rowMenu(e: MouseEvent, t: T.Tunnel) {
    const s = store.tunnelStatus[t.id];
    const on = s?.status === 'running';
    store.openMenu(e, [
      { header: t.name },
      on ? { label: 'Stop', icon: 'pause', run: () => stop(t) } : { label: 'Start', icon: 'play', run: () => start(t) },
      { label: 'Open in browser', icon: 'external', disabled: !on || t.kind !== 'local', run: () => openBrowser(t) },
      { label: 'Edit', icon: 'edit', run: () => select(t) },
      { label: t.autoStart ? 'Turn off auto-start' : 'Start when the host connects', icon: 'bolt', run: () => toggleAuto(t) },
      { separator: true },
      { label: 'Delete…', icon: 'trash', danger: true, run: () => (deleting = t) },
    ]);
  }

  const LISTEN: Record<T.TunnelKind, string> = { local: 'Listen on this computer', remote: 'Listen on the server', dynamic: 'SOCKS5 proxy on this computer' };
  const DEST: Record<T.TunnelKind, string> = { local: 'Destination, seen from the server', remote: 'Destination, seen from this computer', dynamic: '' };
</script>

<div class="page">
  <div class="page-h">
    <h1>Tunnels</h1>
    <span class="sub">{tunnels.length} saved · {running} running</span>
    <div class="acts"><button class="btn pri" onclick={() => startNew()}><Icon name="plus" size={15} />New tunnel</button></div>
  </div>

  <div class="cols">
    <div class="card lc">
      <div class="hd">Saved tunnels<span class="grow"></span><span class="mut">Auto-start</span></div>
      {#if tunnels.length}
        <div class="scroll">
          {#each tunnels as t (t.id)}
            {@const s = store.tunnelStatus[t.id]}
            {@const st = s?.status ?? 'stopped'}
            {@const h = store.hostById(t.hostId)}
            {@const env = store.envOf(h)}
            {@const pub = !isLoopback(t.bindAddress)}
            <div
              class="tun {st}"
              class:pub
              class:sel={draft.id === t.id}
              role="button"
              tabindex="0"
              onclick={() => select(t)}
              onkeydown={(e) => (e.key === 'Enter' || e.key === ' ') && e.target === e.currentTarget && (e.preventDefault(), select(t))}
              oncontextmenu={(e) => rowMenu(e, t)}
            >
              <span class="ty" title={t.kind}>{TUNNEL_LETTER[t.kind]}</span>
              <div class="mid">
                <b class="row">{t.name}{#if env !== 'none'}<span class="badge {env}">{ENV_BADGE[env]}</span>{/if}</b>
                <small>{tunnelMapping(t, h?.label ?? 'missing host')}</small>
              </div>
              <div class="stc">
                {#if pub}<span class="chip warn" title="Reachable from other machines">⚠ {['0.0.0.0', '::'].includes(t.bindAddress) ? 'all interfaces' : t.bindAddress}</span>{/if}
                {#if st === 'running'}
                  <span class="chip ok" title="{fmtBytes(s?.bytesIn)} in · {fmtBytes(s?.bytesOut)} out">
                    ● {s?.connections ? plural(s.connections, 'connection') : 'idle'}{s && s.bytesIn + s.bytesOut > 0 ? ` · ↓${fmtBytes(s.bytesIn)} ↑${fmtBytes(s.bytesOut)}` : ''}
                  </span>
                {:else if st === 'starting'}
                  <span class="chip info"><span class="spinner sm"></span>starting</span>
                {:else if st === 'error'}
                  <span class="chip warn err" title={s?.error ?? ''}>error{s?.error ? `: ${s.error}` : ''}</span>
                {:else}
                  <span class="chip off">stopped</span>
                {/if}
              </div>
              <button
                class="toggle"
                class:on={t.autoStart}
                role="switch"
                aria-checked={t.autoStart}
                aria-label="Start {t.name} when the host connects"
                title="Start when the host connects"
                onclick={(e) => { e.stopPropagation(); toggleAuto(t); }}
              ></button>
              <div class="btns">
                {#if st === 'running' && t.kind === 'local'}
                  <button class="iconbtn" title="Open {browserUrl(t, s)} in the browser" aria-label="Open in browser" onclick={(e) => { e.stopPropagation(); openBrowser(t); }}><Icon name="external" size={14} /></button>
                {/if}
                {#if st === 'running' || st === 'starting'}
                  <button class="btn sm" disabled={starting[t.id]} onclick={(e) => { e.stopPropagation(); stop(t); }}>Stop</button>
                {:else}
                  <button class="btn sm pri" disabled={starting[t.id]} onclick={(e) => { e.stopPropagation(); start(t); }}>{#if starting[t.id]}<span class="spinner sm"></span>{/if}Start</button>
                {/if}
              </div>
            </div>
          {/each}
        </div>
      {:else}
        <div class="empty">
          <Icon name="tunnel" size={28} class="acc" />
          <h3>No tunnels yet</h3>
          <p>Reach a database or dashboard behind a server as if it ran on this computer, expose a local port on the server, or browse through a SOCKS proxy.</p>
          {#if store.library.hosts.length}<p class="faint">Pick a preset in the form, like PostgreSQL or SOCKS, then Save and start.</p>{/if}
        </div>
      {/if}
    </div>

    <div class="card rc">
      <div class="hd">{isNew ? 'New tunnel' : 'Edit tunnel'}{#if dirty && !isNew}<span class="chip off">unsaved</span>{/if}{#if draftRunning}<span class="chip ok">running</span>{/if}</div>
      {#if !store.library.hosts.length}
        <div class="empty">
          <Icon name="server" size={22} />
          <p>A tunnel goes through one of your hosts. Add a host first.</p>
          <button class="btn sm pri" onclick={() => store.newHost()}><Icon name="plus" size={13} />New host</button>
        </div>
      {:else}
        <div class="bd form">
          <div class="field">
            <span class="label">Start from</span>
            <div class="chips presets" role="group" aria-label="Presets">
              {#each PRESETS as p (p.label + p.port)}
                <button class:on={presetOn(p)} title={p.hint} onclick={() => applyPreset(p)}>{p.label}<span class="pp">{p.port}</span></button>
              {/each}
            </div>
          </div>
          <div class="field">
            <span class="label">Type</span>
            <div class="seg" role="radiogroup" aria-label="Tunnel type">
              <button class:on={draft.kind === 'local'} role="radio" aria-checked={draft.kind === 'local'} onclick={() => setKind('local')} title="ssh -L">Local</button>
              <button class:on={draft.kind === 'remote'} role="radio" aria-checked={draft.kind === 'remote'} onclick={() => setKind('remote')} title="ssh -R">Remote</button>
              <button class:on={draft.kind === 'dynamic'} role="radio" aria-checked={draft.kind === 'dynamic'} onclick={() => setKind('dynamic')} title="ssh -D">Dynamic</button>
            </div>
          </div>
          <div class="field">
            <label for="tu-name">Name</label>
            <input id="tu-name" bind:this={nameEl} class="input" bind:value={draft.name} placeholder={defaultName(draft)} />
          </div>
          <div class="field">
            <label for="tu-host">Through host</label>
            <select id="tu-host" class="input" bind:value={draft.hostId} onchange={() => renamePreset()}>
              {#each hosts as h (h.id)}<option value={h.id}>{h.label}{store.envOf(h) === 'production' ? ' · production' : ''}</option>{/each}
            </select>
          </div>
          <div class="hp">
            <div class="field">
              <label for="tu-bind">{LISTEN[draft.kind]}</label>
              <input id="tu-bind" class="input mono" bind:value={draft.bindAddress} placeholder="127.0.0.1" />
            </div>
            <div class="field">
              <label for="tu-bport">Port</label>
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
                <label for="tu-dport">Port</label>
                <input id="tu-dport" class="input mono" type="number" min="1" max="65535" bind:value={draft.destPort} />
              </div>
            </div>
          {/if}

          {#if publicBind}
            <div class="banner warn">
              <Icon name="alert" />
              <span>Listening on {draft.bindAddress} makes this tunnel reachable from other machines{draft.kind === 'remote' ? ' that can reach the server' : ' on your network'}. Starting it asks you to confirm.</span>
            </div>
          {:else}
            <div class="banner">
              <Icon name="shield" class="acc" />
              <span>{draft.kind === 'remote' ? 'Only programs on the server can reach it.' : 'Only this computer can reach it.'} Listening on 0.0.0.0 asks first.</span>
            </div>
          {/if}
          {#if conflict}
            <div class="banner warn"><Icon name="alert" /><span>Port {draft.bindPort} is also used by “{conflict.name}”. Only one of them can run at a time.</span></div>
          {/if}

          <div class="card inner">
            <div class="opt">
              <div class="t"><b>Start when the host connects</b><small>Runs without a terminal open</small></div>
              <button class="toggle" class:on={draft.autoStart} role="switch" aria-checked={draft.autoStart} aria-label="Start when the host connects" onclick={() => (draft.autoStart = !draft.autoStart)}></button>
            </div>
          </div>

          {#if error}<div class="banner err"><Icon name="alert" /><span class="selectable">{error}</span></div>{/if}

          <div class="acts">
            {#if !isNew}<button class="btn ghost danger" onclick={() => (deleting = store.tunnels.find((t) => t.id === draft.id) ?? null)}><Icon name="trash" size={14} />Delete</button>{/if}
            <span class="grow"></span>
            {#if dirty || !isNew}<button class="btn" onclick={() => newTunnel(isNew ? draft.hostId : undefined)}>{isNew ? 'Clear' : 'Cancel'}</button>{/if}
            <button class="btn" onclick={() => save(false)} disabled={saving || (!dirty && !isNew)}>Save</button>
            {#if !draftRunning}
              <button class="btn pri" onclick={() => save(true)} disabled={saving}>{#if saving}<span class="spinner"></span>{:else}<Icon name="check" size={14} />{/if}Save and start</button>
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
  <HostsConfirm
    title="Reachable from other machines"
    confirmLabel="Start anyway"
    typeToConfirm={store.envOf(h) === 'production' ? pc.tunnel.name : null}
    onconfirm={async () => {
      const t = pc.tunnel;
      publicConfirm = null;
      await start(t, true);
    }}
    oncancel={() => (publicConfirm = null)}
  >
    <p>{pc.message}</p>
    <p>
      Anyone who can reach <span class="mono">{hostPort(pc.tunnel.bindAddress, pc.tunnel.bindPort)}</span>
      {pc.tunnel.kind === 'remote' ? `on ${h?.label ?? 'the server'}` : 'on this computer'} can use the tunnel{pc.tunnel.kind === 'dynamic' ? ' as a proxy into your network' : ` to reach ${hostPort(pc.tunnel.destHost, pc.tunnel.destPort)}`}, without signing in.
      Use 127.0.0.1 unless other machines really need it.
    </p>
  </HostsConfirm>
{/if}

{#if deleting}
  {@const t = deleting}
  <HostsConfirm title="Delete tunnel “{t.name}”?" confirmLabel="Delete tunnel" onconfirm={() => remove(t)} oncancel={() => (deleting = null)}>
    <p>{store.tunnelStatus[t.id]?.status === 'running' ? 'It is running and will be stopped. ' : ''}The saved tunnel is removed; you can undo right after.</p>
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
</style>
