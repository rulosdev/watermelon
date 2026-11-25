<script lang="ts">
  import { onDestroy, onMount } from 'svelte';
  import { Terminal } from '@xterm/xterm';
  import { FitAddon } from '@xterm/addon-fit';
  import { SearchAddon } from '@xterm/addon-search';
  import { Unicode11Addon } from '@xterm/addon-unicode11';
  import '@xterm/xterm/css/xterm.css';
  import { api, copyText, errorMessage, openUrl } from '../lib/api';
  import { store, type Tab } from '../lib/state.svelte';
  import { actionFor } from '../lib/keys';
  import Icon from './Icon.svelte';
  import { dropIn, fadeOut, liftOut, popOut } from '../lib/motion';

  let {
    tab,
    active = true,
    oninput = null,
    oncwd = null,
    production = false,
  }: {
    tab: Tab;
    active?: boolean;
    /** Return true to take over the input (broadcast). */
    oninput?: ((data: string) => boolean) | null;
    oncwd?: ((path: string) => void) | null;
    production?: boolean;
  } = $props();

  let host: HTMLDivElement;
  let term: Terminal | null = null;
  let fit: FitAddon | null = null;
  let search: SearchAddon | null = null;
  let sid = $state<string | null>(null);
  let error = $state<string | null>(null);
  let connecting = $state(true);
  let fontSize = $state(13);
  let searchOpen = $state(false);
  let searchText = $state('');
  let searchRegex = $state(false);
  let searchCase = $state(false);
  let searchInput: HTMLInputElement | undefined = $state();
  let bell = $state(false);
  let pasteAsk = $state<{ text: string; lines: number } | null>(null);
  let linkAsk = $state<string | null>(null);
  let clipAsk = $state<string | null>(null);
  let ro: ResizeObserver | null = null;
  let resizeTimer: ReturnType<typeof setTimeout> | null = null;
  let cwdTimer: ReturnType<typeof setTimeout> | null = null;
  let home = '';
  let lastCwd = '';
  let osc7Seen = false;
  let scanned = 0;
  let disposed = false;

  const settings = $derived(store.settings);
  const exited = $derived(!!tab.exited);
  const termState = $derived(sid ? store.termState[sid] : undefined);

  function cssVar(name: string, fallback: string): string {
    return getComputedStyle(document.documentElement).getPropertyValue(name).trim() || fallback;
  }

  function theme() {
    const light = document.documentElement.classList.contains('light');
    const accent = cssVar('--accent', '#C41E3A');
    return light
      ? {
          background: '#ffffff', foreground: '#2b2b33', cursor: accent, cursorAccent: '#ffffff', selectionBackground: '#c41e3a33',
          black: '#24292f', red: '#cf222e', green: '#1a7f37', yellow: '#9a6700', blue: '#0b5bd3', magenta: '#8250df', cyan: '#0b7b8a', white: '#6e7781',
          brightBlack: '#57606a', brightRed: '#a40e26', brightGreen: '#2da44e', brightYellow: '#bf8700', brightBlue: '#218bff', brightMagenta: '#a475f9', brightCyan: '#3192aa', brightWhite: '#8c959f',
        }
      : {
          background: cssVar('--tbg', '#111215'), foreground: '#d6d8de', cursor: accent, cursorAccent: '#111215', selectionBackground: '#ffffff30',
          black: '#1b1d22', red: '#ff7b72', green: '#7ee787', yellow: '#e3b341', blue: '#79b8ff', magenta: '#d2a8ff', cyan: '#56d4dd', white: '#c9d1d9',
          brightBlack: '#6e7681', brightRed: '#ffa198', brightGreen: '#a5f0b0', brightYellow: '#f2cc60', brightBlue: '#a5d6ff', brightMagenta: '#e2c5ff', brightCyan: '#8ae4ea', brightWhite: '#ffffff',
        };
  }

  function applyOptions() {
    if (!term || !settings) return;
    const t = settings.terminal;
    term.options.fontFamily = t.fontFamily;
    term.options.fontSize = fontSize;
    term.options.lineHeight = t.lineHeight;
    term.options.cursorStyle = t.cursorStyle;
    term.options.cursorBlink = t.cursorBlink;
    term.options.scrollback = t.scrollback;
    term.options.theme = theme();
    fit?.fit();
  }

  $effect(() => {
    // react to settings / accent changes
    void settings?.terminal;
    void settings?.accent;
    void settings?.appearance;
    applyOptions();
  });

  $effect(() => {
    if (active && term) {
      setTimeout(() => {
        fit?.fit();
        term?.focus();
      }, 0);
    }
  });

  function send(data: string) {
    if (!sid || exited) return;
    if (oninput && oninput(data)) return;
    api.terminalWrite(sid, data).catch(() => {});
  }

  async function doPaste(text: string) {
    if (!sid || !term) return;
    const lines = text.split(/\r?\n/).length;
    const policy = settings?.security.pasteWarning ?? 'always';
    const warn = lines > 1 && (policy === 'always' || production || (policy === 'production' && production));
    if (warn) {
      pasteAsk = { text, lines };
      return;
    }
    await pasteNow(text);
  }

  async function pasteNow(text: string) {
    pasteAsk = null;
    if (!sid || !term) return;
    if (oninput) {
      // broadcast: send the (sanitized by the core) paste to every pane
      if (oninput(text.replace(/\r?\n/g, '\r'))) return;
    }
    await api.terminalPaste(sid, text, term.modes.bracketedPasteMode).catch((e) => store.error('Paste failed', e));
    term.focus();
  }

  async function handlePasteEvent(e: ClipboardEvent) {
    e.preventDefault();
    e.stopPropagation();
    const items = e.clipboardData?.items ?? [];
    for (const it of Array.from(items)) {
      if (it.kind === 'file' && it.type.startsWith('image/') && tab.kind === 'local') {
        const f = it.getAsFile();
        if (f) await attachImage(f);
        return;
      }
    }
    const text = e.clipboardData?.getData('text/plain') ?? '';
    if (text) await doPaste(text);
  }

  async function attachImage(f: File) {
    const buf = new Uint8Array(await f.arrayBuffer());
    let bin = '';
    for (let i = 0; i < buf.length; i += 0x8000) bin += String.fromCharCode(...buf.subarray(i, i + 0x8000));
    const ext = (f.type.split('/')[1] || 'png').replace('jpeg', 'jpg');
    try {
      const path = await api.agentAttachImage(btoa(bin), ext);
      send(path + ' ');
      store.toast('success', 'Image attached', path);
    } catch (e) {
      store.error('Could not attach the image', e);
    }
  }

  function openLink(uri: string) {
    if (!/^https?:\/\//i.test(uri)) {
      store.toast('warning', 'Link blocked', 'Only http and https links can be opened.');
      return;
    }
    if (settings?.security.linkOpen === 'allow') openUrl(uri).catch((e) => store.error('Could not open the link', e));
    else linkAsk = uri;
  }

  function osc52(data: string): boolean {
    const idx = data.indexOf(';');
    const payload = idx >= 0 ? data.slice(idx + 1) : data;
    // Reads ("?") are always refused: a server must never see your clipboard.
    if (payload === '?' || !payload) return true;
    const policy = settings?.security.osc52Write ?? 'ask';
    if (policy === 'deny') return true;
    let text = '';
    try {
      text = new TextDecoder().decode(Uint8Array.from(atob(payload), (c) => c.charCodeAt(0)));
    } catch {
      return true;
    }
    if (policy === 'allow') copyText(text).catch(() => {});
    else clipAsk = text;
    return true;
  }

  function osc7(data: string): boolean {
    // file://host/path
    const m = /^file:\/\/[^/]*(\/.*)$/.exec(data);
    if (m) {
      osc7Seen = true;
      setCwd(decodeURIComponent(m[1]));
    }
    return true;
  }

  function setCwd(p: string) {
    if (!p || p === lastCwd) return;
    lastCwd = p;
    oncwd?.(p);
  }

  // Fallback cwd tracking from prompts like "user@host:/srv/api$ " or "user@host:~/x$ ".
  function scanPrompt() {
    // the shell reports its folder exactly (OSC 7): don't second-guess it from the screen
    if (!term || osc7Seen) return;
    const b = term.buffer.active;
    const line = b.getLine(b.cursorY + b.viewportY)?.translateToString(true) ?? '';
    // bash/zsh "user@host:/path$ " and fish "user@host ~/path> "
    const m = /[\w.-]+@[\w.-]+:([~/][^$#]*?)[$#] ?$/.exec(line) ?? /[\w.-]+@[\w.-]+ ([~/][^>]*?)> ?$/.exec(line);
    if (m) {
      let p = m[1].trim();
      if (p.startsWith('~') && home) p = home + p.slice(1);
      if (p.startsWith('/')) setCwd(p);
    }
  }

  // Highlight rules (ERROR, WARN…) as decorations on new lines.
  function highlight() {
    if (!term || !settings) return;
    const rules = settings.highlightRules.filter((r) => r.enabled && r.pattern);
    if (!rules.length) return;
    const b = term.buffer.active;
    const end = b.baseY + b.cursorY;
    const start = Math.max(scanned, end - 200);
    for (let y = start; y < end; y++) {
      const text = b.getLine(y)?.translateToString(true) ?? '';
      if (!text) continue;
      for (const r of rules) {
        let re: RegExp;
        try {
          re = new RegExp(r.pattern, 'g');
        } catch {
          continue;
        }
        for (const m of text.matchAll(re)) {
          if (!m[0]) continue;
          const marker = term.registerMarker(y - (b.baseY + b.cursorY));
          if (!marker) continue;
          term.registerDecoration({ marker, x: m.index ?? 0, width: m[0].length, foregroundColor: r.color, layer: 'top' });
        }
      }
    }
    scanned = end;
  }

  async function start() {
    error = null;
    connecting = true;
    tab.exited = false;
    const t = term!;
    const onData = (d: Uint8Array) => {
      t.write(d, () => {
        if (cwdTimer) clearTimeout(cwdTimer);
        cwdTimer = setTimeout(() => {
          scanPrompt();
          highlight();
        }, 120);
      });
    };
    try {
      let id: string;
      if (tab.kind === 'local') {
        id = await api.terminalOpenLocal({ cols: t.cols, rows: t.rows, cwd: tab.path, command: tab.command, shell: tab.shell }, onData);
        tab.command = null; // only once
      } else {
        id = await api.terminalOpen(tab.hostId!, t.cols, t.rows, onData);
        api.sftpHome(tab.hostId!).then((h) => (home = h)).catch(() => {});
      }
      if (disposed) {
        api.terminalClose(id).catch(() => {});
        return;
      }
      sid = id;
      tab.sessionId = id;
      store.termInsert[id] = (text: string) => api.terminalWrite(id, text).catch(() => {});
      api.terminalResize(id, t.cols, t.rows).catch(() => {});
    } catch (e) {
      error = errorMessage(e);
    } finally {
      connecting = false;
    }
  }

  export function reconnect() {
    term?.reset();
    scanned = 0;
    start();
  }

  function onKey(e: KeyboardEvent): boolean {
    if (e.type !== 'keydown') return true;
    const action = actionFor(e, settings);
    switch (action) {
      case 'copy': {
        const s = term?.getSelection();
        if (s) copyText(s).catch(() => {});
        return false;
      }
      case 'paste':
        navigator.clipboard.readText().then((t) => { if (t) doPaste(t); }).catch(() => {});
        return false;
      case 'findInTerminal':
        searchOpen = true;
        setTimeout(() => searchInput?.focus(), 0);
        return false;
      case 'zoomIn':
        fontSize = Math.min(32, fontSize + 1);
        applyOptions();
        return false;
      case 'zoomOut':
        fontSize = Math.max(8, fontSize - 1);
        applyOptions();
        return false;
      case 'zoomReset':
        fontSize = settings?.terminal.fontSize ?? 13;
        applyOptions();
        return false;
    }
    // let app-level shortcuts through
    if (action) return false;
    return true;
  }

  function doSearch(forward = true) {
    if (!search || !searchText) return;
    const opts = { regex: searchRegex, caseSensitive: searchCase, decorations: { matchOverviewRuler: '#e3b341', activeMatchColorOverviewRuler: '#C41E3A', matchBackground: '#e3b34155', activeMatchBackground: '#C41E3A99' } };
    if (forward) search.findNext(searchText, opts);
    else search.findPrevious(searchText, opts);
  }

  onMount(() => {
    fontSize = settings?.terminal.fontSize ?? 13;
    term = new Terminal({
      allowProposedApi: true,
      fontFamily: settings?.terminal.fontFamily,
      fontSize,
      lineHeight: settings?.terminal.lineHeight ?? 1.25,
      cursorStyle: settings?.terminal.cursorStyle ?? 'block',
      cursorBlink: settings?.terminal.cursorBlink ?? true,
      scrollback: settings?.terminal.scrollback ?? 10000,
      theme: theme(),
      macOptionIsMeta: true,
      rightClickSelectsWord: false,
      drawBoldTextInBrightColors: false,
      // window manipulation / title reporting stay disabled (xterm default)
      linkHandler: {
        activate: (_e, text) => openLink(text),
        allowNonHttpProtocols: false,
      },
    });
    fit = new FitAddon();
    search = new SearchAddon();
    term.loadAddon(fit);
    term.loadAddon(search);
    const uni = new Unicode11Addon();
    term.loadAddon(uni);
    term.unicode.activeVersion = '11';
    term.open(host);
    const renderer = settings?.terminal.renderer ?? 'auto';
    if (renderer !== 'dom') {
      import('@xterm/addon-webgl')
        .then(({ WebglAddon }) => {
          if (!term || disposed) return;
          try {
            const gl = new WebglAddon();
            gl.onContextLoss(() => gl.dispose());
            term.loadAddon(gl);
          } catch {
            /* DOM renderer fallback */
          }
        })
        .catch(() => {});
    }
    term.parser.registerOscHandler(52, osc52);
    term.parser.registerOscHandler(7, osc7);
    term.registerLinkProvider({
      provideLinks: (y, cb) => {
        const line = term!.buffer.active.getLine(y - 1)?.translateToString(true) ?? '';
        const links = [];
        const re = /https?:\/\/[^\s"'<>()]+[^\s"'<>().,;:!?]/g;
        for (const m of line.matchAll(re)) {
          const x = (m.index ?? 0) + 1;
          links.push({ range: { start: { x, y }, end: { x: x + m[0].length - 1, y } }, text: m[0], activate: () => openLink(m[0]) });
        }
        if (tab.kind === 'terminal' && tab.hostId) {
          const pre = /(?:^|\s)(\/(?:[\w.@+-]+\/)*[\w.@+-]+\/?)/g;
          for (const m of line.matchAll(pre)) {
            const p = m[1];
            const x = (m.index ?? 0) + m[0].indexOf(p) + 1;
            links.push({
              range: { start: { x, y }, end: { x: x + p.length - 1, y } },
              text: p,
              decorations: { underline: true, pointerCursor: true },
              activate: (ev: MouseEvent) => {
                if (ev.ctrlKey || ev.metaKey) store.openEditor(tab.hostId!, p);
                else {
                  tab.companion = true;
                  setCwd(p.endsWith('/') ? p : p.replace(/\/[^/]*$/, '') || '/');
                }
              },
            });
          }
        }
        cb(links);
      },
    });
    term.onData(send);
    term.onBinary((d) => send(d));
    term.onBell(() => {
      if (settings?.terminal.bell === 'none') return;
      bell = true;
      setTimeout(() => (bell = false), 180);
    });
    term.onTitleChange((t) => {
      if (t && tab.kind === 'local') tab.title = t.slice(0, 40);
    });
    term.onSelectionChange(() => {
      if (settings?.terminal.copyOnSelect) {
        const s = term?.getSelection();
        if (s) copyText(s).catch(() => {});
      }
    });
    term.attachCustomKeyEventHandler(onKey);
    host.addEventListener('paste', handlePasteEvent, true);
    fit.fit();
    ro = new ResizeObserver(() => {
      if (resizeTimer) clearTimeout(resizeTimer);
      resizeTimer = setTimeout(() => {
        if (!term || !host.offsetWidth) return;
        fit?.fit();
        if (sid) api.terminalResize(sid, term.cols, term.rows).catch(() => {});
      }, 60);
    });
    ro.observe(host);
    start();
  });

  onDestroy(() => {
    disposed = true;
    ro?.disconnect();
    host?.removeEventListener('paste', handlePasteEvent, true);
    if (sid) {
      delete store.termInsert[sid];
      api.terminalClose(sid).catch(() => {});
    }
    term?.dispose();
  });
</script>

<div class="wrap" class:bell>
  <div class="term-host" bind:this={host} role="presentation" ondragover={(e) => e.preventDefault()} ondrop={async (e) => {
    e.preventDefault();
    const files = Array.from(e.dataTransfer?.files ?? []);
    const img = files.find((f) => f.type.startsWith('image/'));
    if (img && tab.kind === 'local') await attachImage(img);
    else {
      const text = e.dataTransfer?.getData('text/plain');
      if (text) send(text.includes(' ') ? `'${text.replace(/'/g, "'\\''")}'` : text);
    }
  }}></div>

  {#if searchOpen}
    <div class="searchbar" in:dropIn out:liftOut>
      <Icon name="search" size={14} />
      <input class="input" bind:this={searchInput} bind:value={searchText} placeholder="Find" onkeydown={(e) => {
        if (e.key === 'Enter') doSearch(!e.shiftKey);
        if (e.key === 'Escape') { searchOpen = false; search?.clearDecorations(); term?.focus(); }
      }} oninput={() => doSearch(true)} />
      <button class="iconbtn" class:on={searchCase} title="Match case" onclick={() => (searchCase = !searchCase)}>Aa</button>
      <button class="iconbtn" class:on={searchRegex} title="Regular expression" onclick={() => (searchRegex = !searchRegex)}>.*</button>
      <button class="iconbtn" title="Previous" onclick={() => doSearch(false)}><Icon name="up" size={14} /></button>
      <button class="iconbtn" title="Next" onclick={() => doSearch(true)}><Icon name="down" size={14} /></button>
      <button class="iconbtn" title="Close" onclick={() => { searchOpen = false; search?.clearDecorations(); term?.focus(); }}><Icon name="x" size={14} /></button>
    </div>
  {/if}

  {#if connecting && !error}
    <div class="state"><span class="spinner"></span>{tab.kind === 'local' ? 'Starting shell…' : `Connecting to ${store.hostById(tab.hostId)?.label ?? 'host'}…`}
      {#if store.authPending.length}<span class="mut">· answer the prompt window</span>{/if}
    </div>
  {/if}
  {#if termState === 'reconnecting'}
    <div class="state warnstate"><span class="spinner"></span>Reconnecting…</div>
  {/if}
  {#if error}
    <div class="cover">
      <div class="card errcard">
        <div class="hd"><Icon name="alert" class="acc" />Could not open the session</div>
        <div class="bd">
          <p class="selectable">{error}</p>
          <div class="row">
            {#if tab.hostId}<button class="btn" onclick={() => store.editHost(tab.hostId!)}><Icon name="edit" size={14} />Edit host</button>{/if}
            <span class="grow"></span>
            <button class="btn pri" onclick={reconnect}><Icon name="refresh" size={14} />Try again</button>
          </div>
        </div>
      </div>
    </div>
  {:else if exited}
    <div class="exitbar">
      <Icon name="info" size={14} />Session ended
      <span class="grow"></span>
      <button class="btn sm" onclick={reconnect}><Icon name="refresh" size={13} />{tab.kind === 'local' ? 'Restart' : 'Reconnect'}</button>
      <button class="btn sm ghost" onclick={() => store.closeTab(tab.id)}>Close tab</button>
    </div>
  {/if}
</div>

{#if pasteAsk}
  <div class="overlay" role="presentation" out:fadeOut>
    <div class="dlg" style="width: min(560px, 94vw)" out:popOut>
      <div class="dh"><Icon name="alert" class="acc" />Paste {pasteAsk.lines} lines{production ? ' into a production host' : ''}?</div>
      <div class="db">
        <p class="mut">Each line may run as a command. Check what you are pasting:</p>
        <pre class="preview selectable">{pasteAsk.text.slice(0, 4000)}</pre>
      </div>
      <div class="df"><span class="grow"></span>
        <button class="btn" onclick={() => { pasteAsk = null; term?.focus(); }}>Cancel</button>
        <button class="btn pri" onclick={() => pasteNow(pasteAsk!.text)}>Paste</button>
      </div>
    </div>
  </div>
{/if}

{#if linkAsk}
  <div class="overlay" role="presentation" out:fadeOut>
    <div class="dlg" style="width: min(520px, 94vw)" out:popOut>
      <div class="dh"><Icon name="external" class="acc" />Open this link?</div>
      <div class="db"><p>The program in the terminal points to:</p><code class="url selectable">{linkAsk}</code></div>
      <div class="df"><span class="grow"></span>
        <button class="btn" onclick={() => (linkAsk = null)}>Cancel</button>
        <button class="btn pri" onclick={() => { openUrl(linkAsk!).catch((e) => store.error('Could not open', e)); linkAsk = null; }}>Open in browser</button>
      </div>
    </div>
  </div>
{/if}

{#if clipAsk !== null}
  <div class="overlay" role="presentation" out:fadeOut>
    <div class="dlg" style="width: min(520px, 94vw)" out:popOut>
      <div class="dh"><Icon name="copy" class="acc" />Copy to your clipboard?</div>
      <div class="db"><p>A program on {store.hostById(tab.hostId)?.label ?? 'this terminal'} wants to put {clipAsk.length} characters on your clipboard.</p><pre class="preview selectable">{clipAsk.slice(0, 1000)}</pre></div>
      <div class="df"><span class="grow"></span>
        <button class="btn" onclick={() => (clipAsk = null)}>Don't copy</button>
        <button class="btn pri" onclick={() => { copyText(clipAsk!).catch(() => {}); clipAsk = null; }}>Copy</button>
      </div>
    </div>
  </div>
{/if}

<style>
  .wrap { position: absolute; inset: 0; background: var(--tbg); }
  .wrap.bell { box-shadow: inset 0 0 0 2px var(--accent); }
  .searchbar { position: absolute; top: 8px; right: 14px; z-index: 5; display: flex; align-items: center; gap: 4px; padding: 5px 6px 5px 10px; border-radius: 9px; background: var(--card); border: 1px solid var(--line); box-shadow: var(--elev-2), var(--edge); color: var(--muted); }
  .searchbar .input { width: 200px; height: 26px; }
  .searchbar .iconbtn { font: 600 11px var(--mono); }
  .state { position: absolute; left: 14px; bottom: 12px; display: flex; align-items: center; gap: 8px; padding: 6px 12px; border-radius: 999px; background: var(--card); border: 1px solid var(--line); font-size: 12px; z-index: 4; }
  .warnstate { border-color: color-mix(in srgb, var(--warn) 50%, transparent); }
  .cover { position: absolute; inset: 0; display: grid; place-items: center; background: color-mix(in srgb, var(--tbg) 80%, transparent); z-index: 6; }
  .errcard { width: min(520px, 90%); }
  .errcard p { font-size: 12.5px; word-break: break-word; }
  .exitbar { position: absolute; left: 0; right: 0; bottom: 0; display: flex; align-items: center; gap: 8px; padding: 8px 14px; background: var(--card); border-top: 1px solid var(--line); font-size: 12.5px; z-index: 5; }
  .preview { max-height: 240px; overflow: auto; font: 12px/1.5 var(--mono); background: var(--inp); border: 1px solid var(--line); border-radius: 7px; padding: 8px 10px; white-space: pre-wrap; word-break: break-all; }
  .url { font: 12px var(--mono); word-break: break-all; padding: 8px 10px; background: var(--inp); border: 1px solid var(--line); border-radius: 7px; display: block; }
</style>
