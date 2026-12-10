<script lang="ts">
  // AI coding agents running in local terminals: status, launcher and image attachments.
  import { onMount } from 'svelte';
  import type { DragDropEvent } from '@tauri-apps/api/webview';
  import Icon from '../components/Icon.svelte';
  import { api, copyText, errorMessage, isTauri, pickFile } from '../lib/api';
  import { fmtNumber, t } from '../lib/i18n.svelte';
  import { profileKey, store, fmtBytes, fmtDuration, type MenuItem } from '../lib/state.svelte';
  import type { AgentProject, AgentSession } from '../lib/types';
  import { baseName, extOf, parentPath, joinPath, shellQuote } from './parts/SftpFiles';

  const AGENTS = [
    { id: 'claude', label: 'Claude Code', command: 'claude' },
    { id: 'codex', label: 'Codex', command: 'codex' },
    { id: 'gemini', label: 'Gemini CLI', command: 'gemini' },
    { id: 'aider', label: 'Aider', command: 'aider' },
    { id: 'opencode', label: 'OpenCode', command: 'opencode' },
    {
      id: 'custom',
      get label() {
        return t('agents.custom');
      },
      command: '',
    },
  ] as const;
  type AgentId = (typeof AGENTS)[number]['id'];
  const PREFS = profileKey('agentLauncher');
  const IMAGE_EXT = new Set(['png', 'jpg', 'jpeg', 'gif', 'webp']);
  const MAX_IMAGE = 25 * 1024 * 1024;

  const prefs = loadPrefs();
  let folder = $state('');
  let agentId = $state<AgentId>(prefs.agent);
  let custom = $state(prefs.custom);
  let args = $state('');
  let shell = $state(prefs.shell);
  let shells = $state<string[]>([]);
  let home = $state('');
  let now = $state(Date.now());
  let folderEl = $state<HTMLInputElement>();
  let launcherEl = $state<HTMLDivElement>();
  let zoneEl = $state<HTMLDivElement>();
  let zoneOver = $state(false);
  let targetId = $state('');
  let images = $state<{ n: number; path: string; url: string | null; name: string }[]>([]);
  let imgSeq = 0;
  let attaching = $state(0);

  const agents = $derived(store.agents);
  const waiting = $derived(agents.filter((a) => a.state === 'waiting').length);
  const projects = $derived([...(store.settings?.agentProjects ?? [])].sort((a, b) => Number(b.pinned) - Number(a.pinned) || b.lastUsed - a.lastUsed));
  const myTab = $derived(store.tabs.find((t) => t.kind === 'section' && t.section === 'agents'));
  const isActive = $derived(!!myTab && store.activeTabId === myTab.id);
  /** Agents still running in an open terminal: the only ones a path is typed into (once one
   *  finishes, its terminal is back at the shell). */
  const running = $derived(agents.filter((a) => a.state !== 'finished' && !store.exitedSessions[a.sessionId]));
  const target = $derived(running.find((a) => a.sessionId === targetId) ?? [...running].sort((a, b) => b.lastActivity - a.lastActivity)[0] ?? null);
  const notif = $derived(store.settings?.notifications);

  function loadPrefs(): { agent: AgentId; shell: string; custom: string } {
    try {
      const v = JSON.parse(localStorage.getItem(PREFS) ?? '{}') as Record<string, unknown>;
      const agent = AGENTS.some((a) => a.id === v.agent) ? (v.agent as AgentId) : 'claude';
      return { agent, shell: typeof v.shell === 'string' ? v.shell : '', custom: typeof v.custom === 'string' ? v.custom : '' };
    } catch {
      return { agent: 'claude', shell: '', custom: '' };
    }
  }

  function savePrefs() {
    try {
      localStorage.setItem(PREFS, JSON.stringify({ agent: agentId, shell, custom }));
    } catch {
      /* ignore */
    }
  }

  function tilde(p: string | null): string {
    if (!p) return '—';
    if (home && (p === home || p.startsWith(home + '/'))) return '~' + p.slice(home.length);
    return p;
  }

  function tabFor(a: AgentSession) {
    return store.tabs.find((t) => t.sessionId === a.sessionId);
  }

  function openAgent(a: AgentSession) {
    const tab = tabFor(a);
    if (tab) store.activate(tab.id);
    else store.toast('info', t('agents.toast.tabClosed'));
  }

  function stateText(a: AgentSession): string {
    if (a.state === 'working') return t('agents.state.working');
    if (a.state === 'waiting') return t('agents.state.waiting');
    if (a.state === 'finished') return t('agents.state.finished');
    return t('agents.state.idle');
  }

  async function refreshSettings() {
    try {
      store.settings = await api.settingsGet();
    } catch {
      /* the next settings load picks it up */
    }
  }

  onMount(() => {
    api.shellsList().then((l) => (shells = l)).catch(() => {});
    api.localHome().then((h) => (home = h.replace(/\/+$/, ''))).catch(() => {});
    if (!store.agents.length) {
      api.agentsList().then((l) => {
        if (!store.agents.length) store.agents = l;
      }).catch(() => {});
    }
    const tick = setInterval(() => (now = Date.now()), 5000);

    let unlisten: (() => void) | undefined;
    let gone = false;
    if (isTauri) {
      (async () => {
        const { getCurrentWebview } = await import('@tauri-apps/api/webview');
        const u = await getCurrentWebview().onDragDropEvent((ev) => onOsDrag(ev.payload));
        if (gone) u();
        else unlisten = u;
      })().catch(() => {});
    }
    return () => {
      gone = true;
      clearInterval(tick);
      unlisten?.();
      for (const i of images) if (i.url) URL.revokeObjectURL(i.url);
    };
  });

  // ------------------------------------------------------------ launcher

  async function browse() {
    const p = await pickFile({ directory: true, title: t('agents.launcher.folder'), defaultPath: folder || home || undefined });
    if (p) folder = p;
  }

  async function complete(ev: KeyboardEvent) {
    if (ev.key !== 'Tab' || ev.shiftKey || !folder.trim()) return;
    ev.preventDefault();
    let text = folder.trim();
    if (text.startsWith('~') && home) text = home + text.slice(1);
    const dir = text.endsWith('/') ? text.replace(/\/+$/, '') || '/' : parentPath(text);
    const prefix = text.endsWith('/') ? '' : baseName(text);
    try {
      const l = await api.localList(dir);
      const hits = l.entries.filter((e) => (e.kind === 'dir' || (e.kind === 'symlink' && e.targetIsDir)) && e.name.startsWith(prefix) && (prefix.startsWith('.') || !e.name.startsWith('.'))).map((e) => e.name);
      if (!hits.length) return;
      let common = hits[0];
      for (const h of hits) while (!h.startsWith(common)) common = common.slice(0, -1);
      folder = joinPath(l.path, common) + (hits.length === 1 ? '/' : '');
    } catch {
      /* not a folder */
    }
  }

  async function launch() {
    const cwd = folder.trim().replace(/(.)\/+$/, '$1');
    if (!cwd) {
      store.toast('error', t('agents.toast.chooseFolder'));
      folderEl?.focus();
      return;
    }
    const def = AGENTS.find((a) => a.id === agentId) ?? AGENTS[0];
    const base = agentId === 'custom' ? custom.trim() : def.command;
    if (!base) {
      store.toast('error', t('agents.toast.enterCommand'));
      return;
    }
    const command = args.trim() ? `${base} ${args.trim()}` : base;
    const name = agentId === 'custom' ? base.split(/\s+/)[0] : def.label;
    savePrefs();
    try {
      await api.projectRemember(cwd);
      await refreshSettings();
    } catch (e) {
      store.error(t('agents.project.rememberFailed'), e);
    }
    store.openLocal({ cwd, command, shell: shell || null, title: `${name} · ${baseName(cwd) || cwd}` });
  }

  async function pin(p: AgentProject) {
    try {
      await api.projectRemember(p.path, null, !p.pinned);
      await refreshSettings();
    } catch (e) {
      store.error(t('agents.project.updateFailed'), e);
    }
  }

  async function forget(p: AgentProject) {
    try {
      await api.projectForget(p.path);
      if (folder === p.path) folder = '';
      await refreshSettings();
    } catch (e) {
      store.error(t('agents.project.forgetFailed'), e);
    }
  }

  function projectMenu(ev: MouseEvent, p: AgentProject) {
    const items: MenuItem[] = [
      { header: p.name },
      { label: t('agents.project.use'), icon: 'folder', run: () => (folder = p.path) },
      { label: p.pinned ? t('agents.project.unpin') : t('agents.project.pin'), icon: 'star', run: () => pin(p) },
      { label: t('agents.project.copyPath'), icon: 'copy', run: () => copyText(p.path).then(() => store.toast('success', t('agents.project.pathCopied'))) },
      { separator: true },
      { label: t('common.actions.forget'), icon: 'x', danger: true, run: () => forget(p) },
    ];
    store.openMenu(ev, items);
  }

  function showLauncher() {
    launcherEl?.scrollIntoView({ behavior: 'smooth', block: 'nearest' });
    folderEl?.focus();
  }

  // ------------------------------------------------------------ attachments

  function insertPath(path: string, n: number) {
    // After a line break the rest of a name would be sent as a prompt (or run): such names
    // are never typed, nor copied.
    // eslint-disable-next-line no-control-regex
    if (/[\u0000-\u001f\u007f-\u009f]/.test(path)) {
      store.toast('error', t('agents.attach.notAttached', { n }), t('agents.attach.controlChar'));
      return;
    }
    const tgt = target;
    const fn = tgt ? store.termInsert[tgt.sessionId] : undefined;
    if (tgt && fn?.(shellQuote(path) + ' ')) {
      store.toast('success', t('agents.attach.attached', { n }), tgt.cwd ? t('agents.attach.typedIntoIn', { agent: tgt.displayName, folder: baseName(tgt.cwd) }) : t('agents.attach.typedInto', { agent: tgt.displayName }), {
        label: t('common.actions.open'),
        run: () => openAgent(tgt),
      });
    } else {
      copyText(path).catch(() => {});
      store.toast('info', t('agents.attach.saved', { n }), t('agents.attach.copiedInstead'));
    }
  }

  function toBase64(blob: Blob): Promise<string> {
    return new Promise((resolve, reject) => {
      const r = new FileReader();
      r.onload = () => {
        const s = String(r.result ?? '');
        const i = s.indexOf(',');
        resolve(i >= 0 ? s.slice(i + 1) : s);
      };
      r.onerror = () => reject(r.error ?? new Error(t('agents.attach.readFailed')));
      r.readAsDataURL(blob);
    });
  }

  function extFor(type: string, name = ''): string {
    if (type === 'image/jpeg') return 'jpg';
    if (type === 'image/webp') return 'webp';
    if (type === 'image/gif') return 'gif';
    if (type === 'image/png') return 'png';
    const x = extOf(name);
    return IMAGE_EXT.has(x) ? (x === 'jpeg' ? 'jpg' : x) : 'png';
  }

  async function attachBlob(blob: Blob, name = '') {
    if (blob.size > MAX_IMAGE) {
      store.toast('error', t('agents.attach.tooLarge'), t('agents.attach.tooLargeBody'));
      return;
    }
    attaching++;
    try {
      const data = await toBase64(blob);
      const path = await api.agentAttachImage(data, extFor(blob.type, name));
      const n = ++imgSeq;
      images = [...images, { n, path, url: URL.createObjectURL(blob), name: name || t('agents.attach.image', { n }) }];
      insertPath(path, n);
    } catch (e) {
      store.toast('error', t('agents.attach.failed'), errorMessage(e));
    } finally {
      attaching--;
    }
  }

  function attachExisting(path: string) {
    const n = ++imgSeq;
    images = [...images, { n, path, url: null, name: baseName(path) }];
    insertPath(path, n);
  }

  async function chooseImage() {
    const p = await pickFile({ title: t('agents.attach.dialogTitle'), filters: [{ name: t('agents.attach.filterName'), extensions: ['png', 'jpg', 'jpeg', 'gif', 'webp'] }] });
    if (p) attachExisting(p);
  }

  function onPaste(ev: ClipboardEvent) {
    if (!isActive) return;
    const items = ev.clipboardData?.items;
    if (!items) return;
    const files: File[] = [];
    for (const it of items) {
      if (it.kind === 'file' && it.type.startsWith('image/')) {
        const f = it.getAsFile();
        if (f) files.push(f);
      }
    }
    if (!files.length) return;
    ev.preventDefault();
    for (const f of files) attachBlob(f, f.name);
  }

  function zoneDragOver(ev: DragEvent) {
    if (!ev.dataTransfer?.types.includes('Files')) return;
    ev.preventDefault();
    ev.dataTransfer.dropEffect = 'copy';
    zoneOver = true;
  }

  function zoneDrop(ev: DragEvent) {
    zoneOver = false;
    const files = [...(ev.dataTransfer?.files ?? [])].filter((f) => f.type.startsWith('image/') || IMAGE_EXT.has(extOf(f.name)));
    if (!ev.dataTransfer?.types.includes('Files')) return;
    ev.preventDefault();
    if (!files.length) {
      if (!isTauri) store.toast('info', t('agents.attach.onlyImages'));
      return;
    }
    for (const f of files) attachBlob(f, f.name);
  }

  function onOsDrag(p: DragDropEvent) {
    if (p.type === 'leave') {
      zoneOver = false;
      return;
    }
    const el = zoneEl;
    if (!isActive || !el) return;
    const dpr = window.devicePixelRatio || 1;
    const x = p.position.x / dpr;
    const y = p.position.y / dpr;
    const r = el.getBoundingClientRect();
    const inside = r.width > 0 && x >= r.left && x <= r.right && y >= r.top && y <= r.bottom;
    if (p.type !== 'drop') {
      zoneOver = inside;
      return;
    }
    zoneOver = false;
    if (!inside) return;
    const imgs = p.paths.filter((f) => IMAGE_EXT.has(extOf(f)));
    if (!imgs.length) {
      store.toast('info', t('agents.attach.onlyImages'), t('agents.attach.formats'));
      return;
    }
    for (const f of imgs) attachExisting(f);
  }

  function removeImage(n: number) {
    const i = images.find((x) => x.n === n);
    if (i?.url) URL.revokeObjectURL(i.url);
    images = images.filter((x) => x.n !== n);
  }

  function toggleNotif(key: 'agentInput' | 'agentDone') {
    store.patchSettings((s) => {
      s.notifications[key] = !s.notifications[key];
    });
  }
</script>

<svelte:window onpaste={onPaste} />

<div class="page">
  <div class="page-h">
    <h1>{t('agents.title')}</h1>
    <span class="sub">
      {agents.length ? `${t('agents.sessions', { count: agents.length })}${waiting ? ` · ${t('agents.needYou', { count: waiting })}` : ''}` : t('agents.intro')}
    </span>
    <div class="acts"><button class="btn pri" onclick={showLauncher}><Icon name="spark" size={14} />{t('agents.launchAgent')}</button></div>
  </div>

  {#if agents.length}
    <div class="ags">
      {#each agents as a (a.sessionId)}
        {@const tab = tabFor(a)}
        <div class="card ag" class:wait={a.state === 'waiting'}>
          <div class="top">
            <span class="av"><Icon name="spark" size={17} /></span>
            <div class="grow who">
              <b>{a.cwd ? baseName(a.cwd) : t('agents.card.agent')} · {a.displayName}</b>
              <small title={a.cwd ?? undefined}>{t('agents.card.local', { path: tilde(a.cwd) })}</small>
            </div>
            {#if a.state === 'working'}
              <span class="chip"><span class="pulse"></span>{t('agents.chip.working')}</span>
            {:else if a.state === 'waiting'}
              <span class="chip warn">{t('agents.chip.waiting')}</span>
            {:else if a.state === 'finished'}
              <span class="chip ok">{t('agents.chip.finished')}</span>
            {:else}
              <span class="chip off">{t('agents.chip.idle')}</span>
            {/if}
          </div>
          <div class="msg ellipsis" title={a.title ?? undefined}>{a.title || stateText(a)}</div>
          <div class="meta">
            <span title={t('agents.card.runningTime')}>{fmtDuration((now - a.startedAt) / 1000)}</span>
            <span>{t('agents.card.cpu', { pct: fmtNumber(a.cpuPercent, { maximumFractionDigits: 0 }) })}</span>
            <span>{fmtBytes(a.memoryBytes)}</span>
            <button class="btn sm" class:pri={a.state === 'waiting'} disabled={!tab} title={tab ? t('agents.card.showTerminal') : t('agents.card.tabClosed')} onclick={() => openAgent(a)}>
              <Icon name="term" size={13} />{a.state === 'waiting' ? t('agents.card.answer') : t('common.actions.open')}
            </button>
          </div>
        </div>
      {/each}
    </div>
  {:else}
    <div class="card nothing">
      <div class="empty">
        <Icon name="spark" size={28} class="acc" />
        <h3>{t('agents.empty.title')}</h3>
        <p>{t('agents.empty.body')}</p>
      </div>
    </div>
  {/if}

  <div class="bottom">
    <div class="card launch" bind:this={launcherEl}>
      <div class="hd">{t('agents.launcher.title')}</div>
      <div class="bd">
        <div class="field">
          <label for="wm-ag-folder">{t('agents.launcher.folder')}</label>
          <div class="row">
            <input
              id="wm-ag-folder"
              class="input mono grow"
              bind:this={folderEl}
              bind:value={folder}
              onkeydown={(e) => (e.key === 'Enter' ? launch() : complete(e))}
              placeholder="~/projects/app"
              spellcheck="false"
            />
            <button class="btn" onclick={browse}><Icon name="folderOpen" size={14} />{t('common.actions.browse')}</button>
          </div>
          <span class="hint">{t('agents.launcher.folderHint')}</span>
        </div>
        {#if projects.length}
          <div class="pchips">
            {#each projects as p (p.path)}
              <span class="pc" class:on={folder === p.path} title={p.path} oncontextmenu={(e) => projectMenu(e, p)} role="group">
                <button class="pn" onclick={() => (folder = p.path)}>{p.pinned ? '★ ' : ''}{p.name}</button>
                <button class="px" title={p.pinned ? t('agents.project.unpin') : t('agents.project.pin')} aria-label={p.pinned ? t('agents.project.unpin') : t('agents.project.pin')} onclick={() => pin(p)}><Icon name="star" size={11} /></button>
                <button class="px" title={t('common.actions.forget')} aria-label={t('common.actions.forget')} onclick={() => forget(p)}><Icon name="x" size={11} /></button>
              </span>
            {/each}
          </div>
        {/if}
        <div class="grid2">
          <div class="field">
            <label for="wm-ag-agent">{t('agents.launcher.agent')}</label>
            <select id="wm-ag-agent" class="input" bind:value={agentId}>
              {#each AGENTS as a (a.id)}<option value={a.id}>{a.label}</option>{/each}
            </select>
          </div>
          <div class="field">
            <label for="wm-ag-shell">{t('agents.launcher.shell')}</label>
            <select id="wm-ag-shell" class="input" bind:value={shell}>
              <option value="">{t('agents.launcher.defaultShell')}</option>
              {#each shells as s (s)}<option value={s}>{baseName(s)}</option>{/each}
              {#if shell && !shells.includes(shell)}<option value={shell}>{baseName(shell)}</option>{/if}
            </select>
          </div>
        </div>
        {#if agentId === 'custom'}
          <div class="field">
            <label for="wm-ag-cmd">{t('agents.launcher.command')}</label>
            <input id="wm-ag-cmd" class="input mono" bind:value={custom} placeholder="my-agent --model fast" spellcheck="false" />
          </div>
        {/if}
        <div class="field">
          <label for="wm-ag-args">{t('agents.launcher.args')} <span class="faint">{t('agents.launcher.optional')}</span></label>
          <input id="wm-ag-args" class="input mono" bind:value={args} placeholder={agentId === 'claude' ? '--continue' : ''} spellcheck="false" onkeydown={(e) => e.key === 'Enter' && launch()} />
        </div>
        <div class="acts">
          <span class="mut cmdline mono ellipsis">{(agentId === 'custom' ? custom : AGENTS.find((a) => a.id === agentId)?.command) || ''}{args.trim() ? ' ' + args.trim() : ''}</span>
          <span class="grow"></span>
          <button class="btn pri" onclick={launch} disabled={!folder.trim()}><Icon name="spark" size={14} />{t('agents.launcher.launch')}</button>
        </div>
      </div>
    </div>

    <div class="card attach">
      <div class="hd">{t('agents.attach.title')}</div>
      <div
        class="zone"
        class:over={zoneOver}
        bind:this={zoneEl}
        ondragover={zoneDragOver}
        ondragleave={() => (zoneOver = false)}
        ondrop={zoneDrop}
        role="region"
        aria-label={t('agents.attach.dropLabel')}
      >
        {#if attaching}<span class="spinner"></span>{:else}<Icon name="upload" size={22} />{/if}
        <span>{target ? t('agents.attach.dropTo', { agent: target.displayName }) : t('agents.attach.dropAny')}</span>
        <span class="mut small">{t('agents.attach.privacy')}</span>
        <button class="btn sm" onclick={chooseImage}><Icon name="image" size={13} />{t('agents.attach.choose')}</button>
      </div>
      {#if running.length > 1}
        <div class="tgt">
          <label for="wm-ag-target" class="label">{t('agents.attach.insertInto')}</label>
          <select id="wm-ag-target" class="input" bind:value={targetId}>
            <option value="">{t('agents.attach.mostRecent', { agent: target ? `${target.displayName}${target.cwd ? ' · ' + baseName(target.cwd) : ''}` : t('agents.attach.none') })}</option>
            {#each running as a (a.sessionId)}<option value={a.sessionId}>{a.displayName}{a.cwd ? ' · ' + baseName(a.cwd) : ''}</option>{/each}
          </select>
        </div>
      {/if}
      {#if images.length}
        <div class="imgs">
          {#each images as im (im.n)}
            <span class="img" title={im.path}>
              <button class="ib" onclick={() => insertPath(im.path, im.n)} title={t('agents.attach.insertAgain')}>{t('agents.attach.chip', { n: im.n })}</button>
              <button class="ix" aria-label={t('common.actions.remove')} onclick={() => removeImage(im.n)}><Icon name="x" size={10} /></button>
              {#if im.url}<img class="thumb" src={im.url} alt={t('agents.attach.image', { n: im.n })} />{/if}
            </span>
          {/each}
        </div>
      {/if}
      <div class="opt">
        <div class="t"><b>{t('agents.notify.input')}</b><small>{t('agents.notify.inputHint')}</small></div>
        <button class="toggle" class:on={!!notif?.agentInput} aria-label={t('agents.notify.input')} aria-pressed={!!notif?.agentInput} onclick={() => toggleNotif('agentInput')}></button>
      </div>
      <div class="opt">
        <div class="t"><b>{t('agents.notify.done')}</b><small>{t('agents.notify.doneHint')}</small></div>
        <button class="toggle" class:on={!!notif?.agentDone} aria-label={t('agents.notify.done')} aria-pressed={!!notif?.agentDone} onclick={() => toggleNotif('agentDone')}></button>
      </div>
    </div>
  </div>
</div>

<style>
  .ags { display: grid; grid-template-columns: repeat(auto-fill, minmax(280px, 1fr)); gap: 14px; flex: none; }
  .ag { padding: 14px; gap: 10px; }
  .ag.wait { box-shadow: inset 0 0 0 1px rgba(227, 179, 65, 0.5); }
  .top { display: flex; align-items: center; gap: 10px; min-width: 0; }
  .av { width: 34px; height: 34px; border-radius: calc(var(--rad-s) + 2px); display: grid; place-items: center; background: var(--soft); color: var(--accent); flex: none; }
  .who { min-width: 0; }
  .who b { display: block; font-weight: 650; font-size: 13.5px; white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
  .who small { display: block; color: var(--muted); font: 11.5px var(--mono); white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
  .chip .pulse { margin-right: 2px; }
  .msg { font-size: 12.5px; padding: 9px 11px; border-radius: var(--rad-s); background: var(--inp); border: 1px solid var(--line); }
  .meta { display: flex; gap: 12px; font-size: 11.5px; color: var(--muted); align-items: center; }
  .meta .btn { margin-left: auto; }
  .nothing { flex: none; }
  .nothing .empty { padding: 26px 20px; }
  .nothing .empty p { max-width: 520px; }
  .bottom { display: flex; gap: 14px; flex: 1; min-height: 0; align-items: flex-start; }
  .launch, .attach { flex: 1; }
  .launch .acts { display: flex; align-items: center; gap: 8px; }
  .cmdline { font-size: 12px; max-width: 60%; }
  .pchips { display: flex; flex-wrap: wrap; gap: 6px; }
  .pc { display: inline-flex; align-items: center; border: 1px solid var(--line); border-radius: 999px; font-size: 12px; color: var(--muted); overflow: hidden; }
  .pc.on { background: var(--soft); border-color: transparent; color: var(--accent); font-weight: 650; }
  .pc button { background: none; border: none; color: inherit; cursor: pointer; font: inherit; }
  .pn { padding: 4px 4px 4px 11px; white-space: nowrap; }
  .pn:hover { color: var(--fg); }
  .px { display: none; padding: 4px 5px; opacity: 0.7; }
  .px:last-child { padding-right: 8px; }
  .pc:hover .px, .pc:focus-within .px { display: inline-grid; place-items: center; }
  .pc:not(:hover):not(:focus-within) .pn { padding-right: 11px; }
  .px:hover { opacity: 1; color: var(--fg); }
  .zone { margin: 12px; border: 1.5px dashed var(--line); border-radius: var(--rad-s); padding: 16px; display: flex; flex-direction: column; align-items: center; gap: 8px; color: var(--fg); font-size: 12.5px; text-align: center; transition: border-color 0.12s, background 0.12s; }
  .zone :global(svg) { color: var(--accent); }
  .zone.over { border-color: var(--accent); background: var(--soft2); }
  .zone .small { font-size: 11.5px; }
  .tgt { display: flex; align-items: center; gap: 10px; padding: 0 14px 10px; }
  .tgt select { height: 28px; }
  .tgt .label { white-space: nowrap; }
  .imgs { display: flex; flex-wrap: wrap; gap: 8px; padding: 0 12px 12px; }
  .img { position: relative; display: inline-flex; align-items: center; border-radius: 999px; background: var(--soft); color: var(--accent); font-size: 11.5px; font-weight: 650; }
  .img button { background: none; border: none; color: inherit; cursor: pointer; font: inherit; }
  .ib { padding: 3px 4px 3px 10px; }
  .ix { padding: 3px 8px 3px 2px; display: inline-grid; place-items: center; opacity: 0.7; }
  .ix:hover { opacity: 1; }
  .thumb { display: none; position: absolute; bottom: calc(100% + 6px); left: 0; max-width: 220px; max-height: 160px; border-radius: 6px; border: 1px solid var(--line); box-shadow: 0 12px 30px rgba(0, 0, 0, 0.45); background: var(--card); z-index: 10; }
  .img:hover .thumb { display: block; }
</style>
