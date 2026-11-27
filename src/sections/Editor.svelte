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
  import { eolOf } from '../lib/diff';
  import { baseName, crumbs, extOf, shownName } from './parts/SftpFiles';

  let { tab }: { tab: Tab } = $props();

  /** The store's tab object; written through the store rather than the prop. */
  const self = (): Tab => store.tabs.find((t) => t.id === tab.id) ?? tab;

  const hostId = untrack(() => tab.hostId ?? '');
  const path = untrack(() => tab.path ?? '');
  const name = baseName(path) || path;
  /** The name as shown: control, bidi and invisible characters escaped. */
  const shown = shownName(name);
  const ext = extOf(name);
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
  /** `truncated`: the server's copy is larger than BIG, so `server` is empty and nothing is merged. */
  let conflict = $state<{ server: string; serverMtime: number; mine: string; lossy: boolean; truncated: boolean; size: number } | null>(null);
  let langName = $state('Plain text');
  let pos = $state({ line: 1, col: 1, lines: 1, sel: 0 });
  /** The bytes weren't valid UTF-8: shown read-only, never saved from here. */
  let lossy = $state(false);
  let eol = $state<'\n' | '\r\n' | '\r'>('\n');
  let mixedEol = $state(false);
  let bom = $state(false);
  let started = false;

  let cmHost = $state<HTMLDivElement>();
  let view: EditorView | null = null;
  let baseline = '';
  let mtime: number | null = null;
  let dirtyTimer: ReturnType<typeof setTimeout> | undefined;
  const langComp = new Compartment();
  const roComp = new Compartment();
  const themeComp = new Compartment();

  const host = $derived(store.hostById(hostId));
  const production = $derived(store.envOf(host) === 'production');
  const isActive = $derived(store.activeTabId === tab.id);
  const connState = $derived(store.conn[hostId]?.state);
  const parts = $derived(crumbs(path));
  const deferred = $derived(!!tab.deferred);
  const readOnly = $derived(truncated || lossy);
  const eolLabel = $derived((eol === '\r\n' ? 'CRLF' : eol === '\r' ? 'CR' : 'LF') + (mixedEol ? ' · mixed' : ''));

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

  function isLight(): boolean {
    return document.documentElement.classList.contains('light');
  }

  function extensions(): Extension[] {
    return [
      basicSetup,
      themeComp.of(theme(isLight())),
      langComp.of([]),
      roComp.of(EditorState.readOnly.of(truncated || lossy)),
      // only this exact separator splits lines, so CRLF (and mixed) files save byte for byte
      EditorState.lineSeparator.of(eol),
      // pasted text uses the clipboard's line endings: turn them into this file's, or a
      // paste into a CRLF file would become one long line
      EditorView.clipboardInputFilter.of((text) => text.replace(/\r\n|\r|\n/g, eol)),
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

  /** The document as it would be saved (with the file's own line endings). */
  function text(): string {
    return view ? view.state.sliceDoc() : '';
  }

  function sameAsBaseline(): boolean {
    if (!view) return true;
    const st = view.state;
    // cheap length check first: every line break counts as one character in the doc
    const len = st.doc.length + (st.doc.lines - 1) * (st.lineBreak.length - 1);
    return len === baseline.length && st.sliceDoc() === baseline;
  }

  function markChanged() {
    dirty = true;
    clearTimeout(dirtyTimer);
    dirtyTimer = setTimeout(() => {
      if (view) dirty = !sameAsBaseline();
    }, 250);
  }

  function detectEol(content: string) {
    eol = eolOf(content);
    const kinds = Number(/\r\n/.test(content)) + Number(/\r(?!\n)/.test(content)) + Number(/(^|[^\r])\n/.test(content));
    mixedEol = kinds > 1;
    bom = content.charCodeAt(0) === 0xfeff;
  }

  async function mount(content: string) {
    await tick();
    if (!cmHost) return;
    detectEol(content);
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
      lossy = !!f.lossy;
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
    if (dirty && !(await store.confirm('Reload from the server?', `Your unsaved changes to ${shown} will be lost.`, 'Discard and reload', true))) return;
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

  /** Saves the document. `expected` overrides the modification time the server's copy
   *  must still have (after a conflict: the version the user just reviewed). */
  async function save(opts: { expected?: number | null } = {}) {
    if (!view || saving || status !== 'ready') return;
    if (truncated) {
      store.toast('warning', 'Saving is off for this file', 'Only part of it is loaded, so saving would cut it short.');
      return;
    }
    if (lossy) {
      store.toast('warning', 'Saving is off for this file', "It isn't valid UTF-8 text, so saving it from here would change its bytes.");
      return;
    }
    const content = text();
    saving = true;
    offline = null;
    denied = false;
    try {
      const m = await api.sftpWriteText(hostId, path, content, opts.expected !== undefined ? opts.expected : mtime, sudo);
      mtime = m;
      baseline = content;
      size = new TextEncoder().encode(content).length;
      conflict = null;
      dirty = !sameAsBaseline();
      store.toast('success', `Saved ${shown}`, sudo ? 'Written with sudo' : undefined);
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
        // the user was told: the next save replaces it
        mtime = f.mtime;
        store.toast('warning', 'The file on the server is now binary', 'Save yours to replace it, or reload.');
        return;
      }
      // a copy cut off at BIG can't be compared or merged: half of it would look deleted
      conflict = { server: f.truncated ? '' : f.content, serverMtime: f.mtime, mine, lossy: !!f.lossy, truncated: f.truncated, size: f.size };
    } catch (e) {
      if (connectionLost(e)) offline = errorMessage(e);
      else store.error('The file changed on the server, but it could not be read', e);
    }
  }

  /** Replaces the whole document, as one undoable change. */
  function setDoc(content: string) {
    if (!view) return;
    view.dispatch({ changes: { from: 0, to: view.state.doc.length, insert: content } });
  }

  async function takeServer() {
    const c = conflict;
    if (!c || !view) return;
    if (c.mine !== c.server && !(await store.confirm('Discard your changes?', 'Your edits are replaced by the server version, and this can\'t be undone.', 'Use server version', true))) return;
    conflict = null;
    if (c.lossy || c.truncated) {
      // not valid UTF-8 any more, or too large: open it the way a fresh load would (read-only)
      await load(BIG);
      return;
    }
    baseline = c.server;
    mtime = c.serverMtime;
    size = new TextEncoder().encode(c.server).length;
    // fresh state: the server's copy may use other line endings
    await mount(c.server);
    dirty = false;
  }

  /** Back to the editor with what was reviewed: the server's copy is now the base, so the
   *  next save only fails if the file changes again. */
  /** Lines from a server copy that isn't valid UTF-8 would be saved with replacement characters. */
  function lossyMerge(c: { lossy: boolean; truncated: boolean }, merged: string | null): boolean {
    if (!(c.lossy || c.truncated) || merged === null) return false;
    const why = c.lossy ? "It isn't valid UTF-8 text any more." : 'It is too large to compare.';
    store.toast('warning', "Changes can't be taken from the server's copy", `${why} Keep yours, or take the whole server version.`);
    return true;
  }

  function keepEditing(merged: string | null) {
    const c = conflict;
    if (!c || lossyMerge(c, merged)) return;
    if (merged !== null) setDoc(merged);
    mtime = c.serverMtime;
    // a truncated copy was never loaded (server is ''): keep the last baseline and size,
    // so "unsaved" still means changed since the last load or save
    if (!c.truncated) {
      baseline = c.server;
      size = new TextEncoder().encode(c.server).length;
    }
    conflict = null;
    dirty = !sameAsBaseline();
    view?.focus();
  }

  function saveMine(merged: string | null) {
    const c = conflict;
    if (!c || lossyMerge(c, merged)) return;
    if (merged !== null) setDoc(merged);
    save({ expected: c.serverMtime });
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
      store.toast('info', `Downloading ${shown}`, `To ${shownName(dir)}`, { label: 'Transfers', run: () => store.openSection('transfers') });
    } catch (e) {
      store.error('The download could not start', e);
    }
  }

  /** Only documents, images, audio and video open: the core refuses programs and scripts. */
  async function openLocalApp() {
    try {
      const r = await api.sftpOpenLocal(hostId, path);
      if (r.refused) {
        if (await store.confirm(`Not opened: ${shown}`, `${r.refused} Download it instead?`, 'Download…')) downloadCopy();
        return;
      }
      store.toast('success', `Opened ${shown}`, 'Changes are uploaded when you save the file in the other app.');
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
    const t = (dirty ? '● ' : '') + shown;
    const live = untrack(self);
    if (live.title !== t) live.title = t;
  });

  // save automatically once the host is back
  $effect(() => {
    if (connState === 'connected' && untrack(() => offline !== null && !saving)) save();
  });

  $effect(() => {
    const ro = readOnly;
    untrack(() => view?.dispatch({ effects: roComp.reconfigure(EditorState.readOnly.of(ro)) }));
  });

  // colors follow dark/light and the OS theme (the accent is a CSS variable already)
  $effect(() => {
    void store.themeVersion;
    const light = isLight();
    untrack(() => view?.dispatch({ effects: themeComp.reconfigure(theme(light)) }));
  });

  // a tab restored from the last session opens its file only once it is shown
  $effect(() => {
    if (deferred || started) return;
    started = true;
    untrack(() => load());
  });

  onMount(() => {
    return () => {
      clearTimeout(dirtyTimer);
      view?.destroy();
      view = null;
    };
  });
</script>

<svelte:window onkeydown={onKey} />

{#if deferred}
  <div class="ed">
    <div class="empty">
      <Icon name="fileCode" size={28} />
      <h3>{shown}</h3>
      <p>Restored from your last session · {host?.label ?? 'server'}:{shownName(path)}</p>
      <button class="btn pri" onclick={() => store.updateTab(tab.id, { deferred: false })}><Icon name="bolt" size={14} />Open</button>
    </div>
  </div>
{:else}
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
    <button class="btn pri sm" onclick={() => save()} disabled={status !== 'ready' || saving || readOnly || !!conflict} title={lossy ? "This file isn't valid UTF-8, so it can't be saved from here" : undefined}>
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
  {#if lossy && status === 'ready'}
    <div class="banner warn bn">
      <Icon name="lock" size={15} />
      <span class="grow">This file isn't valid UTF-8 text, so it's open read-only: saving it from here would change its bytes. Characters that couldn't be read show as �.</span>
      <button class="btn sm" onclick={openLocalApp}><Icon name="external" size={13} />Open with local app</button>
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
    {#if conflict?.truncated}
      <div class="empty">
        <Icon name="alert" size={26} />
        <h3>The file changed on the server</h3>
        <p>Its copy there is {fmtBytes(conflict.size)}, too large to compare with yours, so changes can't be merged.</p>
        <div class="row">
          <button class="btn" onclick={takeServer} disabled={saving}>Use the server version</button>
          <button class="btn" onclick={() => keepEditing(null)} disabled={saving}>Back to editing</button>
          <button class="btn pri" onclick={() => saveMine(null)} disabled={saving}>{#if saving}<span class="spinner"></span>{/if}Replace it with mine</button>
        </div>
      </div>
    {:else if conflict}
      <!-- a new conflict starts fresh: earlier hunk picks belong to the old diff -->
      {#key conflict.serverMtime}
      <EditorDiff
        server={conflict.server}
        mine={conflict.mine}
        serverMtime={conflict.serverMtime}
        {sudo}
        busy={saving}
        ontake={takeServer}
        onkeep={keepEditing}
        onsavemine={saveMine}
      />
      {/key}
    {/if}
    <div class="cm selectable" class:hidden={!!conflict || status !== 'ready'} bind:this={cmHost}></div>
    {#if status === 'loading'}
      <div class="empty"><span class="spinner"></span><p>Opening {shown}…</p></div>
    {:else if status === 'error'}
      <div class="empty">
        <Icon name="alert" size={26} class="errico" />
        <h3>Could not open {shown}</h3>
        <p class="selectable">{loadError}</p>
        <button class="btn pri" onclick={() => load()}><Icon name="refresh" size={14} />Retry</button>
      </div>
    {:else if status === 'binary'}
      <div class="empty">
        <Icon name="file" size={28} />
        <h3>This file looks binary</h3>
        <!-- the full name and extension, so a disguised one (report.pdf.exe) shows -->
        <p class="fullname selectable" title={path}>{shown}</p>
        <p>{ext ? `A .${shownName(ext)} file` : 'No extension'}, {fmtBytes(size)} on {host?.label ?? 'the server'}. The built-in editor only opens text.</p>
        <div class="row">
          <button class="btn pri" onclick={downloadCopy}><Icon name="download" size={14} />Download…</button>
          <button class="btn" onclick={openLocalApp} title="Documents, images, audio and video only"><Icon name="external" size={14} />Open with local app</button>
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
      {#if readOnly}<span class="warnc">Read-only</span>{/if}
      <span>{langName}</span>
      <span title={mixedEol ? 'This file mixes line endings; they are kept as they are' : 'Line endings, kept as the file has them'}>{eolLabel}</span>
      <span class:warnc={lossy} title={lossy ? 'Some bytes are not valid UTF-8' : undefined}>{lossy ? 'Not UTF-8' : bom ? 'UTF-8 with BOM' : 'UTF-8'}</span>
      <span class="kbd">Ctrl F</span><span>Find</span>
    </div>
  {/if}
</div>
{/if}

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
  .fullname { font: 12.5px var(--mono); color: var(--fg); word-break: break-all; }
</style>
