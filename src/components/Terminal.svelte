<script lang="ts" module>
  import { UNSAFE, shownName } from '../sections/parts/SftpFiles';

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

  /** Every kind of line break: a bare CR is an Enter just like LF. */
  const LINE_BREAKS = /\r\n|\r|\n/g;
  /** C0/C1 controls and DEL. A file name with one (a line break above all) is never typed. */
  const CONTROL = /[\u0000-\u001f\u007f-\u009f]/;

  /** Lines in a paste; a break at the very end doesn't start another one. */
  function countLines(text: string): number {
    const parts = text.split(LINE_BREAKS);
    return parts.length - (parts.length > 1 && parts[parts.length - 1] === '' ? 1 : 0);
  }

  /** A paste as its confirmation shows it: each line break as ⏎ (a CR runs a command as
   *  much as an LF does), and the characters that hide or reorder text (the shared list,
   *  UNSAFE) escaped; tabs stay. */
  function pastePreview(text: string): string {
    return text
      .split(LINE_BREAKS)
      .map((line) => line.replace(UNSAFE, (c) => (c === '\t' ? c : shownName(c))))
      .join('⏎\n');
  }

  /** Settings can come from another device: only a shape xterm knows reaches it. */
  function cursorStyle(s: string | undefined): 'block' | 'bar' | 'underline' {
    return s === 'bar' || s === 'underline' ? s : 'block';
  }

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
  import { LOCAL_HOSTNAME, store, fmtDuration, type MenuItem, type Tab } from '../lib/state.svelte';
  import { actionFor, binding, pretty, terminalTakes } from '../lib/keys';
  import type { Host } from '../lib/types';

  const TERMINAL_ACTIONS = new Set(['copy', 'paste', 'findInTerminal', 'zoomIn', 'zoomOut', 'zoomReset', 'historySearch']);
  import { anyModalOpen } from '../lib/modalStack';
  import Icon from './Icon.svelte';
  import Modal from './Modal.svelte';
  import TerminalHistory from './TerminalHistory.svelte';
  import { dropIn, fadeOut, liftOut } from '../lib/motion';
  import { WM_MIME, baseName, drag, joinPath, parsePayload, shellQuote } from '../sections/parts/SftpFiles';
  import { safeColor } from '../sections/parts/HostsUtil';
  import { termColors } from '../lib/termThemes';
  import { t } from '../lib/i18n.svelte';
  import Trans from './Trans.svelte';

  let {
    tab,
    active = true,
    oninput = null,
    onpaste = null,
    oncwd = null,
    production = false,
    owner = null,
    onclosepane = null,
    bracketedTargets = null,
  }: {
    tab: Tab;
    active?: boolean;
    /** Return true to take over the input (broadcast). Only what the user typed comes
     *  here: the terminal's own replies (cursor reports, mouse, focus) stay in this pane. */
    oninput?: ((data: string) => boolean) | null;
    /** Return true to take over a paste (broadcast pastes into every pane). */
    onpaste?: ((text: string) => boolean) | null;
    /** Broadcast: whether every pane a paste from here reaches has bracketed paste on. */
    bracketedTargets?: (() => boolean) | null;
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
  let earlyReplies: string[] = [];
  let zoom = $state(0);
  let searchOpen = $state(false);
  let searchText = $state('');
  let searchRegex = $state(false);
  let searchCase = $state(false);
  let searchInput: HTMLInputElement | undefined = $state();
  let bell = $state(false);
  /** `raw`: the shell has no bracketed paste, so each line runs as it arrives. */
  let pasteAsk = $state<{ text: string; lines: number; raw: boolean } | null>(null);
  let linkAsk = $state<{ href: string; host: string; userinfo: boolean } | null>(null);
  let clipAsk = $state<string | null>(null);
  /** The clipboard dialog's Copy button waits a moment, so a click meant for something
   *  else can't land on it as it appears. */
  let clipArmed = $state(false);
  let clipArmTimer: ReturnType<typeof setTimeout> | null = null;
  /** OSC 52 requests of this session: recent ones (rate limit) and how many were refused. */
  let clipTimes: number[] = [];
  let clipRefusals = 0;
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
  /** Highlighted lines (one marker each, holding that line's decorations), oldest first. */
  let hlLines: { marker: IMarker; n: number }[] = [];
  let hlCount = 0;
  /** What the key just pressed sends: the next data event with exactly this is typing. */
  let keyData: string | null = null;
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
  const hostLabel = $derived(store.hostById(tab.hostId)?.label ?? (tab.kind === 'local' ? t('terminal.thisComputer') : t('terminal.theServer')));
  /** The hosts this terminal's connection goes through: its own and its jump hosts (its
   *  own chain, or else the nearest folder's, as the core resolves it), jumps of jumps too. */
  const route = $derived.by(() => {
    const out: Host[] = [];
    const visit = (id: string | null | undefined, depth: number) => {
      const h = store.hostById(id);
      if (!h || depth > 8 || out.includes(h)) return;
      out.push(h);
      let chain = h.jumpChain;
      for (let f = h.folderId, i = 0; !chain.length && f && i < 32; i++) {
        const folder = store.library.folders.find((x) => x.id === f);
        if (!folder) break;
        if (folder.defaults.jumpChain) {
          chain = folder.defaults.jumpChain;
          break;
        }
        f = folder.parentId;
      }
      for (const j of chain) visit(j, depth + 1);
    };
    if (remote) visit(tab.hostId, 0);
    return out;
  });
  /** A host-key or login question for this connection is waiting in the prompt window. */
  const promptWaiting = $derived(
    store.securePending.some((p) =>
      p.hostId ? route.some((h) => h.id === p.hostId) : !!p.target && (p.kind === 'hostKey' || p.kind === 'auth') && route.some((h) => `${h.address}:${h.port}` === p.target),
    ),
  );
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

  /** The host's own theme, else the one from Settings → Terminal. */
  const themeId = $derived(store.hostById(tab.hostId)?.termTheme || settings?.terminal.theme || 'watermelon');

  function theme() {
    const light = document.documentElement.classList.contains('light');
    return termColors(themeId, { light, accent: cssVar('--accent', '#C41E3A'), tbg: light ? undefined : cssVar('--tbg', '#111215') });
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
    term.options.cursorStyle = cursorStyle(t.cursorStyle);
    term.options.cursorBlink = t.cursorBlink;
    term.options.scrollback = t.scrollback;
    untrack(refit);
  });

  // colors follow the theme picked, the accent, dark/light and the OS theme
  const termBg = $derived.by(() => {
    void store.themeVersion;
    void settings?.accent;
    void settings?.appearance;
    return theme().background;
  });
  $effect(() => {
    void termBg;
    void themeId;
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

  /** `user`: typed by the user (it may be broadcast and keeps auto-lock away). The
   *  terminal's own replies to the program (cursor and device reports, mouse, focus) are
   *  not, and only go to this pane's session. */
  function send(data: string, user = true) {
    if (!sid || exited || asking) return;
    if (user && oninput && oninput(data)) return;
    api.terminalWrite(sid, data, user).catch(() => {});
  }

  // ------------------------------------------------------------ paste

  /** Whether the paste lands in shells that take it as one block (bracketed paste). */
  function pasteBracketed(): boolean {
    return bracketedTargets ? bracketedTargets() : !!term?.modes.bracketedPasteMode;
  }

  export function bracketed(): boolean {
    return !!term?.modes.bracketedPasteMode;
  }

  async function doPaste(text: string) {
    if (!sid || !term || exited) return;
    if (/[\r\n]/.test(text)) {
      // Without bracketed paste every line break is an Enter and runs at once, so that is
      // always confirmed, whatever the setting says.
      const raw = !pasteBracketed();
      const policy = settings?.security.pasteWarning ?? 'always';
      if (raw || policy === 'always' || production) {
        term.blur();
        pasteAsk = { text, lines: countLines(text), raw };
        return;
      }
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
    await api.terminalPaste(sid, text, term.modes.bracketedPasteMode).catch((e) => store.error(t('terminal.paste.failed'), e));
    refocus();
  }

  /** Pastes into this terminal only (sanitized, bracketed when the shell asks for it),
   *  without asking: for text the app put together. Returns whether it was sent. */
  /** `submit` presses Enter once the text is in (after it, never racing it). */
  export function pasteDirect(text: string, submit = false): boolean {
    if (!sid || !term || exited) return false;
    const id = sid;
    markDirty();
    api
      .terminalPaste(id, text, term.modes.bracketedPasteMode)
      .then(() => (submit && sid === id ? api.terminalWrite(id, '\r', true) : undefined))
      .catch((e) => store.error(t('terminal.paste.failed'), e));
    return true;
  }

  /** Types paths at the prompt as quoted words, never run. A name with a control character
   *  is refused instead: after a line break, the rest of the name would run as a command. */
  function typePaths(paths: string[]): boolean {
    if (paths.some((p) => CONTROL.test(p))) {
      store.toast('warning', t('terminal.paste.pathRefused'), t('terminal.paste.pathRefusedBody'));
      return false;
    }
    return pasteDirect(paths.map(shellQuote).join(' ') + ' ');
  }

  function cancelPaste() {
    pasteAsk = null;
    refocus();
  }

  function readClipboard() {
    api
      .clipboardReadText()
      .then((t) => {
        if (t) doPaste(t);
      })
      .catch((e) => store.error(t('terminal.paste.clipboardFailed'), e));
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
      if (typePaths([path])) store.toast('success', t('terminal.paste.imageAttached'), path);
    } catch (e) {
      store.error(t('terminal.paste.imageFailed'), e);
    }
  }

  // ------------------------------------------------------------ drops

  /** Files dragged from a file pane: their exact paths (from the pane's own drag data, not
   *  the newline-joined text, which a name with a line break would split), each typed as
   *  one quoted word, never run. Any other text dragged in is a paste, with its checks. */
  async function onDrop(e: DragEvent) {
    e.preventDefault();
    const dt = e.dataTransfer;
    if (!dt) return;
    const img = Array.from(dt.files ?? []).find((f) => f.type.startsWith('image/'));
    if (img && tab.kind === 'local') {
      await attachImage(img);
      return;
    }
    if (!sid || exited) return;
    const files = dt.getData(WM_MIME);
    if (files) {
      const data = parsePayload(files);
      if (data && typePaths(data.paths)) refocus();
      return;
    }
    const text = dt.getData('text/plain');
    if (text) await doPaste(text);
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
    dropHint = !inside ? null : remote ? (dir ? t('terminal.drop.upload', { dir: shownName(dir) }) : t('terminal.drop.uploadHome')) : t('terminal.drop.type');
  }

  async function dropFiles(paths: string[]) {
    if (!sid) return;
    if (!remote || !tab.hostId) {
      if (typePaths(paths)) refocus();
      return;
    }
    const h = tab.hostId;
    let dir = dropTarget();
    if (!dir) {
      try {
        dir = home = await api.sftpHome(h);
      } catch (e) {
        store.error(t('terminal.drop.homeFailed'), e);
        return;
      }
    }
    try {
      await api.transferStart({ hostId: h, direction: 'upload', sources: paths, destDir: dir });
      const typed = typePaths(paths.map((p) => joinPath(dir, baseName(p))));
      const title = paths.length === 1 ? t('terminal.drop.uploading', { name: shownName(baseName(paths[0])) }) : t('terminal.drop.uploadingMany', { count: paths.length });
      const to = { host: hostLabel, dir: shownName(dir) };
      const body = typed ? t('terminal.drop.uploadBodyTyped', { ...to, count: paths.length }) : t('terminal.drop.uploadBody', to);
      store.toast('info', title, body, {
        label: t('terminal.drop.transfers'),
        run: () => store.openSection('transfers'),
      });
    } catch (e) {
      store.error(t('terminal.drop.uploadFailed'), e);
    }
    refocus();
  }

  // ------------------------------------------------------------ links, clipboard, folders

  function openLink(uri: string) {
    let url: URL;
    try {
      url = new URL(uri);
    } catch {
      store.toast('warning', t('terminal.link.blocked'), t('terminal.link.invalid'));
      return;
    }
    if (url.protocol !== 'http:' && url.protocol !== 'https:') {
      store.toast('warning', t('terminal.link.blocked'), t('terminal.link.onlyHttp'));
      return;
    }
    // "https://your-bank.example@evil.example/" goes to evil.example: such a link always
    // asks, and says where it really goes.
    const userinfo = !!(url.username || url.password);
    if (!userinfo && settings?.security.linkOpen === 'allow') openUrl(url.href).catch((e) => store.error(t('terminal.link.openFailed'), e));
    else {
      term?.blur();
      // `hostname` is ASCII (punycode), so look-alike letters from other scripts show up
      linkAsk = { href: url.href, host: url.hostname, userinfo };
    }
  }

  /** At most this many clipboard writes per pane in CLIP_WINDOW ms; more are dropped. */
  const CLIP_BURST = 5;
  const CLIP_WINDOW = 10_000;
  /** After this many refusals, the session's requests are refused without asking. */
  const CLIP_REFUSALS = 3;

  function osc52(data: string): boolean {
    const idx = data.indexOf(';');
    const payload = idx >= 0 ? data.slice(idx + 1) : data;
    // Reads ("?") are always refused: a server must never see your clipboard.
    if (payload === '?' || !payload) return true;
    const policy = settings?.security.osc52Write ?? 'ask';
    if (policy === 'deny' || clipRefusals >= CLIP_REFUSALS) return true;
    // Never while a dialog is up: a program could swap the text under the user's click,
    // or keep the dialog coming back.
    if (asking || historyOpen || anyModalOpen() || store.askDialog) return true;
    const now = Date.now();
    clipTimes = clipTimes.filter((t) => now - t < CLIP_WINDOW);
    if (clipTimes.length >= CLIP_BURST) return true;
    clipTimes.push(now);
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
      clipArmed = false;
      if (clipArmTimer) clearTimeout(clipArmTimer);
      clipArmTimer = setTimeout(() => (clipArmed = true), 500);
    }
    return true;
  }

  function refuseClip() {
    clipAsk = null;
    if (++clipRefusals === CLIP_REFUSALS) {
      store.toast('info', t('terminal.osc52.refused'), t('terminal.osc52.refusedBody', { host: hostLabel }));
    }
    refocus();
  }

  /** A local shell reports this computer (or no host at all); a remote one, its server. */
  function isLocalHost(h: string): boolean {
    const name = h.toLowerCase();
    const me = LOCAL_HOSTNAME.toLowerCase();
    return !name || name === 'localhost' || (!!me && (name === me || name === me.split('.')[0]));
  }

  function osc7(data: string): boolean {
    // file://host/path, the path percent-encoded
    const m = /^file:\/\/([^/]*)(\/.*)$/.exec(data);
    if (!m) return true;
    // in a local tab, a report for another host is some program's output, not the shell's
    if (!remote && !isLocalHost(m[1])) return true;
    let p = m[2];
    try {
      p = decodeURIComponent(p);
    } catch {
      /* not encoded (older shells): taken as it is */
    }
    // no real folder name has these, and they would end up in titles and typed paths
    if (CONTROL.test(p)) return true;
    osc7Seen = true;
    setCwd(p);
    return true;
  }

  /** Paths printed in a line: absolute, `~/…`, and relative ones (`./x`, `src/main.rs:12`)
   *  once the shell's folder is known. `at` is the 0-based column, `path` absolute. */
  function pathsIn(line: string): { at: number; text: string; path: string }[] {
    const out: { at: number; text: string; path: string }[] = [];
    const cwd = lastCwd || tab.cwd || '';
    for (const m of line.matchAll(/(?:^|[\s'"(=[])((?:~|\.{1,2})?\/?[\w.@+-]*(?:\/[\w.@+-]*)*)/g)) {
      let text = m[1];
      // a bare word or a lone slash is not a path (a URL stops at its ":" and has none)
      if (!text.includes('/') || text === '/') continue;
      text = text.replace(/[.]+$/, '');
      let path: string;
      if (text.startsWith('/')) path = text;
      else if (text.startsWith('~/')) {
        if (!home) continue;
        path = joinPath(home, text.slice(2));
      } else {
        if (!cwd.startsWith('/')) continue;
        path = joinPath(cwd, text.replace(/^\.\//, ''));
      }
      path = normalize(path);
      out.push({ at: (m.index ?? 0) + m[0].length - m[1].length, text, path });
    }
    return out;
  }

  /** `/a/./b/../c` → `/a/c` (a trailing slash is kept: it marks a folder). */
  function normalize(p: string): string {
    const parts: string[] = [];
    for (const seg of p.split('/')) {
      if (!seg || seg === '.') continue;
      if (seg === '..') parts.pop();
      else parts.push(seg);
    }
    return '/' + parts.join('/') + (p.endsWith('/') && parts.length ? '/' : '');
  }

  /** The files beside the terminal go to `dir`; without a pane for that, a full SFTP tab. */
  function showInFiles(dir: string) {
    if (oncwd && splittable) {
      store.updateTab(app.id, { companion: true });
      oncwd(dir);
    } else if (tab.hostId) store.openSftp(tab.hostId, dir);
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
    const m = /[\w.-]+@([\w.-]+):([~/][^$#]*?)[$#] ?$/.exec(line) ?? /[\w.-]+@([\w.-]+) ([~/][^>]*?)> ?$/.exec(line);
    // in a local tab, only a prompt naming this computer (any program can print one)
    if (!m || (!remote && !isLocalHost(m[1]))) return;
    let p = m[2].trim();
    if (p.startsWith('~') && home) p = home + p.slice(1);
    if (p.startsWith('/')) setCwd(p);
  }

  /** Highlighted matches per line, and in all: past that the oldest lines lose theirs, so
   *  a flood of matching output can't pile up decorations. */
  const HL_PER_LINE = 16;
  const HL_MAX = 2000;

  // Highlight rules (ERROR, WARN…) as decorations on new lines, one marker per line. A
  // marker remembers where the last scan stopped, so it stays right when the scrollback
  // trims or the screen is cleared. Only the last 200 new lines are scanned, so a flood
  // costs no more than a screenful.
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
      let marker: IMarker | undefined;
      let n = 0;
      scan: for (const r of rules) {
        r.re.lastIndex = 0;
        for (const m of text.matchAll(r.re)) {
          if (!m[0]) continue;
          marker ??= term.registerMarker(y - end);
          if (!marker) break scan;
          term.registerDecoration({ marker, x: m.index ?? 0, width: m[0].length, foregroundColor: safeColor(r.color) ?? undefined, layer: 'top' });
          if (++n >= HL_PER_LINE) break scan;
        }
      }
      if (marker && n) {
        hlLines.push({ marker, n });
        hlCount += n;
      }
    }
    // lines trimmed from the scrollback took their markers (and decorations) with them
    if (hlCount > HL_MAX) {
      hlLines = hlLines.filter((l) => !l.marker.isDisposed);
      hlCount = hlLines.reduce((sum, l) => sum + l.n, 0);
      while (hlCount > HL_MAX && hlLines.length) {
        const old = hlLines.shift()!;
        hlCount -= old.n;
        old.marker.dispose(); // its decorations go with it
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
      store.toast('info', t('terminal.history.serversOnly'), t('terminal.history.serversOnlyBody'));
      return;
    }
    historyOpen = { query: typedDirty ? '' : typed.trim() };
  }

  function closeHistory() {
    historyOpen = null;
    refocus();
  }

  async function pickHistory(picked: string) {
    // a history entry is one line: a break in it (from a synced vault) must not run it
    const command = picked.replace(LINE_BREAKS, ' ');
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
    const [kind, code] = data.split(';');
    switch (kind) {
      // Only prompt marks turn integration on: with it, what is typed after a prompt is
      // kept as history without looking for a prompt on screen, and C (a command started)
      // stops that until the next prompt. A program printing a lone D must not.
      case 'A':
        integration = true;
        atPrompt = true;
        resetInput();
        setBusy(null);
        break;
      case 'B':
        integration = true;
        atPrompt = true;
        typed = '';
        typedDirty = false;
        beginInput();
        break;
      case 'C':
        atPrompt = false;
        cmdStartedAt = Date.now();
        setBusy(lastCommand || t('terminal.busy.command'));
        break;
      case 'D':
        finished(code !== undefined && code !== '' && Number.isFinite(Number(code)) ? Number(code) : null);
        setBusy(null);
        break;
    }
    return true;
  }

  /** What a full-screen program is marked busy as (in the language of that moment), kept
   *  to know the mark is this one when the program leaves. */
  let fullscreenBusy = '';

  /** Tells the store what runs here, so closing the tab asks first. */
  function setBusy(what: string | null) {
    if (!sid) return;
    if (what) store.busy[sid] = { tabId: app.id, what };
    else if (store.busy[sid]) delete store.busy[sid];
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
    const title = t('terminal.done.title', { host: hostLabel });
    const took = fmtDuration(secs);
    const cmd = lastCommand.length > 80 ? lastCommand.slice(0, 79) + '…' : lastCommand;
    const tabId = app.id;
    store.toast(failed ? 'warning' : 'success', title, [cmd, failed ? t('terminal.done.exitCode', { code: String(code) }) : '', took].filter(Boolean).join(' · '), {
      label: t('common.actions.show'),
      run: () => {
        store.activate(tabId);
        refocus();
      },
    });
    if (!document.hasFocus()) notify(title, failed ? t('terminal.done.failedBody', { code: String(code), took }) : t('terminal.done.body', { took })).catch(() => {});
  }

  // ------------------------------------------------------------ session

  function afterWrite() {
    if (cwdTimer) clearTimeout(cwdTimer);
    cwdTimer = setTimeout(() => {
      scanPrompt();
      highlight();
    }, 120);
  }

  /** A dot on the tab when output comes in behind another tab. */
  function markUnread() {
    const a = app;
    if (!a.unread && store.activeTabId !== a.id) a.unread = true;
  }

  async function start() {
    error = null;
    connecting = true;
    earlyReplies = [];
    tab.exited = false;
    // no session until the new one's id comes back: the end of the old one (closed by a
    // restart, or by the instance this one replaced) must not mark the new one as ended
    tab.sessionId = null;
    const t = term!;
    const onData = (d: Uint8Array) => {
      t.write(d, afterWrite);
      markUnread();
    };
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
      for (const d of earlyReplies.splice(0)) send(d, false);
      // through the paste path: sanitized, and bracketed when the program asks for it
      store.termInsert[id] = (text: string, submit?: boolean) => sid === id && pasteDirect(text, submit);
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
      delete store.busy[sid];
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
    // the new session reports its own folder; until then drops go to the start folder
    lastCwd = '';
    home = '';
    hlLines = [];
    hlCount = 0;
    clipTimes = [];
    clipRefusals = 0;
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
    // Shift+Enter in an AI coding agent: a new line in its prompt instead of sending it.
    // Ctrl+J (line feed) is the newline key for Claude Code, Codex, Gemini CLI and
    // OpenCode; Aider takes Alt+Enter. Plain shells keep Shift+Enter as Enter.
    if (e.key === 'Enter' && e.shiftKey && !e.ctrlKey && !e.altKey && !e.metaKey && sid) {
      const agent = store.agents.find((a) => a.sessionId === sid && a.state !== 'finished');
      if (agent) {
        e.preventDefault();
        send(agent.kind.toLowerCase() === 'aider' ? '\x1b\r' : '\n');
        return false;
      }
    }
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
    const path = await pickFile({ save: true, title: t('terminal.log.saveTitle'), defaultPath: name, filters: [{ name: t('terminal.log.filterText'), extensions: ['txt', 'log'] }] });
    refocus();
    if (!path) return;
    try {
      await api.localWriteText(path, text);
      store.toast('success', t('terminal.log.saved'), path, { label: t('common.actions.show'), run: () => revealPath(path).catch((e) => store.error(t('terminal.log.folderFailed'), e)) });
    } catch (e) {
      store.error(t('terminal.log.saveFailed'), e);
    }
  }

  async function startLogging() {
    const id = sid;
    if (!id) return;
    const path = await pickFile({ save: true, title: t('terminal.log.startTitle'), defaultPath: `${fileStem()}.log`, filters: [{ name: t('terminal.log.filterLog'), extensions: ['log', 'txt'] }] });
    refocus();
    if (!path || sid !== id) return;
    try {
      await api.terminalLogStart(id, path, true);
      store.terminalLogs[id] = path;
      store.toast('success', t('terminal.log.started'), t('terminal.log.startedBody', { path }));
    } catch (e) {
      store.error(t('terminal.log.startFailed'), e);
    }
  }

  async function stopLogging() {
    const id = sid;
    if (!id) return;
    const path = store.terminalLogs[id];
    try {
      await api.terminalLogStop(id);
      delete store.terminalLogs[id];
      store.toast('info', t('terminal.log.stopped'), path, isTauri && path ? { label: t('common.actions.show'), run: () => revealPath(path).catch((e) => store.error(t('terminal.log.folderFailed'), e)) } : undefined);
    } catch (e) {
      store.error(t('terminal.log.stopFailed'), e);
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
    if (sel) items.push({ label: t('common.actions.copy'), icon: 'copy', kbd: k('copy'), run: () => { copyText(sel).catch(() => {}); refocus(); } });
    items.push(
      { label: t('common.actions.paste'), icon: 'import', kbd: k('paste'), disabled: !live, run: () => { refocus(); readClipboard(); } },
      { label: t('common.actions.selectAll'), icon: 'layers', run: () => { term?.selectAll(); refocus(); } },
      { label: t('terminal.menu.clear'), icon: 'trash', run: () => { term?.clear(); refocus(); } },
      { separator: true },
      { label: t('terminal.menu.find'), icon: 'search', kbd: k('findInTerminal'), run: openSearch },
    );
    if (remote) items.push({ label: t('terminal.menu.searchHistory'), icon: 'history', kbd: k('historySearch'), disabled: !live, run: openHistory });
    if (splittable || remote) items.push({ separator: true });
    if (splittable) {
      const id = app.id;
      const split = !!app.split;
      const files = !!app.companion;
      items.push(
        { label: split ? t('terminal.menu.closeSplit') : t('terminal.menu.split'), icon: 'split', kbd: k('splitTerminal'), run: () => store.updateTab(id, { split: !split }) },
        { label: files ? t('terminal.menu.hideFiles') : t('terminal.menu.filesBeside'), icon: 'folder', kbd: k('toggleFiles'), run: () => { store.updateTab(id, { companion: !files }); if (files) refocus(); } },
      );
    }
    if (remote && tab.hostId) {
      const h = tab.hostId;
      items.push({ label: t('terminal.menu.openSftp'), icon: 'external', kbd: k('openSftp'), run: () => store.openSftp(h, lastCwd || tab.cwd || null) });
    }
    items.push(
      { separator: true },
      { label: t('terminal.menu.saveOutput'), icon: 'download', run: saveOutput },
      logPath
        ? { label: t('terminal.menu.stopLogging'), icon: 'pause', run: stopLogging }
        : { label: t('terminal.menu.startLogging'), icon: 'file', disabled: !live, run: startLogging },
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
      cursorStyle: cursorStyle(settings?.terminal.cursorStyle),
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
    // a full-screen program (vim, htop, less) counts as running, unless shell integration
    // already named the command
    term.buffer.onBufferChange((b) => {
      const mine = sid ? store.busy[sid] : undefined;
      if (b.type === 'alternate' && !mine) setBusy((fullscreenBusy = t('terminal.busy.fullscreen')));
      else if (b.type === 'normal' && mine?.what === fullscreenBusy) setBusy(null);
    });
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
          for (const { at, text, path } of pathsIn(line)) {
            const x = at + 1;
            links.push({
              range: { start: { x, y }, end: { x: x + text.length - 1, y } },
              text,
              decorations: { underline: true, pointerCursor: true },
              activate: (ev: MouseEvent) => {
                if (ev.ctrlKey || ev.metaKey) store.openEditor(tab.hostId!, path);
                else showInFiles(path.endsWith('/') ? path : path.replace(/\/[^/]*$/, '') || '/');
              },
            });
          }
        }
        cb(links);
      },
    });
    // Data events carry the user's typing and also what xterm answers the program by itself
    // (cursor and device reports, focus, mouse, wheel turned into arrows). Keys announce
    // themselves through onKey first; text from an input method has no escape sequence in
    // it, and every reply has one.
    term.onKey(({ key }) => (keyData = key));
    term.onData((d) => {
      const typedKey = keyData !== null && d === keyData;
      keyData = null;
      // the Windows console asks where the cursor is before the shell starts, and waits for
      // the answer: replies to output that came before the session's id go out once it's known
      if (!sid && connecting && !typedKey && d.includes('\x1b')) {
        if (earlyReplies.length < 16) earlyReplies.push(d);
        return;
      }
      if (!sid || exited || asking) return;
      track(d);
      send(d, typedKey || !d.includes('\x1b'));
    });
    term.onBinary((d) => send(d, false)); // mouse reports
    term.onResize(({ cols, rows }) => {
      if (sid) api.terminalResize(sid, cols, rows).catch(() => {});
    });
    term.onBell(() => {
      const mode = settings?.terminal.bell ?? 'visual';
      if (mode === 'none') return;
      if (store.activeTabId !== app.id) app.rang = true;
      if (mode === 'sound') {
        beep();
        return;
      }
      bell = true;
      setTimeout(() => (bell = false), 180);
    });
    term.onTitleChange((t) => {
      // whatever runs in the terminal sets this: nothing hidden or reordering in a tab title.
      // The Windows console titles a program by its whole path: the name is enough.
      const title = t
        .replace(UNSAFE, '')
        .trim()
        .replace(/^[a-z]:\\(?:[^\\]+\\)*([^\\]+?)\.exe\b/i, '$1');
      if (title && tab.kind === 'local' && !owner) tab.title = title.slice(0, 40);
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
    if (clipArmTimer) clearTimeout(clipArmTimer);
    host?.removeEventListener('paste', handlePasteEvent, true);
    if (sid) {
      delete store.termInsert[sid];
      delete store.terminalLogs[sid];
      delete store.busy[sid];
      api.terminalClose(sid).catch(() => {});
    }
    term?.dispose();
  });
</script>

<div class="wrap" class:bell class:dropping={!!dropHint} style:--tbg={termBg}>
  <div class="term-host" bind:this={host} role="presentation" ondragover={(e) => e.preventDefault()} ondrop={onDrop} oncontextmenu={contextMenu}></div>

  {#if logPath}
    <button class="rec" title={t('terminal.log.rec', { path: logPath })} onclick={stopLogging} in:dropIn out:fadeOut>
      <span class="recdot"></span>REC
    </button>
  {/if}

  {#if searchOpen}
    <div class="searchbar" in:dropIn out:liftOut>
      <Icon name="search" size={14} />
      <input class="input" bind:this={searchInput} bind:value={searchText} placeholder={t('terminal.search.placeholder')} aria-label={t('terminal.search.label')} onkeydown={(e) => {
        if (e.key === 'Enter') doSearch(!e.shiftKey);
        if (e.key === 'Escape') {
          e.stopPropagation();
          closeSearch();
        }
      }} oninput={() => doSearch(true)} />
      <button class="iconbtn" class:on={searchCase} title={t('terminal.search.matchCase')} onclick={() => (searchCase = !searchCase)}>Aa</button>
      <button class="iconbtn" class:on={searchRegex} title={t('terminal.search.regex')} onclick={() => (searchRegex = !searchRegex)}>.*</button>
      <button class="iconbtn" title={t('terminal.search.previous')} onclick={() => doSearch(false)}><Icon name="up" size={14} /></button>
      <button class="iconbtn" title={t('terminal.search.next')} onclick={() => doSearch(true)}><Icon name="down" size={14} /></button>
      <button class="iconbtn" title={t('common.actions.close')} onclick={closeSearch}><Icon name="x" size={14} /></button>
    </div>
  {/if}

  {#if historyOpen && tab.hostId}
    <TerminalHistory hostId={tab.hostId} query={historyOpen.query} onpick={pickHistory} onclose={closeHistory} />
  {/if}

  {#if dropHint}
    <div class="drophint" in:dropIn out:fadeOut><Icon name={remote ? 'upload' : 'paperclip'} size={14} />{dropHint}</div>
  {/if}

  {#if connecting && !error}
    <div class="state"><span class="spinner"></span>{tab.kind === 'local' ? t('terminal.startingShell') : t('terminal.connectingTo', { host: hostLabel })}
      {#if promptWaiting}<span class="mut">{t('terminal.answerPrompt')}</span>{/if}
    </div>
  {/if}
  {#if termState === 'reconnecting' && !exited}
    <div class="state warnstate"><span class="spinner"></span>{t('terminal.reconnecting')}</div>
  {/if}
  {#if error}
    <div class="cover">
      <div class="card errcard">
        <div class="hd"><Icon name="alert" class="acc" />{t('terminal.openFailed')}</div>
        <div class="bd">
          <p class="selectable">{error}</p>
          <div class="row">
            {#if tab.hostId}<button class="btn" onclick={() => store.editHost(tab.hostId!)}><Icon name="edit" size={14} />{t('terminal.editHost')}</button>{/if}
            <span class="grow"></span>
            <button class="btn pri" onclick={reconnect}><Icon name="refresh" size={14} />{t('terminal.tryAgain')}</button>
          </div>
        </div>
      </div>
    </div>
  {:else if exited}
    <div class="exitbar" in:dropIn={{ y: 8 }}>
      <Icon name="info" size={14} />
      <span>{t('terminal.ended.title')}</span>
      <span class="mut hint"><Trans k={tab.kind === 'local' ? 'terminal.ended.pressRestart' : 'terminal.ended.pressReconnect'} /></span>
      <span class="grow"></span>
      <button class="btn sm pri" onclick={reconnect}><Icon name="refresh" size={13} />{tab.kind === 'local' ? t('terminal.ended.restart') : t('common.actions.reconnect')}</button>
      <button class="btn sm ghost" onclick={() => (onclosepane ? onclosepane() : store.requestClose([app.id]))}>{onclosepane ? t('terminal.ended.closePane') : t('terminal.ended.closeTab')}</button>
    </div>
  {/if}
</div>

{#if pasteAsk}
  {@const p = pasteAsk}
  <Modal title={production ? t('terminal.paste.titleProduction', { count: p.lines }) : t('terminal.paste.title', { count: p.lines })} icon="alert" width={560} onclose={cancelPaste}>
    <p class="mut">{p.raw ? t('terminal.paste.bodyRaw') : t('terminal.paste.body')}</p>
    <pre class="preview selectable">{pastePreview(p.text.slice(0, 4000))}</pre>
    {#if p.text.length > 4000}<p class="mut">{t('terminal.paste.more', { count: p.text.length - 4000 })}</p>{/if}
    {#snippet footer()}
      <span class="grow"></span>
      <button class="btn" onclick={cancelPaste} use:focusWhen={production || p.raw}>{t('common.actions.cancel')}</button>
      <button class="btn pri" onclick={() => pasteNow(p.text)}>{t('common.actions.paste')}</button>
    {/snippet}
  </Modal>
{/if}

{#if linkAsk}
  {@const link = linkAsk}
  <Modal title={t('terminal.link.title')} icon="external" width={520} onclose={() => { linkAsk = null; refocus(); }}>
    <p>{t('terminal.link.pointsTo')}</p>
    <div class="linkhost selectable">{link.host}</div>
    {#if link.userinfo}
      <p class="linkwarn"><Icon name="alert" size={14} />{t('terminal.link.userinfo', { host: link.host })}</p>
    {/if}
    <code class="url selectable">{shownName(link.href)}</code>
    {#snippet footer()}
      <span class="grow"></span>
      <button class="btn" onclick={() => { linkAsk = null; refocus(); }} use:focusWhen={link.userinfo}>{t('common.actions.cancel')}</button>
      <button class="btn pri" onclick={() => { openUrl(link.href).catch((e) => store.error(t('terminal.link.openFailed'), e)); linkAsk = null; refocus(); }}>{t('terminal.link.openInBrowser')}</button>
    {/snippet}
  </Modal>
{/if}

{#if clipAsk !== null}
  {@const text = clipAsk}
  <Modal title={t('terminal.osc52.title')} icon="copy" width={520} onclose={refuseClip}>
    <p>{t('terminal.osc52.body', { host: hostLabel, count: text.length })}</p>
    <pre class="preview selectable">{pastePreview(text.slice(0, 1000))}</pre>
    {#snippet footer()}
      <span class="grow"></span>
      <button class="btn" onclick={refuseClip}>{t('terminal.osc52.dontCopy')}</button>
      <button class="btn pri" disabled={!clipArmed} onclick={() => { copyText(text).catch(() => {}); clipAsk = null; refocus(); }}>{t('common.actions.copy')}</button>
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
  .exitbar .hint :global(kbd) { margin: 0 2px; }
  .preview { max-height: 240px; overflow: auto; font: 12px/1.5 var(--mono); background: var(--inp); border: 1px solid var(--line); border-radius: 7px; padding: 8px 10px; white-space: pre-wrap; word-break: break-all; }
  .url { font: 12px var(--mono); word-break: break-all; padding: 8px 10px; background: var(--inp); border: 1px solid var(--line); border-radius: 7px; display: block; }
  .linkhost { font: 650 15px var(--mono); word-break: break-all; margin: 2px 0 10px; }
  .linkwarn { display: flex; align-items: center; gap: 7px; color: var(--warn); font-size: 12.5px; margin-bottom: 8px; }
  .linkwarn :global(svg) { flex: none; }
</style>
