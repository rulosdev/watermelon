<script lang="ts" module>
  // One audio context for every terminal's bell, made on the first beep.
  let audio: AudioContext | null = null;
  let lastBeep = 0;

  /** A short, quiet sine blip; a burst of bells plays once. */
  function beep() {
    const now = performance.now();
    if (now - lastBeep < 120) return;
    lastBeep = now;
    try {
      audio ??= new AudioContext();
      if (audio.state === 'suspended') audio.resume().catch(() => {});
      const t0 = audio.currentTime;
      const osc = audio.createOscillator();
      const gain = audio.createGain();
      osc.type = 'sine';
      osc.frequency.setValueAtTime(880, t0);
      gain.gain.setValueAtTime(0.0001, t0);
      gain.gain.exponentialRampToValueAtTime(0.05, t0 + 0.008);
      gain.gain.exponentialRampToValueAtTime(0.0001, t0 + 0.14);
      osc.connect(gain).connect(audio.destination);
      osc.start(t0);
      osc.stop(t0 + 0.15);
    } catch {
      /* no audio output */
    }
  }

  const PROMPT_END = /[$#%>❯➜»λ]\s*$/;

  /** Focuses a dialog button right away (before the dialog picks its default). */
  function focusWhen(node: HTMLElement, on: boolean) {
    if (on) setTimeout(() => node.focus(), 0);
  }
</script>

<script lang="ts">
  import { onDestroy, onMount, untrack } from 'svelte';
  import { Terminal, type IMarker } from '@xterm/xterm';
  import { FitAddon } from '@xterm/addon-fit';
  import { SearchAddon } from '@xterm/addon-search';
  import { Unicode11Addon } from '@xterm/addon-unicode11';
  import type { DragDropEvent } from '@tauri-apps/api/webview';
  import '@xterm/xterm/css/xterm.css';
  import { api, copyText, errorMessage, isTauri, notify, openUrl, pickFile, revealPath } from '../lib/api';
  import { store, fmtDuration, type MenuItem, type Tab } from '../lib/state.svelte';
  import { actionFor, binding, pretty, terminalTakes } from '../lib/keys';

  const TERMINAL_ACTIONS = new Set(['copy', 'paste', 'findInTerminal', 'zoomIn', 'zoomOut', 'zoomReset', 'historySearch']);
  import { anyModalOpen } from '../lib/modalStack';
  import Icon from './Icon.svelte';
  import Modal from './Modal.svelte';
  import TerminalHistory from './TerminalHistory.svelte';
  import { dropIn, fadeOut, liftOut } from '../lib/motion';
  import { baseName, drag, joinPath, shellQuote, shownName } from '../sections/parts/SftpFiles';

  let {
    tab,
    active = true,
    oninput = null,
    onpaste = null,
    oncwd = null,
    production = false,
    owner = null,
    onclosepane = null,
  }: {
    tab: Tab;
    active?: boolean;
    /** Return true to take over the input (broadcast). */
    oninput?: ((data: string) => boolean) | null;
    /** Return true to take over a paste (broadcast pastes into every pane). */
    onpaste?: ((text: string) => boolean) | null;
    oncwd?: ((path: string) => void) | null;
    production?: boolean;
    /** The app tab this terminal lives in when it isn't `tab` itself (split pane, broadcast grid). */
    owner?: Tab | null;
    /** For panes inside a tab: the "session ended" bar closes the pane instead of the tab. */
    onclosepane?: (() => void) | null;
  } = $props();

  let host: HTMLDivElement;
  let term: Terminal | null = null;
  let fit: FitAddon | null = null;
  let search: SearchAddon | null = null;
  let ready = $state(false);
  let sid = $state<string | null>(null);
  let error = $state<string | null>(null);
  let connecting = $state(true);
  let zoom = $state(0);
  let searchOpen = $state(false);
  let searchText = $state('');
  let searchRegex = $state(false);
  let searchCase = $state(false);
  let searchInput: HTMLInputElement | undefined = $state();
  let bell = $state(false);
  let pasteAsk = $state<{ text: string; lines: number } | null>(null);
  let linkAsk = $state<string | null>(null);
  let clipAsk = $state<string | null>(null);
  let historyOpen = $state<{ query: string } | null>(null);
  let dropHint = $state<string | null>(null);
  let ro: ResizeObserver | null = null;
  let resizeTimer: ReturnType<typeof setTimeout> | null = null;
  let cwdTimer: ReturnType<typeof setTimeout> | null = null;
  let unlistenDrop: (() => void) | undefined;
  let home = '';
  let lastCwd = '';
  let osc7Seen = false;
  let scanMark: IMarker | null = null;
  let disposed = false;

  // What is being typed at the prompt (command history). `typed` is only trusted while
  // nothing but plain keys were pressed; otherwise the line is read back from the screen.
  let typed = '';
  let typedDirty = false;
  let inputMark: IMarker | null = null;
  let inputCol = 0;
  let lastCommand = '';

  // Shell integration (OSC 133): prompt / command boundaries and exit codes.
  let integration = false;
  let atPrompt = true;
  let cmdStartedAt: number | null = null;
  let enterAt: number | null = null;

  const settings = $derived(store.settings);
  const exited = $derived(!!tab.exited || (!!sid && !!store.exitedSessions[sid]));
  const termState = $derived(sid ? store.termState[sid] : undefined);
  const remote = $derived(tab.kind === 'terminal' && !!tab.hostId);
  const hostLabel = $derived(store.hostById(tab.hostId)?.label ?? (tab.kind === 'local' ? 'this computer' : 'the server'));
  const logPath = $derived(sid ? store.terminalLogs[sid] : undefined);
  /** The app tab: for split, files beside and "close tab". */
  const app = $derived(owner ?? tab);
  const splittable = $derived(app.kind === 'terminal' || app.kind === 'local');
  const baseFont = $derived(settings?.terminal.fontSize ?? 13);
  const fontSize = $derived(Math.min(32, Math.max(8, baseFont + zoom)));
  const asking = $derived(!!pasteAsk || !!linkAsk || clipAsk !== null);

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

  function refit() {
    if (!term || !host?.offsetWidth) return;
    fit?.fit(); // the PTY follows through term.onResize
  }

  /** Focus the terminal, unless a dialog or the palette owns the keyboard. */
  function focusIfFree() {
    if (!term || disposed || historyOpen || anyModalOpen() || store.paletteOpen || store.askDialog) return;
    term.focus();
  }

  /** After a dialog, menu or overlay: give the keyboard back to the shell. */
  function refocus() {
    setTimeout(() => {
      if (!disposed && host?.offsetWidth) term?.focus();
    }, 0);
  }

  export function focus(): void {
    term?.focus();
  }

  // font, cursor and scrollback follow the settings (and the zoom keys)
  $effect(() => {
    const t = settings?.terminal;
    const size = fontSize;
    if (!ready || !term || !t) return;
    term.options.fontFamily = t.fontFamily;
    term.options.fontSize = size;
    term.options.lineHeight = t.lineHeight;
    term.options.cursorStyle = t.cursorStyle;
    term.options.cursorBlink = t.cursorBlink;
    term.options.scrollback = t.scrollback;
    untrack(refit);
  });

  // colors follow the accent, dark/light and the OS theme
  $effect(() => {
    void store.themeVersion;
    void settings?.accent;
    void settings?.appearance;
    if (!ready || !term) return;
    term.options.theme = theme();
  });

  // focus when shown (and right after mounting, once the terminal exists)
  $effect(() => {
    if (!active || !ready) return;
    const t = setTimeout(() => {
      refit();
      focusIfFree();
    }, 0);
    return () => clearTimeout(t);
  });

  function send(data: string) {
    if (!sid || exited || asking) return;
    if (oninput && oninput(data)) return;
    api.terminalWrite(sid, data).catch(() => {});
  }

  // ------------------------------------------------------------ paste

  async function doPaste(text: string) {
    if (!sid || !term || exited) return;
    const lines = text.split(/\r?\n/).length;
    const policy = settings?.security.pasteWarning ?? 'always';
    const warn = lines > 1 && (policy === 'always' || production);
    if (warn) {
      term.blur();
      pasteAsk = { text, lines };
      return;
    }
    await pasteNow(text);
  }

  async function pasteNow(text: string) {
    pasteAsk = null;
    if (!sid || !term) return;
    markDirty();
    if (onpaste && onpaste(text)) {
      refocus();
      return;
    }
    await api.terminalPaste(sid, text, term.modes.bracketedPasteMode).catch((e) => store.error('Paste failed', e));
    refocus();
  }

  /** Pastes into this terminal only (sanitized, bracketed when the shell asks for it). */
  export function pasteDirect(text: string): void {
    if (!sid || !term || exited) return;
    markDirty();
    api.terminalPaste(sid, text, term.modes.bracketedPasteMode).catch((e) => store.error('Paste failed', e));
  }

  function cancelPaste() {
    pasteAsk = null;
    refocus();
  }

  function readClipboard() {
    navigator.clipboard
      .readText()
      .then((t) => {
        if (t) doPaste(t);
      })
      .catch(() => store.toast('warning', 'Could not read the clipboard'));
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
      pasteDirect(shellQuote(path) + ' ');
      store.toast('success', 'Image attached', path);
    } catch (e) {
      store.error('Could not attach the image', e);
    }
  }

  // ------------------------------------------------------------ drops

  /** Text dragged in (paths from a file pane): one quoted word per line, never run. */
  async function onDrop(e: DragEvent) {
    e.preventDefault();
    const dt = e.dataTransfer;
    if (!dt) return;
    const img = Array.from(dt.files ?? []).find((f) => f.type.startsWith('image/'));
    if (img && tab.kind === 'local') {
      await attachImage(img);
      return;
    }
    const text = dt.getData('text/plain');
    if (!text || !sid || exited) return;
    const words = text.split(/\r?\n/).map((s) => s.trim()).filter(Boolean);
    if (!words.length) return;
    pasteDirect(words.map(shellQuote).join(' ') + ' ');
    refocus();
  }

  function dropTarget(): string {
    return lastCwd || tab.cwd || home;
  }

  /** Files dropped from the desktop (the webview reports them with their paths). */
  function onOsDrag(p: DragDropEvent) {
    if (drag.current) return; // a drag between file panes, not from the desktop
    if (!store.unlocked) return; // under the lock screen nothing takes drops
    if (p.type === 'leave') {
      dropHint = null;
      return;
    }
    if (!host?.offsetWidth || !sid || exited) {
      dropHint = null;
      return;
    }
    const dpr = window.devicePixelRatio || 1;
    const x = p.position.x / dpr;
    const y = p.position.y / dpr;
    const r = host.getBoundingClientRect();
    const inside = x >= r.left && x <= r.right && y >= r.top && y <= r.bottom;
    if (p.type === 'drop') {
      dropHint = null;
      if (inside && p.paths.length) dropFiles(p.paths);
      return;
    }
    const dir = dropTarget();
    dropHint = !inside ? null : remote ? `Drop to upload to ${dir ? shownName(dir) : 'the home folder'} and type the paths` : 'Drop to type the paths';
  }

  async function dropFiles(paths: string[]) {
    if (!sid) return;
    if (!remote || !tab.hostId) {
      pasteDirect(paths.map(shellQuote).join(' ') + ' ');
      refocus();
      return;
    }
    const h = tab.hostId;
    let dir = dropTarget();
    if (!dir) {
      try {
        dir = home = await api.sftpHome(h);
      } catch (e) {
        store.error('Could not find the home folder', e);
        return;
      }
    }
    try {
      await api.transferStart({ hostId: h, direction: 'upload', sources: paths, destDir: dir });
      pasteDirect(paths.map((p) => shellQuote(joinPath(dir, baseName(p)))).join(' ') + ' ');
      const what = paths.length === 1 ? shownName(baseName(paths[0])) : `${paths.length} items`;
      store.toast('info', `Uploading ${what}`, `To ${hostLabel}: ${shownName(dir)}. The ${paths.length === 1 ? 'path is' : 'paths are'} typed at the prompt.`, {
        label: 'Transfers',
        run: () => store.openSection('transfers'),
      });
    } catch (e) {
      store.error('The upload could not start', e);
    }
    refocus();
  }

  // ------------------------------------------------------------ links, clipboard, folders

  function openLink(uri: string) {
    if (!/^https?:\/\//i.test(uri)) {
      store.toast('warning', 'Link blocked', 'Only http and https links can be opened.');
      return;
    }
    if (settings?.security.linkOpen === 'allow') openUrl(uri).catch((e) => store.error('Could not open the link', e));
    else {
      term?.blur();
      linkAsk = uri;
    }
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
    else {
      term?.blur();
      clipAsk = text;
    }
    return true;
  }

  function osc7(data: string): boolean {
    // file://host/path
    const m = /^file:\/\/[^/]*(\/.*)$/.exec(data);
    if (m) {
      osc7Seen = true;
      try {
        setCwd(decodeURIComponent(m[1]));
      } catch {
        setCwd(m[1]);
      }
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
    if (b.type === 'alternate') return;
    const line = b.getLine(b.baseY + b.cursorY)?.translateToString(true) ?? '';
    // bash/zsh "user@host:/path$ " and fish "user@host ~/path> "
    const m = /[\w.-]+@[\w.-]+:([~/][^$#]*?)[$#] ?$/.exec(line) ?? /[\w.-]+@[\w.-]+ ([~/][^>]*?)> ?$/.exec(line);
    if (m) {
      let p = m[1].trim();
      if (p.startsWith('~') && home) p = home + p.slice(1);
      if (p.startsWith('/')) setCwd(p);
    }
  }

  // Highlight rules (ERROR, WARN…) as decorations on new lines. A marker remembers where the
  // last scan stopped, so it stays right when the scrollback trims or the screen is cleared.
  function highlight() {
    if (!term || !settings) return;
    const b = term.buffer.active;
    if (b.type === 'alternate') return; // full-screen programs repaint; nothing to keep
    const rules: { re: RegExp; color: string }[] = [];
    for (const r of settings.highlightRules) {
      if (!r.enabled || !r.pattern) continue;
      try {
        rules.push({ re: new RegExp(r.pattern, 'g'), color: r.color });
      } catch {
        /* an invalid pattern is skipped */
      }
    }
    if (!rules.length) return;
    const end = b.baseY + b.cursorY; // the cursor's line may still grow: scan it next time
    const from = scanMark && scanMark.line >= 0 && scanMark.line <= end ? scanMark.line : 0;
    const start = Math.max(from, end - 200);
    for (let y = start; y < end; y++) {
      const text = b.getLine(y)?.translateToString(true) ?? '';
      if (!text) continue;
      for (const r of rules) {
        r.re.lastIndex = 0;
        for (const m of text.matchAll(r.re)) {
          if (!m[0]) continue;
          const marker = term.registerMarker(y - end);
          if (!marker) continue;
          term.registerDecoration({ marker, x: m.index ?? 0, width: m[0].length, foregroundColor: r.color, layer: 'top' });
        }
      }
    }
    scanMark?.dispose();
    scanMark = term.registerMarker(0);
  }

  // ------------------------------------------------------------ command history

  function resetInput() {
    typed = '';
    typedDirty = false;
    inputMark?.dispose();
    inputMark = null;
  }

  function beginInput() {
    if (!term || term.buffer.active.type === 'alternate') return;
    inputMark?.dispose();
    inputMark = term.registerMarker(0) ?? null;
    inputCol = term.buffer.active.cursorX;
  }

  /** Something other than plain typing changed the line (paste, history pick, arrows). */
  function markDirty() {
    if (!inputMark) beginInput();
    typedDirty = true;
  }

  function track(d: string) {
    if (!term) return;
    if (term.buffer.active.type === 'alternate' || (integration && !atPrompt)) {
      if (typed || inputMark) resetInput();
      return;
    }
    if (d === '\r') {
      onEnter();
      return;
    }
    if (!inputMark) beginInput();
    for (const ch of d) {
      if (ch === '\x7f' || ch === '\b') typed = typed.slice(0, -1);
      else if (ch === '\x03' || ch === '\x15') {
        // Ctrl+C / Ctrl+U: the line is gone
        resetInput();
        return;
      } else if (ch >= ' ') typed += ch;
      else typedDirty = true; // Tab, escape sequences (arrows), other control keys
    }
  }

  /** The command on the prompt line, or null when it can't be read back from the screen
   *  (a password at a prompt that doesn't echo is never visible, so it is never kept). */
  function currentInput(): string | null {
    if (!term || !inputMark || inputMark.line < 0) return null;
    const b = term.buffer.active;
    const curY = b.baseY + b.cursorY;
    const startY = inputMark.line;
    if (startY > curY || curY - startY > 20) return null;
    const first = b.getLine(startY);
    if (!first) return null;
    // bash's reverse search redraws the line as "(reverse-i-search)`q': command"
    const search = typedDirty ? /\((?:reverse|bck|fwd)-i-search\)`[^']*': (.*)$/.exec(b.getLine(curY)?.translateToString(true) ?? '') : null;
    if (search) return search[1];
    // without shell integration, only lines typed after something that looks like a prompt
    if (!integration && !PROMPT_END.test(first.translateToString(false, 0, inputCol))) return null;
    let shown = '';
    let beforeCursor = '';
    for (let y = startY; y <= curY; y++) {
      const line = b.getLine(y);
      if (!line) return null;
      const from = y === startY ? inputCol : 0;
      if (y === curY) {
        shown += line.translateToString(true, from);
        beforeCursor += line.translateToString(false, from, Math.max(from, b.cursorX));
      } else {
        const row = line.translateToString(false, from);
        shown += row;
        beforeCursor += row;
      }
    }
    if (/i-search/.test(shown)) return null; // zsh shows its search below the line: not readable
    if (!typedDirty) {
      const t = typed.trimEnd();
      return t && shown.includes(t) ? typed : null;
    }
    return beforeCursor.trimEnd();
  }

  function onEnter() {
    const raw = currentInput();
    resetInput();
    enterAt = Date.now();
    lastCommand = '';
    if (raw === null || !raw.trim() || raw.startsWith(' ') || raw.length > 500) return;
    lastCommand = raw.trim();
    if (remote && tab.hostId) api.historyAdd(tab.hostId, lastCommand).catch(() => {});
  }

  function openHistory() {
    if (!remote || !tab.hostId) {
      store.toast('info', 'History is kept for servers', 'Commands you run in a server terminal show up here.');
      return;
    }
    historyOpen = { query: typedDirty ? '' : typed.trim() };
  }

  function closeHistory() {
    historyOpen = null;
    refocus();
  }

  async function pickHistory(command: string) {
    const replace = !typedDirty && typed.length > 0;
    historyOpen = null;
    refocus();
    if (!sid || !term || exited) return;
    if (replace) {
      // what was typed was the search: the pick takes its place (Ctrl+U clears the line)
      send('\x15');
      typed = '';
      await new Promise((r) => setTimeout(r, 30));
    }
    if (!(onpaste && onpaste(command))) pasteDirect(command);
    markDirty();
  }

  // ------------------------------------------------------------ shell integration (OSC 133)

  function osc133(data: string): boolean {
    integration = true;
    const [kind, code] = data.split(';');
    switch (kind) {
      case 'A':
        atPrompt = true;
        resetInput();
        break;
      case 'B':
        atPrompt = true;
        typed = '';
        typedDirty = false;
        beginInput();
        break;
      case 'C':
        atPrompt = false;
        cmdStartedAt = Date.now();
        break;
      case 'D':
        finished(code !== undefined && code !== '' && Number.isFinite(Number(code)) ? Number(code) : null);
        break;
    }
    return true;
  }

  function finished(code: number | null) {
    const started = cmdStartedAt ?? enterAt;
    cmdStartedAt = null;
    enterAt = null;
    if (!started) return;
    const secs = (Date.now() - started) / 1000;
    if (secs < 10 || !settings?.notifications.commandDone) return;
    if (!store.unlocked) return; // it would show the command over the lock screen
    const shown = !!host?.offsetWidth && store.activeTabId === app.id;
    if (shown && document.hasFocus()) return;
    const failed = code !== null && code !== 0;
    const title = `Command finished on ${hostLabel}`;
    const took = fmtDuration(secs);
    const cmd = lastCommand.length > 80 ? lastCommand.slice(0, 79) + '…' : lastCommand;
    const tabId = app.id;
    store.toast(failed ? 'warning' : 'success', title, [cmd, failed ? `exit code ${code}` : '', took].filter(Boolean).join(' · '), {
      label: 'Show',
      run: () => {
        store.activate(tabId);
        refocus();
      },
    });
    if (!document.hasFocus()) notify(title, failed ? `Exit code ${code} · took ${took}` : `Took ${took}`).catch(() => {});
  }

  // ------------------------------------------------------------ session

  function afterWrite() {
    if (cwdTimer) clearTimeout(cwdTimer);
    cwdTimer = setTimeout(() => {
      scanPrompt();
      highlight();
    }, 120);
  }

  async function start() {
    error = null;
    connecting = true;
    tab.exited = false;
    const t = term!;
    const onData = (d: Uint8Array) => t.write(d, afterWrite);
    const cols = t.cols;
    const rows = t.rows;
    try {
      let id: string;
      if (tab.kind === 'local') {
        id = await api.terminalOpenLocal({ cols, rows, cwd: tab.path, command: tab.command, shell: tab.shell }, onData);
        tab.command = null; // only once
      } else {
        id = await api.terminalOpen(tab.hostId!, cols, rows, onData);
        api.sftpHome(tab.hostId!).then((h) => (home = h)).catch(() => {});
      }
      if (disposed) {
        api.terminalClose(id).catch(() => {});
        return;
      }
      sid = id;
      tab.sessionId = id;
      store.termInsert[id] = (text: string) => api.terminalWrite(id, text).catch(() => {});
      // the window may have changed size while the session was opening
      if (t.cols !== cols || t.rows !== rows) api.terminalResize(id, t.cols, t.rows).catch(() => {});
    } catch (e) {
      error = errorMessage(e);
    } finally {
      connecting = false;
    }
  }

  export function reconnect() {
    if (sid) {
      delete store.termInsert[sid];
      delete store.terminalLogs[sid];
      api.terminalClose(sid).catch(() => {});
    }
    sid = null;
    term?.reset();
    scanMark?.dispose();
    scanMark = null;
    resetInput();
    integration = false;
    atPrompt = true;
    cmdStartedAt = null;
    enterAt = null;
    osc7Seen = false;
    start();
  }

  // ------------------------------------------------------------ keyboard

  function onKey(e: KeyboardEvent): boolean {
    if (asking) return false; // a dialog is up: nothing reaches the shell
    if (e.type !== 'keydown') return true;
    const plain = !e.ctrlKey && !e.altKey && !e.metaKey && !e.shiftKey;
    if (exited && !connecting && !error && e.key === 'Enter' && plain) {
      e.preventDefault();
      reconnect();
      return false;
    }
    // Ctrl+1…9 switch tabs: let them reach the window
    if (e.ctrlKey && !e.shiftKey && !e.altKey && !e.metaKey && /^[1-9]$/.test(e.key)) return false;
    const action = actionFor(e, settings);
    if (!action) return true;
    // the terminal's own actions follow whatever the user bound them to; app actions only
    // take combos a shell never sees (plain Ctrl+K, Ctrl+N, Alt+B… go to the shell)
    if (!TERMINAL_ACTIONS.has(action) && !terminalTakes(binding(settings, action))) return true;
    const own = () => {
      e.preventDefault();
      e.stopPropagation();
      return false;
    };
    switch (action) {
      case 'copy': {
        const s = term?.getSelection();
        if (s) copyText(s).catch(() => {});
        return own();
      }
      case 'paste':
        readClipboard();
        return own();
      case 'findInTerminal':
        openSearch();
        return own();
      case 'historySearch':
        openHistory();
        return own();
      case 'zoomIn':
        if (fontSize < 32) zoom++;
        return own();
      case 'zoomOut':
        if (fontSize > 8) zoom--;
        return own();
      case 'zoomReset':
        zoom = 0;
        return own();
    }
    // an app shortcut (palette, tabs, files beside…): the window handles it
    return false;
  }

  function openSearch() {
    searchOpen = true;
    setTimeout(() => {
      searchInput?.focus();
      searchInput?.select();
    }, 0);
  }

  function closeSearch() {
    searchOpen = false;
    search?.clearDecorations();
    term?.focus();
  }

  function doSearch(forward = true) {
    if (!search || !searchText) return;
    const opts = { regex: searchRegex, caseSensitive: searchCase, decorations: { matchOverviewRuler: '#e3b341', activeMatchColorOverviewRuler: '#C41E3A', matchBackground: '#e3b34155', activeMatchBackground: '#C41E3A99' } };
    if (forward) search.findNext(searchText, opts);
    else search.findPrevious(searchText, opts);
  }

  // ------------------------------------------------------------ context menu, output, logging

  function fileStem(): string {
    const who = (tab.kind === 'local' ? 'local' : (store.hostById(tab.hostId)?.label ?? 'terminal')).replace(/[^\w.-]+/g, '-');
    const d = new Date();
    const p = (n: number) => String(n).padStart(2, '0');
    return `${who}-${d.getFullYear()}-${p(d.getMonth() + 1)}-${p(d.getDate())}-${p(d.getHours())}${p(d.getMinutes())}`;
  }

  /** The scrollback and screen as plain text (wrapped rows joined back into lines). */
  function bufferText(): string {
    if (!term) return '';
    const b = term.buffer.normal;
    const lines: string[] = [];
    for (let y = 0; y < b.length; y++) {
      const line = b.getLine(y);
      if (!line) continue;
      const wrapsOn = !!b.getLine(y + 1)?.isWrapped;
      const s = line.translateToString(!wrapsOn);
      if (line.isWrapped && lines.length) lines[lines.length - 1] += s;
      else lines.push(s);
    }
    while (lines.length && !lines[lines.length - 1].trim()) lines.pop();
    return lines.join('\n') + '\n';
  }

  async function saveOutput() {
    const text = bufferText();
    const name = `${fileStem()}.txt`;
    if (!isTauri) {
      const url = URL.createObjectURL(new Blob([text], { type: 'text/plain' }));
      const a = document.createElement('a');
      a.href = url;
      a.download = name;
      a.click();
      setTimeout(() => URL.revokeObjectURL(url), 2000);
      refocus();
      return;
    }
    const path = await pickFile({ save: true, title: 'Save terminal output', defaultPath: name, filters: [{ name: 'Text', extensions: ['txt', 'log'] }] });
    refocus();
    if (!path) return;
    try {
      await api.localWriteText(path, text);
      store.toast('success', 'Output saved', path, { label: 'Show', run: () => revealPath(path).catch((e) => store.error('Could not open the folder', e)) });
    } catch (e) {
      store.error('Could not save the output', e);
    }
  }

  async function startLogging() {
    const id = sid;
    if (!id) return;
    const path = await pickFile({ save: true, title: 'Log this terminal to a file', defaultPath: `${fileStem()}.log`, filters: [{ name: 'Log', extensions: ['log', 'txt'] }] });
    refocus();
    if (!path || sid !== id) return;
    try {
      await api.terminalLogStart(id, path, true);
      store.terminalLogs[id] = path;
      store.toast('success', 'Logging this terminal', `New output goes to ${path}, without colors.`);
    } catch (e) {
      store.error('Could not start logging', e);
    }
  }

  async function stopLogging() {
    const id = sid;
    if (!id) return;
    const path = store.terminalLogs[id];
    try {
      await api.terminalLogStop(id);
      delete store.terminalLogs[id];
      store.toast('info', 'Logging stopped', path, isTauri && path ? { label: 'Show', run: () => revealPath(path).catch((e) => store.error('Could not open the folder', e)) } : undefined);
    } catch (e) {
      store.error('Could not stop logging', e);
    }
    refocus();
  }

  function contextMenu(e: MouseEvent) {
    if (!term) return;
    // a program that reads the mouse (vim, tmux…) gets the right button; Shift+right-click opens the menu
    if (term.modes.mouseTrackingMode !== 'none' && !e.shiftKey) {
      e.preventDefault();
      return;
    }
    const sel = term.getSelection();
    const k = (id: string) => pretty(binding(settings, id));
    const live = !!sid && !exited;
    const items: MenuItem[] = [];
    if (sel) items.push({ label: 'Copy', icon: 'copy', kbd: k('copy'), run: () => { copyText(sel).catch(() => {}); refocus(); } });
    items.push(
      { label: 'Paste', icon: 'import', kbd: k('paste'), disabled: !live, run: () => { refocus(); readClipboard(); } },
      { label: 'Select all', icon: 'layers', run: () => { term?.selectAll(); refocus(); } },
      { label: 'Clear', icon: 'trash', run: () => { term?.clear(); refocus(); } },
      { separator: true },
      { label: 'Find…', icon: 'search', kbd: k('findInTerminal'), run: openSearch },
    );
    if (remote) items.push({ label: 'Search history…', icon: 'history', kbd: k('historySearch'), disabled: !live, run: openHistory });
    if (splittable || remote) items.push({ separator: true });
    if (splittable) {
      const id = app.id;
      const split = !!app.split;
      const files = !!app.companion;
      items.push(
        { label: split ? 'Close split' : 'Split', icon: 'split', kbd: k('splitTerminal'), run: () => store.updateTab(id, { split: !split }) },
        { label: files ? 'Hide files' : 'Files beside', icon: 'folder', kbd: k('toggleFiles'), run: () => { store.updateTab(id, { companion: !files }); if (files) refocus(); } },
      );
    }
    if (remote && tab.hostId) {
      const h = tab.hostId;
      items.push({ label: 'Open SFTP here', icon: 'external', kbd: k('openSftp'), run: () => store.openSftp(h, lastCwd || tab.cwd || null) });
    }
    items.push(
      { separator: true },
      { label: 'Save output…', icon: 'download', run: saveOutput },
      logPath
        ? { label: 'Stop logging', icon: 'pause', run: stopLogging }
        : { label: 'Start logging…', icon: 'file', disabled: !live, run: startLogging },
    );
    store.openMenu(e, items);
  }

  // ------------------------------------------------------------ mount

  onMount(() => {
    term = new Terminal({
      allowProposedApi: true,
      fontFamily: settings?.terminal.fontFamily,
      fontSize: untrack(() => fontSize),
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
    term.parser.registerOscHandler(133, osc133);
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
                  if (splittable) store.updateTab(app.id, { companion: true });
                  setCwd(p.endsWith('/') ? p : p.replace(/\/[^/]*$/, '') || '/');
                }
              },
            });
          }
        }
        cb(links);
      },
    });
    term.onData((d) => {
      if (!sid || exited || asking) return;
      track(d);
      send(d);
    });
    term.onBinary((d) => send(d));
    term.onResize(({ cols, rows }) => {
      if (sid) api.terminalResize(sid, cols, rows).catch(() => {});
    });
    term.onBell(() => {
      const mode = settings?.terminal.bell ?? 'visual';
      if (mode === 'none') return;
      if (mode === 'sound') {
        beep();
        return;
      }
      bell = true;
      setTimeout(() => (bell = false), 180);
    });
    term.onTitleChange((t) => {
      if (t && tab.kind === 'local' && !owner) tab.title = t.slice(0, 40);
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
      resizeTimer = setTimeout(refit, 60);
    });
    ro.observe(host);
    if (isTauri) {
      import('@tauri-apps/api/webview')
        .then(async ({ getCurrentWebview }) => {
          const u = await getCurrentWebview().onDragDropEvent((ev) => onOsDrag(ev.payload));
          if (disposed) u();
          else unlistenDrop = u;
        })
        .catch(() => {});
    }
    start();
    ready = true;
  });

  onDestroy(() => {
    disposed = true;
    ro?.disconnect();
    unlistenDrop?.();
    if (resizeTimer) clearTimeout(resizeTimer);
    if (cwdTimer) clearTimeout(cwdTimer);
    host?.removeEventListener('paste', handlePasteEvent, true);
    if (sid) {
      delete store.termInsert[sid];
      delete store.terminalLogs[sid];
      api.terminalClose(sid).catch(() => {});
    }
    term?.dispose();
  });
</script>

<div class="wrap" class:bell class:dropping={!!dropHint}>
  <div class="term-host" bind:this={host} role="presentation" ondragover={(e) => e.preventDefault()} ondrop={onDrop} oncontextmenu={contextMenu}></div>

  {#if logPath}
    <button class="rec" title="Logging to {logPath}. Click to stop." onclick={stopLogging} in:dropIn out:fadeOut>
      <span class="recdot"></span>REC
    </button>
  {/if}

  {#if searchOpen}
    <div class="searchbar" in:dropIn out:liftOut>
      <Icon name="search" size={14} />
      <input class="input" bind:this={searchInput} bind:value={searchText} placeholder="Find" aria-label="Find in terminal" onkeydown={(e) => {
        if (e.key === 'Enter') doSearch(!e.shiftKey);
        if (e.key === 'Escape') {
          e.stopPropagation();
          closeSearch();
        }
      }} oninput={() => doSearch(true)} />
      <button class="iconbtn" class:on={searchCase} title="Match case" onclick={() => (searchCase = !searchCase)}>Aa</button>
      <button class="iconbtn" class:on={searchRegex} title="Regular expression" onclick={() => (searchRegex = !searchRegex)}>.*</button>
      <button class="iconbtn" title="Previous" onclick={() => doSearch(false)}><Icon name="up" size={14} /></button>
      <button class="iconbtn" title="Next" onclick={() => doSearch(true)}><Icon name="down" size={14} /></button>
      <button class="iconbtn" title="Close" onclick={closeSearch}><Icon name="x" size={14} /></button>
    </div>
  {/if}

  {#if historyOpen && tab.hostId}
    <TerminalHistory hostId={tab.hostId} query={historyOpen.query} onpick={pickHistory} onclose={closeHistory} />
  {/if}

  {#if dropHint}
    <div class="drophint" in:dropIn out:fadeOut><Icon name={remote ? 'upload' : 'paperclip'} size={14} />{dropHint}</div>
  {/if}

  {#if connecting && !error}
    <div class="state"><span class="spinner"></span>{tab.kind === 'local' ? 'Starting shell…' : `Connecting to ${hostLabel}…`}
      {#if store.authPending.length}<span class="mut">· answer the prompt window</span>{/if}
    </div>
  {/if}
  {#if termState === 'reconnecting' && !exited}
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
    <div class="exitbar" in:dropIn={{ y: 8 }}>
      <Icon name="info" size={14} />
      <span>Session ended</span>
      <span class="mut hint">Press <span class="kbd">Enter</span> to {tab.kind === 'local' ? 'restart' : 'reconnect'}</span>
      <span class="grow"></span>
      <button class="btn sm pri" onclick={reconnect}><Icon name="refresh" size={13} />{tab.kind === 'local' ? 'Restart' : 'Reconnect'}</button>
      <button class="btn sm ghost" onclick={() => (onclosepane ? onclosepane() : store.requestClose([app.id]))}>{onclosepane ? 'Close pane' : 'Close tab'}</button>
    </div>
  {/if}
</div>

{#if pasteAsk}
  {@const p = pasteAsk}
  <Modal title="Paste {p.lines} lines{production ? ' into a production host' : ''}?" icon="alert" width={560} onclose={cancelPaste}>
    <p class="mut">Each line may run as a command. Check what you are pasting:</p>
    <pre class="preview selectable">{p.text.slice(0, 4000)}</pre>
    {#if p.text.length > 4000}<p class="mut">… and {(p.text.length - 4000).toLocaleString()} more characters.</p>{/if}
    {#snippet footer()}
      <span class="grow"></span>
      <button class="btn" onclick={cancelPaste} use:focusWhen={production}>Cancel</button>
      <button class="btn pri" onclick={() => pasteNow(p.text)}>Paste</button>
    {/snippet}
  </Modal>
{/if}

{#if linkAsk}
  {@const url = linkAsk}
  <Modal title="Open this link?" icon="external" width={520} onclose={() => { linkAsk = null; refocus(); }}>
    <p>The program in the terminal points to:</p>
    <code class="url selectable">{url}</code>
    {#snippet footer()}
      <span class="grow"></span>
      <button class="btn" onclick={() => { linkAsk = null; refocus(); }}>Cancel</button>
      <button class="btn pri" onclick={() => { openUrl(url).catch((e) => store.error('Could not open', e)); linkAsk = null; refocus(); }}>Open in browser</button>
    {/snippet}
  </Modal>
{/if}

{#if clipAsk !== null}
  {@const text = clipAsk}
  <Modal title="Copy to your clipboard?" icon="copy" width={520} onclose={() => { clipAsk = null; refocus(); }}>
    <p>A program on {hostLabel} wants to put {text.length.toLocaleString()} characters on your clipboard.</p>
    <pre class="preview selectable">{text.slice(0, 1000)}</pre>
    {#snippet footer()}
      <span class="grow"></span>
      <button class="btn" onclick={() => { clipAsk = null; refocus(); }}>Don't copy</button>
      <button class="btn pri" onclick={() => { copyText(text).catch(() => {}); clipAsk = null; refocus(); }}>Copy</button>
    {/snippet}
  </Modal>
{/if}

<style>
  .wrap { position: absolute; inset: 0; background: var(--tbg); }
  .wrap.bell { box-shadow: inset 0 0 0 2px var(--accent); }
  .wrap.dropping::after { content: ''; position: absolute; inset: 4px; border: 2px dashed color-mix(in srgb, var(--accent) 70%, transparent); border-radius: 8px; background: color-mix(in srgb, var(--accent) 5%, transparent); pointer-events: none; z-index: 6; }
  .searchbar { position: absolute; top: 8px; right: 14px; z-index: 5; display: flex; align-items: center; gap: 4px; padding: 5px 6px 5px 10px; border-radius: 9px; background: var(--card); border: 1px solid var(--line); box-shadow: var(--elev-2), var(--edge); color: var(--muted); }
  .searchbar .input { width: 200px; height: 26px; }
  .searchbar .iconbtn { font: 600 11px var(--mono); }
  .rec { position: absolute; top: 8px; left: 10px; z-index: 5; display: inline-flex; align-items: center; gap: 6px; height: 22px; padding: 0 9px 0 8px; border-radius: 999px; border: 1px solid color-mix(in srgb, var(--danger) 45%, transparent); background: color-mix(in srgb, var(--card) 88%, transparent); color: var(--danger); font: 700 10px/1 var(--ui); letter-spacing: 0.1em; cursor: pointer; opacity: 0.85; transition: opacity var(--t-fast) var(--ease-out), background-color var(--t-fast) var(--ease-out); }
  .rec:hover { opacity: 1; background: var(--card); }
  .recdot { width: 7px; height: 7px; border-radius: 50%; background: var(--danger); animation: wm-rec 1.6s var(--ease-in-out) infinite; }
  @keyframes wm-rec { 50% { opacity: 0.35; } }
  :global([data-motion='reduced']) .recdot { animation: none; }
  .drophint { position: absolute; left: 50%; bottom: 18px; translate: -50% 0; z-index: 7; display: flex; align-items: center; gap: 8px; padding: 7px 14px; border-radius: 999px; background: var(--card); border: 1px solid color-mix(in srgb, var(--accent) 50%, var(--line)); box-shadow: var(--elev-2); font-size: 12.5px; color: var(--fg); pointer-events: none; white-space: nowrap; max-width: calc(100% - 40px); overflow: hidden; text-overflow: ellipsis; }
  .drophint :global(svg) { color: var(--accent); flex: none; }
  .state { position: absolute; left: 14px; bottom: 12px; display: flex; align-items: center; gap: 8px; padding: 6px 12px; border-radius: 999px; background: var(--card); border: 1px solid var(--line); font-size: 12px; z-index: 4; }
  .warnstate { border-color: color-mix(in srgb, var(--warn) 50%, transparent); }
  .cover { position: absolute; inset: 0; display: grid; place-items: center; background: color-mix(in srgb, var(--tbg) 80%, transparent); z-index: 6; }
  .errcard { width: min(520px, 90%); }
  .errcard p { font-size: 12.5px; word-break: break-word; }
  .exitbar { position: absolute; left: 0; right: 0; bottom: 0; display: flex; align-items: center; gap: 8px; padding: 8px 14px; background: var(--card); border-top: 1px solid var(--line); font-size: 12.5px; z-index: 5; box-shadow: var(--elev-2); }
  .exitbar :global(svg) { color: var(--muted); flex: none; }
  .exitbar .hint { font-size: 12px; white-space: nowrap; }
  .exitbar .kbd { margin: 0 2px; }
  .preview { max-height: 240px; overflow: auto; font: 12px/1.5 var(--mono); background: var(--inp); border: 1px solid var(--line); border-radius: 7px; padding: 8px 10px; white-space: pre-wrap; word-break: break-all; }
  .url { font: 12px var(--mono); word-break: break-all; padding: 8px 10px; background: var(--inp); border: 1px solid var(--line); border-radius: 7px; display: block; }
</style>
