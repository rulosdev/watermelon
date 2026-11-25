<script lang="ts">
  // Remote text editor (CodeMirror 6) with conflict detection, sudo saves and
  // edits that survive a dropped connection.
  import { onMount, tick, untrack } from 'svelte';
  import { EditorView, basicSetup } from 'codemirror';
  import { Compartment, EditorState, type Extension } from '@codemirror/state';
  import { StreamLanguage, syntaxHighlighting, defaultHighlightStyle, type StreamParser } from '@codemirror/language';
  import { oneDarkHighlightStyle } from '@codemirror/theme-one-dark';
  import Icon from '../components/Icon.svelte';
  import EditorDiff from './parts/EditorDiff.svelte';
  import { api, errorKind, errorMessage, pickFile } from '../lib/api';
  import { store, fmtBytes, type Tab } from '../lib/state.svelte';
  import { baseName, crumbs, shownName } from './parts/SftpFiles';

  let { tab }: { tab: Tab } = $props();

  /** The store's tab object; written through the store rather than the prop. */
  const self = (): Tab => store.tabs.find((t) => t.id === tab.id) ?? tab;

  const hostId = untrack(() => tab.hostId ?? '');
  const path = untrack(() => tab.path ?? '');
  const name = baseName(path) || path;
  const BIG = 50 * 1024 * 1024;

  let status = $state<'loading' | 'ready' | 'binary' | 'error'>('loading');
  let loadError = $state<string | null>(null);
  let size = $state(0);
  let truncated = $state(false);
  let dirty = $state(false);
  let saving = $state(false);
  let sudo = $state(false);
  let offline = $state<string | null>(null);
  let denied = $state(false);
  let conflict = $state<{ server: string; serverMtime: number; mine: string } | null>(null);
  let langName = $state('Plain text');
  let pos = $state({ line: 1, col: 1, lines: 1, sel: 0 });

  let cmHost = $state<HTMLDivElement>();
  let view: EditorView | null = null;
  let baseline = '';
  let mtime: number | null = null;
  let dirtyTimer: ReturnType<typeof setTimeout> | undefined;
  const langComp = new Compartment();
  const roComp = new Compartment();

  const host = $derived(store.hostById(hostId));
  const production = $derived(store.envOf(host) === 'production');
  const isActive = $derived(store.activeTabId === tab.id);
  const connState = $derived(store.conn[hostId]?.state);
  const parts = $derived(crumbs(path));

  // ------------------------------------------------------------ language

  type Lang = { name: string; ext: Extension };

  async function legacy(label: string, load: () => Promise<StreamParser<unknown>>): Promise<Lang> {
    return { name: label, ext: StreamLanguage.define(await load()) };
  }

  async function languageFor(p: string, firstLine: string): Promise<Lang | null> {
    const n = baseName(p).toLowerCase();
    const dot = n.lastIndexOf('.');
    const ext = dot >= 0 ? n.slice(dot + 1) : '';
    if (/^(docker|container)file([.-].*)?$/.test(n) || ext === 'dockerfile') return legacy('Dockerfile', async () => (await import('@codemirror/legacy-modes/mode/dockerfile')).dockerFile);
    if (/\/nginx\//.test(p) || ext === 'nginx' || n === 'nginx.conf') return legacy('nginx', async () => (await import('@codemirror/legacy-modes/mode/nginx')).nginx);
    if (n.startsWith('.env')) return legacy('Environment', async () => (await import('@codemirror/legacy-modes/mode/properties')).properties);
    switch (ext) {
      case 'js': case 'mjs': case 'cjs':
        return { name: 'JavaScript', ext: (await import('@codemirror/lang-javascript')).javascript() };
      case 'jsx':
        return { name: 'JavaScript (JSX)', ext: (await import('@codemirror/lang-javascript')).javascript({ jsx: true }) };
      case 'ts': case 'mts': case 'cts':
        return { name: 'TypeScript', ext: (await import('@codemirror/lang-javascript')).javascript({ typescript: true }) };
      case 'tsx':
        return { name: 'TypeScript (TSX)', ext: (await import('@codemirror/lang-javascript')).javascript({ typescript: true, jsx: true }) };
      case 'json': case 'jsonc': case 'webmanifest':
        return { name: 'JSON', ext: (await import('@codemirror/lang-json')).json() };
      case 'yaml': case 'yml':
        return { name: 'YAML', ext: (await import('@codemirror/lang-yaml')).yaml() };
      case 'py': case 'pyw':
        return { name: 'Python', ext: (await import('@codemirror/lang-python')).python() };
      case 'md': case 'markdown':
        return { name: 'Markdown', ext: (await import('@codemirror/lang-markdown')).markdown() };
      case 'rs':
        return { name: 'Rust', ext: (await import('@codemirror/lang-rust')).rust() };
      case 'html': case 'htm': case 'xhtml': case 'vue': case 'svelte':
        return { name: 'HTML', ext: (await import('@codemirror/lang-html')).html() };
      case 'css': case 'scss': case 'less':
        return { name: 'CSS', ext: (await import('@codemirror/lang-css')).css() };
      case 'sh': case 'bash': case 'zsh': case 'ksh': case 'bashrc': case 'zshrc': case 'profile': case 'bash_profile': case 'bash_aliases': case 'bash_logout':
        return legacy('Shell', async () => (await import('@codemirror/legacy-modes/mode/shell')).shell);
      case 'toml':
        return legacy('TOML', async () => (await import('@codemirror/legacy-modes/mode/toml')).toml);
      case 'ini': case 'cfg': case 'conf': case 'cnf': case 'properties': case 'env': case 'service': case 'timer': case 'socket': case 'mount': case 'target': case 'desktop': case 'repo': case 'gitconfig': case 'editorconfig':
        return legacy('INI', async () => (await import('@codemirror/legacy-modes/mode/properties')).properties);
      case 'ps1': case 'psm1': case 'psd1':
        return legacy('PowerShell', async () => (await import('@codemirror/legacy-modes/mode/powershell')).powerShell);
    }
    if (firstLine.startsWith('#!')) {
      if (/\b(ba|z|k|da)?sh\b/.test(firstLine)) return legacy('Shell', async () => (await import('@codemirror/legacy-modes/mode/shell')).shell);
      if (/python/.test(firstLine)) return { name: 'Python', ext: (await import('@codemirror/lang-python')).python() };
      if (/\b(node|deno|bun)\b/.test(firstLine)) return { name: 'JavaScript', ext: (await import('@codemirror/lang-javascript')).javascript() };
    }
    return null;
  }

  // ------------------------------------------------------------ theme

  function theme(light: boolean): Extension {
    return [
      EditorView.theme(
        {
          '&': { height: '100%', backgroundColor: 'var(--tbg)', color: 'var(--tfg)', fontSize: '13px' },
          '&.cm-focused': { outline: 'none' },
          '.cm-scroller': { fontFamily: 'var(--mono)', lineHeight: '1.6', overflow: 'auto' },
          '.cm-content': { caretColor: 'var(--accent)', padding: '8px 0' },
          '.cm-cursor, .cm-dropCursor': { borderLeftColor: 'var(--accent)', borderLeftWidth: '2px' },
          '&.cm-focused > .cm-scroller > .cm-selectionLayer .cm-selectionBackground, .cm-selectionBackground, .cm-content ::selection': {
            backgroundColor: 'color-mix(in srgb, var(--accent) 30%, transparent) !important',
          },
          '.cm-gutters': { backgroundColor: 'var(--tbg)', color: 'var(--faint)', border: 'none', borderRight: '1px solid var(--line2)' },
          '.cm-lineNumbers .cm-gutterElement': { padding: '0 10px 0 14px' },
          '.cm-activeLine': { backgroundColor: 'color-mix(in srgb, var(--fg) 4%, transparent)' },
          '.cm-activeLineGutter': { backgroundColor: 'transparent', color: 'var(--fg)' },
          '.cm-selectionMatch': { backgroundColor: 'var(--soft)' },
          '.cm-matchingBracket, &.cm-focused .cm-matchingBracket': { backgroundColor: 'var(--soft)', outline: '1px solid color-mix(in srgb, var(--accent) 40%, transparent)' },
          '.cm-searchMatch': { backgroundColor: 'rgba(227, 179, 65, 0.22)', outline: '1px solid rgba(227, 179, 65, 0.45)' },
          '.cm-searchMatch.cm-searchMatch-selected': { backgroundColor: 'color-mix(in srgb, var(--accent) 35%, transparent)' },
          '.cm-panels': { backgroundColor: 'var(--card)', color: 'var(--fg)' },
          '.cm-panels.cm-panels-top': { borderBottom: '1px solid var(--line)' },
          '.cm-panels.cm-panels-bottom': { borderTop: '1px solid var(--line)' },
          '.cm-panel.cm-search': { padding: '8px 12px', fontFamily: 'var(--ui)', fontSize: '12.5px' },
          '.cm-panel.cm-search label': { color: 'var(--muted)', fontSize: '12px' },
          '.cm-textfield': { backgroundColor: 'var(--inp)', border: '1px solid var(--line)', borderRadius: '6px', color: 'var(--fg)', padding: '3px 8px', fontSize: '12.5px' },
          '.cm-textfield:focus': { borderColor: 'var(--accent)', outline: 'none' },
          '.cm-button': { backgroundImage: 'none', backgroundColor: 'transparent', border: '1px solid var(--line)', borderRadius: '6px', color: 'var(--fg)', padding: '3px 10px', fontSize: '12px' },
          '.cm-button:hover': { backgroundColor: 'color-mix(in srgb, var(--fg) 6%, transparent)' },
          '.cm-panel.cm-search [name=close]': { color: 'var(--muted)', fontSize: '16px' },
          '.cm-tooltip': { backgroundColor: 'var(--card)', border: '1px solid var(--line)', borderRadius: '7px', color: 'var(--fg)' },
          '.cm-tooltip-autocomplete > ul > li[aria-selected]': { backgroundColor: 'var(--soft)', color: 'var(--fg)' },
          '.cm-foldPlaceholder': { backgroundColor: 'var(--soft2)', border: '1px solid var(--line)', color: 'var(--muted)' },
          '.cm-foldGutter .cm-gutterElement': { color: 'var(--faint)' },
        },
        { dark: !light },
      ),
      syntaxHighlighting(light ? defaultHighlightStyle : oneDarkHighlightStyle),
    ];
  }

  // ------------------------------------------------------------ editor

  function extensions(): Extension[] {
    const light = document.documentElement.classList.contains('light');
    return [
      basicSetup,
      theme(light),
      langComp.of([]),
      roComp.of(EditorState.readOnly.of(truncated)),
      EditorState.tabSize.of(4),
      EditorView.updateListener.of((u) => {
        if (u.docChanged) markChanged();
        if (u.docChanged || u.selectionSet) {
          const st = u.state;
          const head = st.selection.main.head;
          const line = st.doc.lineAt(head);
          let sel = 0;
          for (const r of st.selection.ranges) sel += r.to - r.from;
          pos = { line: line.number, col: head - line.from + 1, lines: st.doc.lines, sel };
        }
      }),
    ];
  }

  function markChanged() {
    dirty = true;
    clearTimeout(dirtyTimer);
    dirtyTimer = setTimeout(() => {
      if (!view) return;
      const d = view.state.doc;
      dirty = d.length !== baseline.length || d.toString() !== baseline;
    }, 250);
  }

  async function mount(content: string) {
    await tick();
    if (!cmHost) return;
    const state = EditorState.create({ doc: content, extensions: extensions() });
    if (view) view.setState(state);
    else view = new EditorView({ state, parent: cmHost });
    pos = { line: 1, col: 1, lines: state.doc.lines, sel: 0 };
    const nl = content.indexOf('\n');
    const lang = await languageFor(path, nl >= 0 ? content.slice(0, nl) : content.slice(0, 200));
    if (view && lang) {
      view.dispatch({ effects: langComp.reconfigure(lang.ext) });
      langName = lang.name;
    } else langName = 'Plain text';
    view?.focus();
  }

  async function load(maxBytes?: number) {
    if (!hostId || !path) {
      status = 'error';
      loadError = 'This tab has no file to open.';
      return;
    }
    status = 'loading';
    loadError = null;
    try {
      const f = await api.sftpReadText(hostId, path, maxBytes);
      size = f.size;
      if (f.binary) {
        status = 'binary';
        return;
      }
      baseline = f.content;
      mtime = f.mtime;
      truncated = f.truncated;
      dirty = false;
      conflict = null;
      offline = null;
      denied = false;
      status = 'ready';
      await mount(f.content);
    } catch (e) {
      status = 'error';
      loadError = errorMessage(e);
    }
  }

  async function reload() {
    if (dirty && !(await store.confirm('Reload from the server?', `Your unsaved changes to ${name} will be lost.`, 'Discard and reload', true))) return;
    await load(truncated && size <= BIG ? BIG : undefined);
  }

  async function loadWhole() {
    if (dirty && !(await store.confirm('Load the whole file?', 'Your unsaved changes will be lost.', 'Discard and load', true))) return;
    await load(BIG);
  }

  // ------------------------------------------------------------ saving

  function connectionLost(e: unknown): boolean {
    const k = errorKind(e);
    if (k === 'connection' || k === 'timeout' || k === 'ssh') return true;
    return /disconnect|connection (lost|closed|reset)|broken pipe|channel closed|not connected/i.test(errorMessage(e));
  }

  async function save(force = false) {
    if (!view || saving || status !== 'ready') return;
    if (truncated) {
      store.toast('warning', 'Saving is off for this file', 'Only part of it is loaded, so saving would cut it short.');
      return;
    }
    const content = view.state.doc.toString();
    saving = true;
    offline = null;
    denied = false;
    try {
      const m = await api.sftpWriteText(hostId, path, content, force ? null : mtime, sudo);
      mtime = m;
      baseline = content;
      size = new TextEncoder().encode(content).length;
      conflict = null;
      dirty = view ? view.state.doc.toString() !== content : false;
      store.toast('success', `Saved ${name}`, sudo ? 'Written with sudo' : undefined);
    } catch (e) {
      if (errorKind(e) === 'conflict') await showConflict(content);
      else if (connectionLost(e)) offline = errorMessage(e);
      else if (/permission denied|not permitted|read-only/i.test(errorMessage(e))) {
        denied = !sudo;
        store.error('Could not save', e);
      } else store.error('Could not save', e);
    } finally {
      saving = false;
    }
  }

  async function showConflict(mine: string) {
    try {
      const f = await api.sftpReadText(hostId, path, BIG);
      if (f.binary) {
        store.toast('warning', 'The file on the server is now binary', 'Save yours to replace it, or reload.');
        return;
      }
      conflict = { server: f.content, serverMtime: f.mtime, mine };
    } catch (e) {
      if (connectionLost(e)) offline = errorMessage(e);
      else store.error('The file changed on the server, but it could not be read', e);
    }
  }

  function takeServer() {
    const c = conflict;
    if (!c || !view) return;
    view.dispatch({ changes: { from: 0, to: view.state.doc.length, insert: c.server } });
    baseline = c.server;
    mtime = c.serverMtime;
    size = new TextEncoder().encode(c.server).length;
    dirty = false;
    conflict = null;
    view.focus();
  }

  function keepEditing() {
    conflict = null;
    view?.focus();
  }

  function saveWithSudo() {
    sudo = true;
    save();
  }

  async function downloadCopy() {
    const dir = await pickFile({ directory: true, title: 'Download to' });
    if (!dir) return;
    try {
      await api.transferStart({ hostId, direction: 'download', sources: [path], destDir: dir });
      store.toast('info', `Downloading ${name}`, `To ${dir}`, { label: 'Transfers', run: () => store.openSection('transfers') });
    } catch (e) {
      store.error('The download could not start', e);
    }
  }

  async function openLocalApp() {
    try {
      await api.sftpOpenLocal(hostId, path);
      store.toast('success', `Opened ${name}`, 'Changes are uploaded when you save the file in the other app.');
    } catch (e) {
      store.error('Could not open the file', e);
    }
  }

  function onKey(e: KeyboardEvent) {
    if (!isActive || status !== 'ready') return;
    if ((e.ctrlKey || e.metaKey) && !e.altKey && !e.shiftKey && e.key.toLowerCase() === 's') {
      e.preventDefault();
      e.stopPropagation();
      if (!conflict) save();
    }
  }

  // ------------------------------------------------------------ effects

  $effect(() => {
    const t = (dirty ? '● ' : '') + name;
    const live = untrack(self);
    if (live.title !== t) live.title = t;
  });

  // save automatically once the host is back
  $effect(() => {
    if (connState === 'connected' && untrack(() => offline !== null && !saving)) save();
  });

  $effect(() => {
    const ro = truncated;
    view?.dispatch({ effects: roComp.reconfigure(EditorState.readOnly.of(ro)) });
  });

  onMount(() => {
    load();
    return () => {
      clearTimeout(dirtyTimer);
      view?.destroy();
      view = null;
    };
  });
</script>

<svelte:window onkeydown={onKey} />

<div class="ed" class:prod={production}>
  <div class="bar">
    <Icon name="fileCode" size={15} class="acc" />
    <div class="crumb ellipsis" title={path}>
      <span class="hn">{host?.label ?? 'Server'}</span>
      {#if production}<span class="badge production">prod</span>{/if}
      {#each parts as c, i (c.path)}
        {#if i > 0}<i>›</i>{/if}
        {#if i === parts.length - 1}<b>{shownName(c.label)}</b>{:else}<span>{shownName(c.label)}</span>{/if}
      {/each}
    </div>
    {#if status === 'ready'}
      {#if dirty}
        <span class="chip warn" title="Unsaved changes"><span class="dot warn"></span>Unsaved</span>
      {:else}
        <span class="chip off">Saved</span>
      {/if}
      <span class="mut nowrap sz">{fmtBytes(size)}</span>
    {/if}
    <span class="grow"></span>
    {#if sudo}<span class="chip"><Icon name="lock" size={12} />editing with sudo</span>{/if}
    <label class="sudo" title="Save through sudo, for files your user cannot write">
      <button class="toggle" class:on={sudo} aria-label="Save with sudo" aria-pressed={sudo} onclick={() => (sudo = !sudo)}></button>sudo
    </label>
    <button class="btn ghost sm" onclick={reload} disabled={status === 'loading'} title="Reload from the server"><Icon name="refresh" size={13} />Reload</button>
    <button class="btn pri sm" onclick={() => save()} disabled={status !== 'ready' || saving || truncated || !!conflict}>
      {#if saving}<span class="spinner"></span>{:else}<Icon name={sudo ? 'lock' : 'check'} size={13} />{/if}Save
      <span class="kbd savek">Ctrl S</span>
    </button>
  </div>

  {#if offline}
    <div class="banner warn bn">
      <Icon name="alert" size={15} />
      <span class="grow">Not saved: the connection to {host?.label ?? 'the server'} dropped. Your edits are kept in this tab and are saved when it reconnects.</span>
      <button class="btn sm pri" onclick={() => save()} disabled={saving}>{#if saving}<span class="spinner"></span>{/if}Retry</button>
    </div>
  {/if}
  {#if denied}
    <div class="banner err bn">
      <Icon name="lock" size={15} />
      <span class="grow">Permission denied. You can save through sudo if your account is allowed to use it.</span>
      <button class="btn sm pri" onclick={saveWithSudo}><Icon name="lock" size={13} />Save with sudo</button>
      <button class="iconbtn" aria-label="Dismiss" onclick={() => (denied = false)}><Icon name="x" size={13} /></button>
    </div>
  {/if}
  {#if truncated && status === 'ready'}
    <div class="banner warn bn">
      <Icon name="info" size={15} />
      <span class="grow">Only the first {fmtBytes(5 * 1024 * 1024, 0)} of this {fmtBytes(size)} file are shown, read-only, so saving cannot cut it short.</span>
      {#if size <= BIG}<button class="btn sm" onclick={loadWhole}>Load the whole file</button>{/if}
    </div>
  {/if}

  <div class="main">
    {#if conflict}
      <EditorDiff
        server={conflict.server}
        mine={conflict.mine}
        serverMtime={conflict.serverMtime}
        {sudo}
        busy={saving}
        ontake={takeServer}
        onkeep={keepEditing}
        onsavemine={() => save(true)}
      />
    {/if}
    <div class="cm selectable" class:hidden={!!conflict || status !== 'ready'} bind:this={cmHost}></div>
    {#if status === 'loading'}
      <div class="empty"><span class="spinner"></span><p>Opening {name}…</p></div>
    {:else if status === 'error'}
      <div class="empty">
        <Icon name="alert" size={26} class="errico" />
        <h3>Could not open {name}</h3>
        <p class="selectable">{loadError}</p>
        <button class="btn pri" onclick={() => load()}><Icon name="refresh" size={14} />Retry</button>
      </div>
    {:else if status === 'binary'}
      <div class="empty">
        <Icon name="file" size={28} />
        <h3>This file looks binary</h3>
        <p>The built-in editor only opens text. {fmtBytes(size)} on {host?.label ?? 'the server'}.</p>
        <div class="row">
          <button class="btn pri" onclick={openLocalApp}><Icon name="external" size={14} />Open with local app</button>
          <button class="btn" onclick={downloadCopy}><Icon name="download" size={14} />Download…</button>
        </div>
      </div>
    {/if}
  </div>

  {#if status === 'ready' && !conflict}
    <div class="foot">
      <span>Ln {pos.line}, Col {pos.col}</span>
      {#if pos.sel}<span>{pos.sel} selected</span>{/if}
      <span>{pos.lines.toLocaleString()} lines</span>
      <span class="grow"></span>
      {#if truncated}<span class="warnc">Read-only</span>{/if}
      <span>{langName}</span>
      <span>UTF-8</span>
      <span class="kbd">Ctrl F</span><span>Find</span>
    </div>
  {/if}
</div>

<style>
  .ed { flex: 1; min-height: 0; display: flex; flex-direction: column; background: var(--tbg); position: relative; }
  .ed.prod::before { content: ''; position: absolute; left: 0; right: 0; top: 0; height: 2px; background: var(--accent); z-index: 5; pointer-events: none; }
  .bar { height: 42px; flex: none; display: flex; align-items: center; gap: 10px; padding: 0 12px 0 14px; border-bottom: 1px solid var(--line); background: var(--card); min-width: 0; }
  .crumb { display: flex; align-items: center; gap: 4px; font: 12px var(--mono); color: var(--muted); min-width: 0; flex: 0 1 auto; }
  .crumb .hn { font: 600 12.5px var(--ui); color: var(--fg); margin-right: 4px; }
  .crumb .badge { margin-right: 6px; }
  .crumb i { font-style: normal; opacity: 0.5; }
  .crumb b { color: var(--fg); font-weight: 650; }
  .sz { font-size: 12px; }
  .sudo { display: flex; align-items: center; gap: 7px; font-size: 12px; color: var(--muted); cursor: pointer; white-space: nowrap; }
  .savek { margin-left: 4px; color: inherit; border-color: color-mix(in srgb, currentColor 35%, transparent); opacity: 0.8; }
  .bn { margin: 10px 14px 0; }
  .banner :global(svg) { flex: none; }
  .main { flex: 1; min-height: 0; display: flex; flex-direction: column; position: relative; }
  .cm { flex: 1; min-height: 0; overflow: hidden; }
  .cm :global(.cm-editor) { height: 100%; }
  .main :global(.errico) { color: var(--danger); }
  .foot { height: 26px; flex: none; display: flex; align-items: center; gap: 14px; padding: 0 14px; border-top: 1px solid var(--line); background: var(--card); color: var(--muted); font-size: 11.5px; white-space: nowrap; overflow: hidden; }
  .foot .kbd { margin-right: -10px; }
  .warnc { color: var(--warn); }
</style>
