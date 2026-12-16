<script lang="ts">
  // One file list (local disk or a remote host over SFTP). Used by the SFTP section
  // (two side by side) and by the terminal's companion pane (compact).
  import { onMount, untrack } from 'svelte';
  import type { DragDropEvent } from '@tauri-apps/api/webview';
  import Icon from './Icon.svelte';
  import Modal from './Modal.svelte';
  import SftpChmod from '../sections/parts/SftpChmod.svelte';
  import { api, copyText, errorKind, errorMessage, isTauri, pickFile, pickFiles } from '../lib/api';
  import { profileKey, store, fmtBytes, fmtDate, type MenuItem, type Tab } from '../lib/state.svelte';
  import { t, fmtDateTime } from '../lib/i18n.svelte';
  import type { FileEntry, TransferRequest } from '../lib/types';
  import { bookmarksOf, toggleBookmark } from '../lib/bookmarks.svelte';
  import { isLiveTerminal } from '../lib/run';
  import {
    WM_MIME, drag, nextPaneId, parsePayload, joinPath, parentPath, baseName, crumbs, isRoot, sepOf,
    isDirLike, fileIcon, isTextLike, isArchive, shownName, entryName, hasUnsafeChars, nameError, octal, kindLabel,
    dirChanged, onDirChanged, sameDir, shellQuote,
  } from '../sections/parts/SftpFiles';

  interface Peer {
    hostId: string | null;
    path: string;
  }

  let {
    hostId,
    path = null,
    label = '',
    compact = false,
    follow = null,
    peer = null,
    onpath,
    onselect,
    active = true,
    onlabel,
    onfilter,
  }: {
    hostId: string | null;
    path?: string | null;
    label?: string;
    compact?: boolean;
    follow?: string | null;
    peer?: Peer | null;
    onpath?: (p: string) => void;
    onselect?: (paths: string[]) => void;
    active?: boolean;
    /** makes the label a button (the SFTP section uses it to switch hosts) */
    onlabel?: (e: MouseEvent) => void;
    /** the pane's own filter changed (typed, cleared with Escape…) */
    onfilter?: (f: string) => void;
  } = $props();

  const paneId = nextPaneId();
  const UP = -2;
  const NONE = -1;
  const OVERSCAN = 10;
  const NO_FALLBACK = new Set(['connection', 'auth', 'hostKey', 'cancelled', 'timeout', 'ssh', 'locked']);
  /** The editor opens text files up to this size (bigger ones load in part first). */
  const EDITOR_MAX = 50 * 1024 * 1024;
  const collator = new Intl.Collator(undefined, { numeric: true, sensitivity: 'base' });

  type SortKey = 'name' | 'size' | 'mtime' | 'perm';

  // ------------------------------------------------------------ state

  let cwd = $state('');
  let entries = $state.raw<FileEntry[]>([]);
  let loading = $state(false);
  let error = $state<string | null>(null);
  let errorPath = $state<string | null>(null);
  let lastErrorFatal = false;
  let loadSeq = 0;
  let initGen = 0;

  let hist = $state.raw<string[]>([]);
  let hIndex = $state(-1);

  let editing = $state(false);
  let pathText = $state('');
  let showHidden = $state(localStorage.getItem('wm.showHidden') === '1');
  let filter = $state('');
  let filterOpen = $state(false);
  let sortKey = $state<SortKey>('name');
  let sortDir = $state(1);

  let selected = $state.raw<Set<string>>(new Set());
  let anchor: string | null = null;
  /** The keyboard cursor, by name: sorting or filtering keeps it on the same entry. */
  let cursorName = $state<string | null>(null);
  let typeBuf = '';
  let typeTimer: ReturnType<typeof setTimeout> | undefined;

  let scrollEl = $state<HTMLDivElement>();
  let root = $state<HTMLDivElement>();
  let crumbEl = $state<HTMLDivElement>();
  let scrollTop = $state(0);
  let viewH = $state(0);
  let headH = $state(30);

  let dropRow = $state(NONE);
  let dropActive = $state(false);
  let osOver = $state(false);
  let dragTimer: ReturnType<typeof setTimeout> | undefined;

  type Info =
    | { k: 'sum'; path: string; value: string | null; error: string | null }
    | { k: 'du'; path: string; bytes: number | null; error: string | null }
    | { k: 'props'; path: string; entry: FileEntry };
  let info = $state<Info | null>(null);
  let sumCompare = $state('');
  let chmod = $state<{ paths: string[]; mode: number; hasDir: boolean } | null>(null);

  let lastFollow: string | null = null;
  let lastPathProp: string | null = null;
  let refreshTimer: ReturnType<typeof setTimeout> | undefined;
  const seenDone = new Set<string>();

  // ------------------------------------------------------------ derived

  const remote = $derived(hostId !== null);
  const host = $derived(store.hostById(hostId));
  const env = $derived(store.envOf(host));
  const RH = $derived(compact ? 24 : 26);
  const windows = $derived(!remote && sepOf(cwd) === '\\');
  const hasUp = $derived(!!cwd && !isRoot(cwd));
  const topOff = $derived(headH + (hasUp ? RH : 0));

  const view = $derived.by(() => {
    const f = filter.trim().toLowerCase();
    const rx = /[*?]/.test(f) ? globRx(f) : null;
    const list: FileEntry[] = [];
    let hidden = 0;
    for (const e of entries) {
      if (!showHidden && e.name.startsWith('.')) {
        hidden++;
        continue;
      }
      if (f) {
        const n = e.name.toLowerCase();
        if (rx ? !rx.test(n) : !n.includes(f)) continue;
      }
      list.push(e);
    }
    const key = sortKey;
    const dir = sortDir;
    list.sort((a, b) => {
      const da = isDirLike(a);
      if (da !== isDirLike(b)) return da ? -1 : 1;
      let c = 0;
      if (key === 'size') c = a.size - b.size;
      else if (key === 'mtime') c = a.mtime - b.mtime;
      else if (key === 'perm') c = a.permString < b.permString ? -1 : a.permString > b.permString ? 1 : 0;
      if (c === 0) c = collator.compare(a.name, b.name);
      return c * dir;
    });
    return { list, hidden };
  });
  const list = $derived(view.list);
  const cursor = $derived(cursorName === null ? -1 : list.findIndex((e) => e.name === cursorName));
  const cols = $derived<SortKey[]>(compact ? ['name', 'size', 'mtime'] : ['name', 'size', 'mtime', 'perm']);
  const crumbList = $derived(crumbs(cwd));

  const first = $derived(Math.max(0, Math.floor((scrollTop - topOff) / RH) - OVERSCAN));
  const last = $derived(Math.min(list.length, Math.ceil((scrollTop + viewH - topOff) / RH) + OVERSCAN));
  const rows = $derived(list.slice(first, last));

  const selStats = $derived.by(() => {
    if (!selected.size) return { n: 0, bytes: 0 };
    let bytes = 0;
    for (const e of entries) if (selected.has(e.name) && !isDirLike(e)) bytes += e.size;
    return { n: selected.size, bytes };
  });

  const canSend = $derived(!!peer);
  const peerName = $derived(peer ? (peer.hostId ? (store.hostById(peer.hostId)?.label ?? t('files.place.theServer')) : t('files.place.thisComputer')) : '');
  const bookmarks = $derived(bookmarksOf(hostId));
  const bookmarked = $derived(!!cwd && bookmarks.includes(cwd));

  // ------------------------------------------------------------ helpers

  function globRx(g: string): RegExp {
    const s = g.replace(/[.+^${}()|[\]\\]/g, '\\$&').replace(/\*/g, '.*').replace(/\?/g, '.');
    return new RegExp(`^${s}$`);
  }

  const storageKey = (h: string | null) => profileKey(`lastDir.${h ?? 'local'}`);
  const hostName = (h: string | null) => (h ? (store.hostById(h)?.label ?? t('files.place.server')) : t('files.place.thisComputer'));
  const full = (name: string) => joinPath(cwd, name);

  function selectedEntries(): FileEntry[] {
    return list.filter((e) => selected.has(e.name));
  }

  function selectedPaths(): string[] {
    return selectedEntries().map((e) => full(e.name));
  }

  function setSel(next: Set<string>) {
    selected = next;
    onselect?.(selectedPaths());
  }

  function selectOnly(i: number) {
    const e = list[i];
    if (!e) return;
    anchor = e.name;
    cursorName = e.name;
    setSel(new Set([e.name]));
  }

  // ------------------------------------------------------------ loading & navigation

  async function load(p: string, opts: { push?: boolean; select?: string } = {}): Promise<boolean> {
    const h = hostId;
    const seq = ++loadSeq;
    loading = true;
    try {
      const listing = h ? await api.sftpList(h, p) : await api.localList(p);
      if (seq !== loadSeq || h !== hostId) return false;
      const changed = listing.path !== cwd;
      entries = listing.entries;
      cwd = listing.path;
      error = null;
      if (changed) {
        if (opts.push !== false) {
          hist = [...hist.slice(0, hIndex + 1), cwd].slice(-100);
          hIndex = hist.length - 1;
        }
        anchor = null;
        cursorName = null;
        selected = new Set();
        if (scrollEl) scrollEl.scrollTop = 0;
        scrollTop = 0;
        filterOpen = !!filter;
      } else {
        // keep the selection, drop names that are gone
        const names = new Set(entries.map((e) => e.name));
        const kept = [...selected].filter((n) => names.has(n));
        if (kept.length !== selected.size) selected = new Set(kept);
      }
      if (opts.select) revealName(opts.select);
      onselect?.(selectedPaths());
      try {
        localStorage.setItem(storageKey(h), cwd);
      } catch {
        /* storage full */
      }
      onpath?.(cwd);
      return true;
    } catch (e) {
      if (seq !== loadSeq) return false;
      error = errorMessage(e);
      errorPath = p;
      if (NO_FALLBACK.has(errorKind(e))) lastErrorFatal = true;
      return false;
    } finally {
      if (seq === loadSeq) loading = false;
    }
  }
  async function init(h: string | null) {
    const gen = ++initGen;
    hist = [];
    hIndex = -1;
    entries = [];
    cwd = '';
    error = null;
    selected = new Set();
    lastErrorFatal = false;
    lastFollow = follow;
    lastPathProp = path;
    let remembered: string | null = null;
    try {
      remembered = localStorage.getItem(storageKey(h));
    } catch {
      /* ignore */
    }
    // A host's start folder beats the last folder: it is where its owner asked it to open.
    const start = follow || path || (h ? store.hostById(h)?.sftpStartDir : null) || remembered || null;
    // A newer navigation (the terminal reporting its folder, a click) wins: falling back to
    // the home folder after being superseded would undo it.
    let mark = loadSeq;
    if (start) {
      if (await load(start)) return;
      if (gen !== initGen || lastErrorFatal || loadSeq !== mark + 1) return;
    }
    try {
      loading = true;
      mark = loadSeq;
      const home = h ? await api.sftpHome(h) : await api.localHome();
      if (gen !== initGen || loadSeq !== mark) return;
      await load(home);
    } catch (e) {
      if (gen !== initGen) return;
      error = errorMessage(e);
      errorPath = null;
      loading = false;
    }
  }

  function retry() {
    if (errorPath) load(errorPath);
    else init(hostId);
  }

  async function goHome() {
    try {
      const home = hostId ? await api.sftpHome(hostId) : await api.localHome();
      await load(home);
    } catch (e) {
      store.error(t('files.errors.home'), e);
    }
  }

  function up() {
    if (hasUp) load(parentPath(cwd), { select: baseName(cwd) });
  }

  async function go(idx: number) {
    if (idx < 0 || idx >= hist.length) return;
    if (await load(hist[idx], { push: false })) hIndex = idx;
  }

  const back = () => go(hIndex - 1);
  const forward = () => go(hIndex + 1);

  function scheduleRefresh() {
    clearTimeout(refreshTimer);
    refreshTimer = setTimeout(() => {
      if (cwd && !loading) load(cwd, { push: false });
    }, 300);
  }

  function revealName(name: string) {
    const i = list.findIndex((e) => e.name === name);
    if (i < 0) return;
    anchor = name;
    cursorName = name;
    selected = new Set([name]);
    queueMicrotask(() => ensureVisible(i));
  }

  async function open(e: FileEntry) {
    if (isDirLike(e)) {
      load(full(e.name));
      return;
    }
    const h = hostId;
    if (h === null) return; // local files: nothing special
    const p = full(e.name);
    if (isTextLike(e, EDITOR_MAX)) {
      store.openEditor(h, p);
      return;
    }
    if (!peer) {
      downloadTo([p]); // asks where, which is the confirmation
      return;
    }
    // never start a transfer from a double-click without asking
    const dst = peer;
    const toLocal = dst.hostId === null;
    const ok = await store.confirm(
      toLocal ? t('files.openBinary.downloadTitle', { name: entryName(e) }) : t('files.openBinary.copyTitle', { name: entryName(e), peer: peerName }),
      t(toLocal ? 'files.openBinary.downloadBody' : 'files.openBinary.copyBody', { size: fmtBytes(e.size), path: shownName(dst.path) }),
      toLocal ? t('common.actions.download') : t('common.actions.copy'),
    );
    if (ok) startTransfer(h, [p], { hostId: dst.hostId, path: dst.path });
  }

  // ------------------------------------------------------------ effects

  // (re)start whenever the host changes
  $effect(() => {
    const h = hostId;
    untrack(() => init(h));
  });

  // follow the terminal's folder
  $effect(() => {
    const f = follow;
    if (!f || f === lastFollow) return;
    lastFollow = f;
    untrack(() => {
      if (f !== cwd) load(f);
    });
  });

  // the parent can move us (search results, restored tabs)
  $effect(() => {
    const p = path;
    if (!p || p === lastPathProp) return;
    lastPathProp = p;
    untrack(() => {
      if (p !== cwd) load(p);
    });
  });

  // refresh when a transfer into this folder finishes
  $effect(() => {
    let hit = false;
    for (const t of store.transfers) {
      if (t.state !== 'done' || seenDone.has(t.id)) continue;
      seenDone.add(t.id);
      const here = untrack(() => cwd);
      const dest = t.dest.replace(/[\\/]+$/, '');
      const dir = here.replace(/[\\/]+$/, '');
      if (!here || (dest !== dir && parentPath(t.dest) !== here)) continue;
      const h = untrack(() => hostId);
      if (h === null ? t.direction === 'download' : t.direction === 'remote' || (t.direction === 'upload' && t.hostId === h)) hit = true;
    }
    if (hit) untrack(scheduleRefresh);
  });

  // tell the parent when the filter changes from inside the pane
  $effect(() => {
    const f = filter;
    untrack(() => onfilter?.(f));
  });

  // keep the end of a long path visible
  $effect(() => {
    void cwd;
    if (crumbEl) crumbEl.scrollLeft = crumbEl.scrollWidth;
  });

  // drop the selection that the filter hides (the cursor follows its entry by name)
  $effect(() => {
    const l = list;
    untrack(() => {
      if (!selected.size) return;
      const names = new Set(l.map((e) => e.name));
      const kept = [...selected].filter((n) => names.has(n));
      if (kept.length !== selected.size) setSel(new Set(kept));
    });
  });

  onMount(() => {
    // another pane changed a folder this one shows (a local copy, a move…)
    const offDir = onDirChanged((h, dir, from) => {
      if (from !== paneId && h === hostId && sameDir(dir, cwd)) scheduleRefresh();
    });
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
      offDir();
      unlisten?.();
      clearTimeout(refreshTimer);
      clearTimeout(dragTimer);
      clearTimeout(typeTimer);
    };
  });

  // ------------------------------------------------------------ selection & keyboard

  function rowClick(ev: MouseEvent, i: number) {
    const e = list[i];
    if (!e) return;
    scrollEl?.focus({ preventScroll: true });
    if (ev.shiftKey && anchor !== null) {
      const a = list.findIndex((x) => x.name === anchor);
      const from = Math.min(a < 0 ? i : a, i);
      const to = Math.max(a < 0 ? i : a, i);
      const next = ev.ctrlKey || ev.metaKey ? new Set(selected) : new Set<string>();
      for (let k = from; k <= to; k++) next.add(list[k].name);
      cursorName = e.name;
      setSel(next);
    } else if (ev.ctrlKey || ev.metaKey) {
      const next = new Set(selected);
      if (next.has(e.name)) next.delete(e.name);
      else next.add(e.name);
      anchor = e.name;
      cursorName = e.name;
      setSel(next);
    } else selectOnly(i);
  }

  function moveCursor(to: number, extend: boolean) {
    if (!list.length) return;
    const i = Math.max(0, Math.min(list.length - 1, to));
    if (extend && anchor !== null) {
      const a = Math.max(0, list.findIndex((x) => x.name === anchor));
      const next = new Set<string>();
      for (let k = Math.min(a, i); k <= Math.max(a, i); k++) next.add(list[k].name);
      cursorName = list[i].name;
      setSel(next);
    } else selectOnly(i);
    ensureVisible(i);
  }

  function ensureVisible(i: number) {
    const el = scrollEl;
    if (!el) return;
    const top = topOff + i * RH;
    if (top - headH < el.scrollTop) el.scrollTop = top - headH;
    else if (top + RH > el.scrollTop + el.clientHeight) el.scrollTop = top + RH - el.clientHeight;
    scrollTop = el.scrollTop; // render the new window now, not on the next scroll event
  }

  function typeSelect(ch: string) {
    clearTimeout(typeTimer);
    typeBuf += ch.toLowerCase();
    typeTimer = setTimeout(() => (typeBuf = ''), 800);
    const n = list.length;
    const start = typeBuf.length === 1 ? cursor + 1 : Math.max(cursor, 0);
    for (let k = 0; k < n; k++) {
      const i = (start + k) % n;
      if (list[i].name.toLowerCase().startsWith(typeBuf)) {
        moveCursor(i, false);
        return;
      }
    }
  }

  function onKey(ev: KeyboardEvent) {
    if (!active) return;
    const mod = ev.ctrlKey || ev.metaKey;
    const page = Math.max(1, Math.floor(viewH / RH) - 1);
    const cur = cursor < 0 ? -1 : cursor;
    const done = () => {
      ev.preventDefault();
      ev.stopPropagation();
    };
    if (navKey(ev)) return;
    switch (ev.key) {
      case 'ArrowDown': done(); moveCursor(cur + 1, ev.shiftKey); return;
      case 'ArrowUp': done(); moveCursor(cur < 0 ? 0 : cur - 1, ev.shiftKey); return;
      case 'PageDown': done(); moveCursor(cur + page, ev.shiftKey); return;
      case 'PageUp': done(); moveCursor(cur - page, ev.shiftKey); return;
      case 'Home': done(); moveCursor(0, ev.shiftKey); return;
      case 'End': done(); moveCursor(list.length - 1, ev.shiftKey); return;
      case 'Enter': {
        if (ev.target !== ev.currentTarget) return; // a button inside the list presses itself
        done();
        const e = list[cur];
        if (e) open(e);
        return;
      }
      case 'Backspace': done(); up(); return;
      case 'Delete': done(); if (selected.size) askDelete(selectedPaths()); return;
      case 'F2': {
        done();
        const s = selectedEntries();
        if (s.length === 1) askRename(s[0]);
        return;
      }
      case 'F5': done(); refresh(); return;
      case 'Escape':
        if (selected.size) {
          done();
          setSel(new Set());
        } else if (filter) {
          done();
          filter = '';
        }
        return;
    }
    if (mod && !ev.altKey) {
      const k = ev.key.toLowerCase();
      if (k === 'a') {
        done();
        setSel(new Set(list.map((e) => e.name)));
      } else if (k === 'c' && selected.size && !ev.shiftKey) {
        done();
        copyPaths(selectedPaths());
      } else if (k === 'e' && remote) {
        done();
        const s = selectedEntries();
        if (s.length === 1 && !isDirLike(s[0]) && hostId) store.openEditor(hostId, full(s[0].name));
      } else if (k === 'd' && selected.size && !ev.shiftKey) {
        done();
        if (canSend) sendToPeer(selectedPaths());
        else if (remote) downloadTo(selectedPaths());
      } else if (k === 'r') {
        done();
        refresh();
      } else if (k === 'l' && !ev.shiftKey) {
        done();
        startEdit();
      }
      return;
    }
    if (ev.key.length === 1 && !ev.altKey && ev.key !== ' ') {
      done();
      typeSelect(ev.key);
    }
  }

  /** Alt+Left / Alt+Right: back and forward in the history, Alt+Up: the parent folder. */
  function navKey(ev: KeyboardEvent): boolean {
    if (!ev.altKey || ev.ctrlKey || ev.metaKey || ev.shiftKey) return false;
    const fn = ev.key === 'ArrowLeft' ? back : ev.key === 'ArrowRight' ? forward : ev.key === 'ArrowUp' ? up : null;
    if (!fn) return false;
    ev.preventDefault();
    ev.stopPropagation();
    fn();
    return true;
  }

  /** The same keys anywhere else in the pane (its buttons), but not in the path and filter boxes. */
  function paneKey(ev: KeyboardEvent) {
    if (active && !(ev.target as HTMLElement | null)?.closest?.('input')) navKey(ev);
  }

  /** The mouse's back and forward buttons, while the pointer is over the pane. */
  function mouseNav(ev: MouseEvent) {
    if (ev.button !== 3 && ev.button !== 4) return;
    ev.preventDefault();
    if (!active || (ev.target as HTMLElement | null)?.closest?.('input')) return;
    if (ev.button === 3) back();
    else forward();
  }

  function sortBy(k: SortKey) {
    if (sortKey === k) sortDir = -sortDir;
    else {
      sortKey = k;
      sortDir = k === 'name' ? 1 : -1;
    }
  }

  function toggleHidden() {
    showHidden = !showHidden;
    try {
      localStorage.setItem('wm.showHidden', showHidden ? '1' : '0');
    } catch {
      /* ignore */
    }
  }

  // ------------------------------------------------------------ path bar

  function startEdit() {
    pathText = cwd;
    editing = true;
  }

  function pathKey(ev: KeyboardEvent) {
    if (ev.key === 'Enter') {
      ev.preventDefault();
      const p = pathText.trim();
      editing = false;
      if (p && p !== cwd) load(p);
      queueMicrotask(() => scrollEl?.focus());
    } else if (ev.key === 'Escape') {
      ev.preventDefault();
      ev.stopPropagation();
      editing = false;
      queueMicrotask(() => scrollEl?.focus());
    } else if (ev.key === 'Tab') {
      // complete a folder name from the current listing
      const s = sepOf(cwd);
      const prefix = cwd.endsWith(s) ? cwd : cwd + s;
      if (!pathText.startsWith(prefix)) return;
      const rest = pathText.slice(prefix.length);
      if (rest.includes(s)) return;
      const hits = entries.filter((e) => isDirLike(e) && e.name.startsWith(rest)).map((e) => e.name);
      if (!hits.length) return;
      ev.preventDefault();
      let common = hits[0];
      for (const h of hits) while (!h.startsWith(common)) common = common.slice(0, -1);
      pathText = prefix + common + (hits.length === 1 ? s : '');
    }
  }

  function focusSelect(node: HTMLInputElement) {
    node.focus();
    node.select();
  }

  // ------------------------------------------------------------ transfers

  function request(src: string | null, paths: string[], dst: Peer): TransferRequest | null {
    const d = dst.hostId;
    if (src === null) return d === null ? null : { hostId: d, direction: 'upload', sources: paths, destDir: dst.path };
    if (d === null) return { hostId: src, direction: 'download', sources: paths, destDir: dst.path };
    return { hostId: src, direction: 'remote', sources: paths, destDir: dst.path, destHostId: d };
  }

  async function startTransfer(src: string | null, paths: string[], dst: Peer) {
    if (!paths.length) return;
    const req = request(src, paths, dst);
    if (!req) {
      try {
        const n = await api.localCopy(paths, dst.path);
        store.toast('success', t('files.copied.files', { count: n }), t('files.copied.to', { path: dst.path }));
        dirChanged(null, dst.path, paneId);
        if (sameDir(dst.path, cwd)) await load(cwd, { push: false });
      } catch (e) {
        store.error(t('files.errors.copy'), e);
      }
      return;
    }
    try {
      await api.transferStart(req);
      const verb = req.direction === 'upload' ? 'uploading' : req.direction === 'download' ? 'downloading' : 'copying';
      const what = paths.length === 1 ? t(`files.transfer.${verb}Name`, { name: shownName(baseName(paths[0])) }) : t(`files.transfer.${verb}Count`, { count: paths.length });
      store.toast('info', what, t('files.transfer.to', { host: hostName(dst.hostId), path: dst.path }), { label: t('files.transfer.open'), run: () => store.openSection('transfers') });
    } catch (e) {
      store.error(t('files.errors.transfer'), e);
    }
  }

  function sendToPeer(paths: string[]) {
    if (!peer || !canSend) return;
    startTransfer(hostId, paths, { hostId: peer.hostId, path: peer.path });
  }

  async function downloadTo(paths: string[]) {
    const h = hostId;
    if (h === null || !paths.length) return;
    const dir = await pickFile({ directory: true, title: t('files.pick.downloadTo') });
    if (dir) startTransfer(h, paths, { hostId: null, path: dir });
  }

  async function uploadHere() {
    const h = hostId;
    if (h === null || !cwd) return;
    const files = await pickFiles({ title: t('files.pick.uploadTo', { path: cwd }) });
    if (files.length) startTransfer(null, files, { hostId: h, path: cwd });
  }

  // ------------------------------------------------------------ file operations

  /** Other panes showing `dir` on the same side refresh too. */
  function changed(dir: string) {
    if (dir) dirChanged(hostId, dir, paneId);
  }

  // ------------------------------------------------------------ bookmarks

  async function toggleBm() {
    const p = cwd;
    if (!p) return;
    const on = await toggleBookmark(hostId, p);
    // the full pane shows it on the star; the compact one only has the menu
    if (compact) store.toast('success', on ? t('files.bookmarks.added') : t('files.bookmarks.removed'), shownName(p));
  }

  function bookmarkItems(): MenuItem[] {
    const items: MenuItem[] = [{ header: t('files.bookmarks.title') }];
    if (!bookmarks.length) items.push({ label: t('files.bookmarks.none'), disabled: true });
    for (const b of bookmarks) items.push({ label: shownName(b), icon: sameDir(b, cwd) ? 'check' : 'star', run: () => { if (!sameDir(b, cwd)) load(b); } });
    items.push({ separator: true }, { label: bookmarked ? t('files.bookmarks.remove') : t('files.bookmarks.add'), icon: 'star', disabled: !cwd, run: toggleBm });
    return items;
  }

  function bookmarkMenu(ev: MouseEvent) {
    store.openMenuBelow(ev, bookmarkItems());
  }

  async function copyPaths(paths: string[]) {
    try {
      await copyText(paths.join('\n'));
      store.toast('success', t('files.copied.paths', { count: paths.length }));
    } catch (e) {
      store.error(t('files.errors.copy'), e);
    }
  }

  async function askName(title: string, initial: string, confirm: string, message?: string): Promise<string | null> {
    let msg = message;
    let value = initial;
    for (;;) {
      const v = await store.ask({ title, message: msg, input: value, confirm });
      if (v === null) return null;
      const name = v.trim();
      const err = nameError(name, windows);
      if (!err) return name;
      msg = err;
      value = v;
    }
  }

  async function askNewFolder() {
    const name = await askName(t('files.newFolder'), '', t('common.actions.create'), t('files.inside', { path: cwd }));
    if (!name) return;
    const p = full(name);
    try {
      if (hostId) await api.sftpMkdir(hostId, p);
      else await api.localMkdir(p);
      await load(cwd, { push: false, select: name });
      changed(cwd);
    } catch (e) {
      store.error(t('files.errors.createFolder'), e);
    }
  }

  async function askNewFile() {
    const h = hostId;
    const name = await askName(t('files.newFile'), '', t('common.actions.create'), t('files.inside', { path: cwd }));
    if (!name) return;
    try {
      if (h === null) await api.localCreateFile(full(name));
      else await api.sftpCreateFile(h, full(name));
      await load(cwd, { push: false, select: name });
      changed(cwd);
    } catch (e) {
      store.error(t('files.errors.createFile'), e);
    }
  }

  async function askRename(e: FileEntry) {
    const name = await askName(t('files.rename.title'), e.name, t('common.actions.rename'), hasUnsafeChars(e.name) ? t('files.rename.current', { name: shownName(e.name) }) : undefined);
    if (!name || name === e.name) return;
    const from = full(e.name);
    const to = full(name);
    try {
      if (hostId) await api.sftpRename(hostId, from, to);
      else await api.localRename(from, to);
      await load(cwd, { push: false, select: name });
      changed(cwd);
    } catch (err) {
      store.error(t('files.errors.rename'), err);
    }
  }

  async function askSymlink(e: FileEntry) {
    const h = hostId;
    if (!h) return;
    const dir = cwd;
    const target = full(e.name);
    const name = await askName(t('files.symlink.title'), `${e.name}-link`, t('common.actions.create'), t('files.symlink.message', { target: shownName(target) }));
    if (!name || h !== hostId) return;
    try {
      await api.sftpSymlink(h, target, joinPath(dir, name));
      if (sameDir(dir, cwd)) await load(cwd, { push: false, select: name });
      changed(dir);
    } catch (err) {
      store.error(t('files.errors.symlink'), err);
    }
  }

  async function moveInto(paths: string[], dir: string) {
    const h = hostId;
    const moved: [string, string][] = [];
    for (const p of paths) {
      if (p === dir || dir.startsWith(p + sepOf(p)) || parentPath(p) === dir) continue;
      const to = joinPath(dir, baseName(p));
      try {
        if (h) await api.sftpRename(h, p, to);
        else await api.localRename(p, to);
        moved.push([p, to]);
      } catch (e) {
        store.error(t('files.errors.move', { name: shownName(baseName(p)) }), e);
        break;
      }
    }
    if (!moved.length) return;
    await load(cwd, { push: false });
    changed(cwd);
    changed(dir);
    store.toast('success', moved.length === 1 ? t('files.move.doneName', { name: shownName(baseName(moved[0][0])) }) : t('files.move.doneCount', { count: moved.length }), t('files.move.into', { path: dir }), {
      label: t('common.actions.undo'),
      run: async () => {
        for (const [from, to] of moved) {
          try {
            if (h) await api.sftpRename(h, to, from);
            else await api.localRename(to, from);
          } catch (e) {
            store.error(t('files.errors.undoMove'), e);
            break;
          }
        }
        scheduleRefresh();
      },
    });
  }

  async function askDelete(paths: string[]) {
    if (!paths.length) return;
    const h = hostId;
    const count = paths.length;
    // one name is shown in quotes, several as a count
    const one = count === 1 ? shownName(baseName(paths[0])) : null;
    const what = (nameKey: string, countKey: string) => (one !== null ? t(nameKey, { name: one }) : t(countKey, { count }));
    const first = paths.slice(0, 4).map((p) => shownName(baseName(p))).join(', ');
    const names = count > 4 ? t('files.delete.more', { names: first, count: count - 4 }) : first;
    if (h) {
      const body = t('files.delete.body', { names, host: hostName(h), count });
      const ok = await store.confirm(
        what('files.delete.titleName', 'files.delete.titleCount'),
        env === 'production' ? `${body} ${t('files.delete.prodNote')}` : body,
        t('files.delete.confirm'),
        true,
      );
      if (!ok) return;
      try {
        await api.sftpDelete(h, paths);
        store.toast('success', what('files.delete.doneName', 'files.delete.doneCount'), t('files.delete.doneBody', { host: hostName(h), count }));
      } catch (e) {
        store.error(t('files.errors.delete'), e);
      }
    } else {
      const ok = await store.confirm(what('files.trash.titleName', 'files.trash.titleCount'), t('files.trash.body', { names, count }), t('files.trash.confirm'), true);
      if (!ok) return;
      try {
        await api.localTrash(paths);
        store.toast('success', what('files.trash.doneName', 'files.trash.doneCount'));
      } catch {
        const perm = await store.confirm(t('files.trash.none'), t('files.trash.noneBody', { names }), t('files.delete.confirm'), true);
        if (!perm) return;
        try {
          await api.localTrash(paths, true);
          store.toast('warning', what('files.trash.permDoneName', 'files.trash.permDoneCount'));
        } catch (e) {
          store.error(t('files.errors.delete'), e);
        }
      }
    }
    await load(cwd, { push: false });
    changed(cwd);
  }

  function askChmod(sel: FileEntry[]) {
    if (!hostId || !sel.length) return;
    chmod = { paths: sel.map((e) => full(e.name)), mode: sel[0].permissions & 0o7777, hasDir: sel.some((e) => e.kind === 'dir') };
  }

  async function applyChmod(mode: number, recursive: boolean) {
    const h = hostId;
    if (!h || !chmod) return;
    try {
      await api.sftpChmod(h, chmod.paths, mode, recursive);
      store.toast('success', t('files.chmod.done', { mode: octal(mode) }), recursive ? t('files.chmod.doneRecursive') : undefined);
      await load(cwd, { push: false });
    } catch (e) {
      store.error(t('files.errors.chmod'), e);
      throw e;
    }
  }

  async function checksum(p: string) {
    const h = hostId;
    if (!h) return;
    sumCompare = '';
    info = { k: 'sum', path: p, value: null, error: null };
    try {
      const v = await api.sftpChecksum(h, p);
      if (info?.k === 'sum' && info.path === p) info = { ...info, value: v };
    } catch (e) {
      if (info?.k === 'sum' && info.path === p) info = { ...info, error: errorMessage(e) };
    }
  }

  async function diskUsage(p: string) {
    const h = hostId;
    if (!h) return;
    info = { k: 'du', path: p, bytes: null, error: null };
    try {
      const b = await api.sftpDu(h, p);
      if (info?.k === 'du' && info.path === p) info = { ...info, bytes: b };
    } catch (e) {
      if (info?.k === 'du' && info.path === p) info = { ...info, error: errorMessage(e) };
    }
  }

  async function askCompress(paths: string[]) {
    const h = hostId;
    if (!h || !paths.length) return;
    const suggested = paths.length === 1 ? `${baseName(paths[0])}.tar.gz` : `${baseName(cwd) || t('files.compress.defaultName')}.tar.gz`;
    const name = await askName(t('files.compress.title'), suggested, t('files.compress.confirm'), t('files.compress.hint'));
    if (!name) return;
    try {
      store.toast('info', paths.length === 1 ? t('files.compress.progressName', { name: shownName(baseName(paths[0])) }) : t('files.compress.progressCount', { count: paths.length }));
      const out = await api.sftpCompress(h, paths, name);
      await load(cwd, { push: false, select: baseName(out) });
      store.toast('success', t('files.compress.done'), out);
    } catch (e) {
      store.error(t('files.errors.compress'), e);
    }
  }

  async function extract(p: string) {
    const h = hostId;
    if (!h) return;
    try {
      store.toast('info', t('files.extract.progress', { name: shownName(baseName(p)) }), t('files.extract.progressBody', { path: shownName(parentPath(p)) }));
      await api.sftpExtract(h, p);
      await load(cwd, { push: false });
      store.toast('success', t('files.extract.done', { name: shownName(baseName(p)) }), t('files.extract.doneBody'));
    } catch (e) {
      store.error(t('files.errors.extract'), e);
    }
  }

  async function openLocalApp(p: string) {
    const h = hostId;
    if (!h) return;
    try {
      const r = await api.sftpOpenLocal(h, p);
      if (r.refused) {
        // the full name, so a disguised extension (report.pdf.exe) shows
        const ok = await store.confirm(t('files.openLocal.refusedTitle', { name: shownName(baseName(p)) }), t('files.openLocal.refusedBody', { reason: r.refused }), t('files.openLocal.download'));
        if (ok) downloadTo([p]);
        return;
      }
      store.toast('success', t('files.openLocal.done', { name: shownName(baseName(p)) }), t('files.openLocal.doneBody'));
    } catch (e) {
      store.error(t('files.errors.openFile'), e);
    }
  }

  /** A live terminal on the server: the one beside a companion pane first. */
  function liveTerminal(h: string): Tab | null {
    const a = store.activeTab;
    if (a?.hostId === h && isLiveTerminal(a)) return a;
    return store.tabs.find((t) => t.hostId === h && isLiveTerminal(t)) ?? null;
  }

  /** Goes to `dir` in a terminal on the server. A session opened for this runs `cd` right
   *  away; in one that was already open it is only typed (there may be half a command on
   *  the line), and waits for the user's Enter like dropped paths do. */
  function terminalHere(dir: string) {
    const h = hostId;
    if (!h || !dir) return;
    // after a line break the rest of the name would run as a command
    if (hasUnsafeChars(dir)) {
      store.toast('warning', t('files.terminal.unsafe'), t('files.terminal.unsafeBody'));
      return;
    }
    const text = `cd -- ${shellQuote(dir)}`;
    const live = liveTerminal(h);
    if (live) store.activate(live.id);
    else store.connect(h);
    const tab = live ?? store.activeTab;
    if (tab?.kind !== 'terminal' || tab.hostId !== h) return;
    const id = tab.id;
    const until = Date.now() + 120_000;
    // a session that is still opening gets a moment to print its prompt once it is up
    const typeIn = (opening: boolean) => {
      const cur = store.tabs.find((x) => x.id === id);
      if (!cur || cur.exited || Date.now() > until) return;
      const put = isLiveTerminal(cur) ? store.termInsert[cur.sessionId!] : undefined;
      if (!put) setTimeout(() => typeIn(true), 250);
      else if (opening) setTimeout(() => typeIn(false), 800);
      else if (!put(text, !live)) store.toast('info', t('files.terminal.closed'), t('files.terminal.closedBody'));
      else if (live) store.toast('success', t('files.terminal.typed'), t('files.terminal.typedBody'));
    };
    typeIn(false);
  }

  // ------------------------------------------------------------ menus

  function sendLabel(): string {
    if (!peer) return '';
    if (hostId === null && peer.hostId === null) return t('files.menu.copyToOther');
    if (hostId === null) return t('files.menu.uploadTo', { name: peerName });
    if (peer.hostId === null) return t('common.actions.download');
    return t('files.menu.copyTo', { name: peerName });
  }

  function rowMenu(ev: MouseEvent, i: number) {
    const e = list[i];
    if (!e) return;
    if (!selected.has(e.name)) selectOnly(i);
    const sel = selectedEntries();
    const paths = sel.map((x) => full(x.name));
    const one = sel.length === 1 ? sel[0] : null;
    const h = hostId;
    const items: MenuItem[] = [];
    if (sel.length > 1) items.push({ header: t('common.count.items', { count: sel.length }) });
    if (one) {
      const p = paths[0];
      if (isDirLike(one)) items.push({ label: t('common.actions.open'), icon: 'folderOpen', kbd: 'Enter', run: () => open(one) });
      else if (h) {
        items.push({ label: t('files.menu.openInEditor'), icon: 'code', kbd: 'Ctrl E', disabled: one.size > 50 * 1024 * 1024, run: () => store.openEditor(h, p) });
        items.push({ label: t('files.menu.openLocalApp'), icon: 'external', run: () => openLocalApp(p) });
      }
    }
    if (peer) items.push({ label: sendLabel(), icon: h ? (peer.hostId ? 'swap' : 'download') : 'upload', kbd: 'Ctrl D', disabled: !canSend, run: () => sendToPeer(paths) });
    else if (h) items.push({ label: t('files.menu.downloadTo'), icon: 'download', kbd: 'Ctrl D', run: () => downloadTo(paths) });
    items.push({ label: paths.length > 1 ? t('files.menu.copyPaths') : t('files.menu.copyPath'), icon: 'copy', run: () => copyPaths(paths) });
    items.push({ separator: true });
    if (one) items.push({ label: t('files.menu.rename'), icon: 'edit', kbd: 'F2', run: () => askRename(one) });
    if (h) {
      if (one) items.push({ label: t('files.menu.symlink'), icon: 'link', run: () => askSymlink(one) });
      items.push({ label: t('files.menu.permissions'), icon: 'perm', run: () => askChmod(sel) });
      if (one && one.kind === 'file') items.push({ label: t('files.menu.checksum'), icon: 'shield', run: () => checksum(paths[0]) });
      items.push({ label: t('files.menu.compress'), icon: 'layers', run: () => askCompress(paths) });
      if (one && one.kind === 'file' && isArchive(one.name)) items.push({ label: t('files.menu.extract'), icon: 'archive', run: () => extract(paths[0]) });
      if (one) items.push({ label: t('files.menu.diskUsage'), icon: 'chart', run: () => diskUsage(paths[0]) });
    }
    items.push({ separator: true });
    items.push({ label: t('files.menu.newFolder'), icon: 'folder', run: askNewFolder });
    items.push({ label: t('files.menu.newFile'), icon: 'file', run: askNewFile });
    items.push({ separator: true });
    items.push({ label: h ? t('files.menu.delete') : t('files.menu.trash'), icon: 'trash', kbd: 'Del', danger: true, run: () => askDelete(paths) });
    if (one) items.push({ label: t('files.menu.properties'), icon: 'info', run: () => (info = { k: 'props', path: paths[0], entry: one }) });
    store.openMenu(ev, items);
  }

  function paneMenu(ev: MouseEvent) {
    if (!cwd) return;
    const h = hostId;
    const items: MenuItem[] = [
      { label: t('files.menu.newFolder'), icon: 'folder', run: askNewFolder },
      { label: t('files.menu.newFile'), icon: 'file', run: askNewFile },
      ...(h ? [{ label: t('files.menu.uploadHere'), icon: 'upload', run: uploadHere }] : []),
      { separator: true },
      { label: t('common.actions.refresh'), icon: 'refresh', kbd: 'F5', run: () => refresh() },
      { label: showHidden ? t('files.bar.hideHidden') : t('files.bar.showHidden'), icon: 'eye', run: toggleHidden },
      { label: t('files.menu.copyFolderPath'), icon: 'copy', run: () => copyPaths([cwd]) },
      ...(h ? [{ label: t('files.menu.diskUsageHere'), icon: 'chart', run: () => diskUsage(cwd) }] : []),
      { label: t('files.menu.terminalHere'), icon: 'term', run: () => (h ? terminalHere(cwd) : store.openLocal({ cwd, title: baseName(cwd) || t('files.localTab') })) },
      ...(h && compact ? [{ label: t('files.menu.openFullTab'), icon: 'external', run: () => store.openSftp(h, cwd) }] : []),
      ...(compact ? [{ separator: true }, ...bookmarkItems()] : []),
    ];
    store.openMenu(ev, items);
  }

  // ------------------------------------------------------------ drag & drop

  function rowIndexAt(target: EventTarget | null): number {
    const tr = (target as HTMLElement | null)?.closest?.('tr[data-i]') as HTMLElement | null;
    return tr ? Number(tr.dataset.i) : NONE;
  }

  function dropDirFor(i: number): string | null {
    if (i === UP) return hasUp ? parentPath(cwd) : null;
    const e = i >= 0 ? list[i] : undefined;
    return e && isDirLike(e) ? full(e.name) : null;
  }

  function clearDrop() {
    clearTimeout(dragTimer);
    dropRow = NONE;
    dropActive = false;
  }

  function dragStart(ev: DragEvent, i: number) {
    const e = list[i];
    const dt = ev.dataTransfer;
    if (!e || !dt) return;
    if (!selected.has(e.name)) selectOnly(i);
    const paths = selectedPaths();
    drag.current = { pane: paneId, hostId, paths, dir: cwd };
    dt.setData(WM_MIME, JSON.stringify({ hostId, paths }));
    dt.setData('text/plain', paths.join('\n'));
    dt.effectAllowed = 'copyMove';
  }

  function dragEnd() {
    drag.current = null;
    clearDrop();
  }

  function dragOver(ev: DragEvent) {
    const dt = ev.dataTransfer;
    if (!dt) return;
    if (!dt.types.includes(WM_MIME)) {
      // OS files: the desktop app handles them through the webview's drop event
      if (dt.types.includes('Files')) {
        ev.preventDefault();
        dt.dropEffect = isTauri && remote ? 'copy' : 'none';
      }
      return;
    }
    const src = drag.current;
    const i = rowIndexAt(ev.target);
    const dir = dropDirFor(i);
    const samePane = !!src && src.pane === paneId;
    if (src && samePane && (!dir || src.paths.includes(dir))) {
      dt.dropEffect = 'none';
      clearDrop();
      return;
    }
    ev.preventDefault();
    dt.dropEffect = samePane ? 'move' : 'copy';
    dropRow = dir ? i : NONE;
    dropActive = !samePane;
    clearTimeout(dragTimer);
    dragTimer = setTimeout(clearDrop, 150);
  }

  function dropped(ev: DragEvent) {
    const dt = ev.dataTransfer;
    if (!dt) return;
    const raw = dt.getData(WM_MIME);
    if (!raw) {
      if (dt.types.includes('Files')) ev.preventDefault();
      return;
    }
    ev.preventDefault();
    const i = rowIndexAt(ev.target);
    const dir = dropDirFor(i);
    const samePane = drag.current?.pane === paneId;
    clearDrop();
    drag.current = null;
    const data = parsePayload(raw);
    if (!data || !cwd) return;
    if (samePane) {
      if (dir) moveInto(data.paths, dir);
      return;
    }
    const dest = dir ?? cwd;
    if (data.hostId === hostId && data.paths.every((p) => parentPath(p) === dest)) return;
    startTransfer(data.hostId, data.paths, { hostId, path: dest });
  }

  function onOsDrag(p: DragDropEvent) {
    if (drag.current) return; // a drag between panes, not from the OS
    if (!store.unlocked) return; // under the lock screen nothing takes drops
    if (p.type === 'leave') {
      osOver = false;
      if (dropRow !== NONE) dropRow = NONE;
      return;
    }
    const h = hostId;
    const el = root;
    if (!active || h === null || !el || !cwd) return;
    const dpr = window.devicePixelRatio || 1;
    const x = p.position.x / dpr;
    const y = p.position.y / dpr;
    const r = el.getBoundingClientRect();
    const inside = r.width > 0 && x >= r.left && x <= r.right && y >= r.top && y <= r.bottom;
    const i = inside ? rowIndexAt(document.elementFromPoint(x, y)) : NONE;
    const dir = dropDirFor(i);
    if (p.type === 'drop') {
      osOver = false;
      dropRow = NONE;
      if (inside && p.paths.length) startTransfer(null, p.paths, { hostId: h, path: dir ?? cwd });
      return;
    }
    osOver = inside;
    dropRow = dir ? i : NONE;
  }

  // ------------------------------------------------------------ exports (bind:this)

  export function refresh(): Promise<boolean> {
    return cwd ? load(cwd, { push: false }) : Promise.resolve(false);
  }
  export function navigate(p: string): void {
    if (p) load(p);
  }
  export function reveal(p: string): void {
    const dir = parentPath(p);
    const name = baseName(p);
    if (dir === cwd) revealName(name);
    else load(dir, { select: name });
  }
  export function newFolder(): void {
    if (cwd) askNewFolder();
  }
  export function editPermissions(): boolean {
    const s = selectedEntries();
    if (!remote || !s.length) return false;
    askChmod(s);
    return true;
  }
  export function sendSelection(): boolean {
    const p = selectedPaths();
    if (!p.length || !canSend) return false;
    sendToPeer(p);
    return true;
  }
  export function setFilter(f: string): void {
    filter = f;
    if (f) filterOpen = true;
  }
  export function selection(): string[] {
    return selectedPaths();
  }
  export function currentPath(): string {
    return cwd;
  }
  export function focus(): void {
    scrollEl?.focus();
  }
</script>

<!-- the keys and mouse buttons bubble up from the pane's own controls (back, forward, up) -->
<!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
<div
  class="pane"
  class:compact
  class:drop={dropActive || osOver}
  bind:this={root}
  ondragover={dragOver}
  ondrop={dropped}
  onkeydown={paneKey}
  onmouseup={mouseNav}
  onauxclick={(e) => { if (e.button === 3 || e.button === 4) e.preventDefault(); }}
  role="region"
  aria-label={label || (remote ? t('files.pane.remote') : t('files.pane.local'))}
>
  <div class="bar">
    {#if label}
      {#if onlabel}
        <button class="lbl btnlbl" onclick={onlabel} title={t('files.bar.switch')}>
          <Icon name={remote ? 'server' : 'home'} size={14} />
          <span class="ellipsis">{label}</span>
          {#if remote && env !== 'none'}<span class="badge {env}">{env === 'production' ? 'prod' : env}</span>{/if}
          <Icon name="chevd" size={12} />
        </button>
      {:else}
        <span class="lbl">
          <Icon name={remote ? 'server' : 'home'} size={14} />
          <span class="ellipsis">{label}</span>
          {#if remote && env !== 'none'}<span class="badge {env}">{env === 'production' ? 'prod' : env}</span>{/if}
        </span>
      {/if}
    {/if}
    <div class="nav">
      <button class="iconbtn" title={t('files.bar.back')} disabled={hIndex <= 0} onclick={back}><Icon name="chevl" size={14} /></button>
      <button class="iconbtn" title={t('files.bar.forward')} disabled={hIndex >= hist.length - 1} onclick={forward}><Icon name="chev" size={14} /></button>
      <button class="iconbtn" title={t('files.bar.up')} disabled={!hasUp} onclick={up}><Icon name="up" size={14} /></button>
    </div>
    {#if editing}
      <input
        class="input mono pathin"
        bind:value={pathText}
        onkeydown={pathKey}
        onblur={() => (editing = false)}
        use:focusSelect
        spellcheck="false"
        aria-label={t('files.bar.path')}
      />
    {:else}
      <div class="crumbs" bind:this={crumbEl} onclick={startEdit} role="button" tabindex="-1" onkeydown={() => {}} title={t('files.bar.pathHint')}>
        {#each crumbList as c, i (c.path)}
          {#if i > 0}<i>›</i>{/if}
          <button
            class="crumb"
            class:last={i === crumbList.length - 1}
            onclick={(e) => {
              e.stopPropagation();
              if (c.path !== cwd) load(c.path);
            }}>{shownName(c.label)}</button
          >
        {/each}
      </div>
    {/if}
    {#if !compact}
      <div class="bm">
        <button class="iconbtn" class:on={bookmarked} title={bookmarked ? t('files.bookmarks.removeFromBookmarks') : t('files.bookmarks.add')} aria-label={bookmarked ? t('files.bookmarks.removeBookmark') : t('files.bookmarks.add')} aria-pressed={bookmarked} disabled={!cwd} onclick={toggleBm}>
          <Icon name="star" size={14} class={bookmarked ? 'filled' : ''} />
        </button>
        <button class="iconbtn bmlist" title={t('files.bookmarks.title')} aria-label={t('files.bookmarks.title')} aria-haspopup="menu" onclick={bookmarkMenu}><Icon name="chevd" size={12} /></button>
      </div>
    {/if}
    <div class="tools">
      <button class="iconbtn" class:on={filterOpen || !!filter} title={t('files.bar.filter')} onclick={() => (filterOpen = !filterOpen || !!filter)}><Icon name="filter" size={14} /></button>
      <button class="iconbtn" class:on={showHidden} title={showHidden ? t('files.bar.hideHidden') : t('files.bar.showHidden')} onclick={toggleHidden}><Icon name="eye" size={14} /></button>
      {#if remote && compact}
        <button class="iconbtn" title={t('files.bar.uploadHere')} onclick={uploadHere} disabled={!cwd}><Icon name="upload" size={14} /></button>
      {/if}
      <button class="iconbtn" title={t('files.bar.refresh')} onclick={() => refresh()} disabled={!cwd && !error}>
        {#if loading && entries.length}<span class="spinner"></span>{:else}<Icon name="refresh" size={14} />{/if}
      </button>
      <button class="iconbtn" title={t('files.bar.more')} onclick={(e) => paneMenu(e)}><Icon name="more" size={14} /></button>
    </div>
  </div>

  {#if filterOpen || filter}
    <div class="filter">
      <Icon name="filter" size={13} />
      <input
        class="finput"
        placeholder={t('files.filter.placeholder')}
        bind:value={filter}
        onkeydown={(e) => {
          if (e.key === 'Escape') {
            filter = '';
            filterOpen = false;
            scrollEl?.focus();
          } else if (e.key === 'ArrowDown' || e.key === 'Enter') {
            e.preventDefault();
            scrollEl?.focus();
            if (list.length) moveCursor(0, false);
          }
        }}
        spellcheck="false"
        aria-label={t('files.filter.label')}
      />
      {#if filter}<span class="mut">{t('files.filter.matches', { count: list.length })}</span>{/if}
      <button class="iconbtn" title={t('files.filter.clear')} onclick={() => { filter = ''; filterOpen = false; }}><Icon name="x" size={13} /></button>
    </div>
  {/if}

  <div
    class="list"
    bind:this={scrollEl}
    bind:clientHeight={viewH}
    onscroll={(e) => (scrollTop = e.currentTarget.scrollTop)}
    onkeydown={onKey}
    oncontextmenu={(e) => {
      if (rowIndexAt(e.target) < 0) paneMenu(e);
    }}
    onclick={(e) => {
      if (e.target === e.currentTarget && selected.size) setSel(new Set());
    }}
    tabindex="0"
    role="grid"
    aria-label={t('files.pane.list')}
    aria-rowcount={list.length}
    style="--rh:{RH}px"
  >
    {#if error && !entries.length}
      <div class="state">
        <Icon name="alert" size={22} class="errico" />
        <b>{errorPath ? t('files.state.openFailedPath', { path: shownName(errorPath) }) : t('files.state.openFailed')}</b>
        <p class="mut selectable">{error}</p>
        <div class="row">
          <button class="btn pri sm" onclick={retry}><Icon name="refresh" size={13} />{t('common.actions.retry')}</button>
          {#if errorPath}<button class="btn sm" onclick={goHome}><Icon name="home" size={13} />{t('files.state.homeFolder')}</button>{/if}
        </div>
      </div>
    {:else if loading && !entries.length}
      <div class="state"><span class="spinner big"></span><span class="mut">{remote ? t('files.state.opening', { name: host?.label ?? t('files.place.theServer') }) : t('common.state.loading')}</span></div>
    {:else}
      <table class="fl">
        <colgroup>
          <col />
          <col style="width:{compact ? 66 : 80}px" />
          <col style="width:{compact ? 82 : 86}px" />
          {#if !compact}<col style="width:104px" />{/if}
        </colgroup>
        <thead bind:offsetHeight={headH}>
          <tr>
            {#each cols as k (k)}
              <th class:sorted={sortKey === k} aria-sort={sortKey === k ? (sortDir > 0 ? 'ascending' : 'descending') : 'none'}>
                <button class="sorth" onclick={() => sortBy(k)} title={t(`files.sortBy.${k}`)}>
                  {t(`files.columns.${k}`)}
                  {#if sortKey === k}<span class="arrow">{sortDir > 0 ? '▲' : '▼'}</span>{/if}
                </button>
              </th>
            {/each}
          </tr>
        </thead>
        <tbody>
          {#if hasUp}
            <tr class="row-dir up" class:drop={dropRow === UP} data-i={UP} ondblclick={up}>
              <td><span class="nm"><Icon name="up" size={15} /><span>..</span></span></td>
              <td></td>
              <td></td>
              {#if !compact}<td></td>{/if}
            </tr>
          {/if}
          {#if first > 0}<tr class="spacer" style="height:{first * RH}px"><td colspan="4"></td></tr>{/if}
          {#each rows as e, j}
            {@const i = first + j}
            {@const dir = isDirLike(e)}
            {@const sus = e.suspiciousName || hasUnsafeChars(e.name)}
            <tr
              data-i={i}
              class:row-dir={dir}
              class:hid={e.name.startsWith('.')}
              class:sel={selected.has(e.name)}
              class:cur={i === cursor}
              class:drop={dropRow === i}
              draggable="true"
              onclick={(ev) => rowClick(ev, i)}
              ondblclick={() => open(e)}
              oncontextmenu={(ev) => rowMenu(ev, i)}
              ondragstart={(ev) => dragStart(ev, i)}
              ondragend={dragEnd}
            >
              <td>
                <span class="nm" class:sus title={sus ? t('files.suspicious.row') : undefined}>
                  <Icon name={fileIcon(e)} size={15} />
                  <span class="n">{entryName(e)}</span>
                  {#if e.kind === 'symlink' && e.linkTarget}<span class="lt">→ {shownName(e.linkTarget)}</span>{/if}
                  {#if sus}<Icon name="alert" size={13} />{/if}
                </span>
              </td>
              <td>{dir ? '—' : fmtBytes(e.size)}</td>
              <td title={e.mtime ? fmtDateTime(e.mtime * 1000) : undefined}>{fmtDate(e.mtime)}</td>
              {#if !compact}<td class="perm" title="{e.owner}:{e.group}">{e.permString}</td>{/if}
            </tr>
          {/each}
          {#if last < list.length}<tr class="spacer" style="height:{(list.length - last) * RH}px"><td colspan="4"></td></tr>{/if}
        </tbody>
      </table>
      {#if !list.length}
        <div class="state small">
          <span class="mut">{filter ? t('files.state.noMatch') : view.hidden ? t('files.state.onlyHidden', { count: view.hidden }) : t('files.state.empty')}</span>
          {#if !filter && view.hidden}<button class="btn sm" onclick={toggleHidden}>{t('files.bar.showHidden')}</button>{/if}
          {#if !filter && !view.hidden && cwd}
            <div class="row acts">
              {#if remote}<button class="btn sm" onclick={uploadHere}><Icon name="upload" size={13} />{t('files.state.upload')}</button>{/if}
              <button class="btn sm" onclick={askNewFile}><Icon name="file" size={13} />{t('files.newFile')}</button>
              <button class="btn sm" onclick={askNewFolder}><Icon name="folder" size={13} />{t('files.newFolder')}</button>
            </div>
          {/if}
        </div>
      {/if}
      {#if error}
        <div class="banner err inline"><Icon name="alert" size={14} /><span class="grow ellipsis" title={error}>{error}</span><button class="btn sm" onclick={retry}>{t('common.actions.retry')}</button></div>
      {/if}
    {/if}
  </div>

  <div class="foot">
    <span>{t('common.count.items', { count: list.length })}{view.hidden && !showHidden ? ` · ${t('files.status.hidden', { count: view.hidden })}` : ''}</span>
    {#if selStats.n}<span class="acc">· {t('common.count.selected', { count: selStats.n })}{selStats.bytes ? ` · ${fmtBytes(selStats.bytes)}` : ''}</span>{/if}
    <span class="grow"></span>
    {#if osOver || dropActive}<span class="acc">{remote ? t('files.status.dropUpload') : t('files.status.dropDownload')}</span>{/if}
  </div>
</div>

{#if chmod}
  <SftpChmod paths={chmod.paths} mode={chmod.mode} hasDir={chmod.hasDir} production={env === 'production'} onapply={applyChmod} onclose={() => (chmod = null)} />
{/if}

{#if info?.k === 'sum'}
  {@const s = info}
  <Modal title={t('files.checksum.title')} icon="shield" width={560} onclose={() => (info = null)}>
    <p class="mut ellipsis">{shownName(s.path)}</p>
    {#if s.error}
      <div class="banner err"><Icon name="alert" size={14} />{s.error}</div>
    {:else if s.value === null}
      <div class="row"><span class="spinner"></span><span class="mut">{t('files.checksum.computing')}</span></div>
    {:else}
      <code class="hash selectable">{s.value}</code>
      <div class="field">
        <label for="wm-sum-cmp">{t('files.checksum.compare')}</label>
        <input id="wm-sum-cmp" class="input mono" placeholder={t('files.checksum.comparePlaceholder')} bind:value={sumCompare} spellcheck="false" />
        {#if sumCompare.trim()}
          {#if sumCompare.trim().toLowerCase() === s.value.toLowerCase()}
            <span class="chip ok"><Icon name="check" size={12} />{t('files.checksum.matches')}</span>
          {:else}
            <span class="chip"><Icon name="x" size={12} />{t('files.checksum.noMatch')}</span>
          {/if}
        {/if}
      </div>
    {/if}
    {#snippet footer()}
      <span class="grow"></span>
      {#if s.value}<button class="btn" onclick={() => s.value && copyText(s.value).then(() => store.toast('success', t('files.checksum.copied')))}><Icon name="copy" size={14} />{t('common.actions.copy')}</button>{/if}
      <button class="btn pri" onclick={() => (info = null)}>{t('common.actions.done')}</button>
    {/snippet}
  </Modal>
{:else if info?.k === 'du'}
  {@const d = info}
  <Modal title={t('files.du.title')} icon="chart" width={440} onclose={() => (info = null)}>
    <p class="mut ellipsis">{shownName(d.path)}</p>
    {#if d.error}
      <div class="banner err"><Icon name="alert" size={14} />{d.error}</div>
    {:else if d.bytes === null}
      <div class="row"><span class="spinner"></span><span class="mut">{t('files.du.measuring')}</span></div>
    {:else}
      <div class="du"><b>{fmtBytes(d.bytes)}</b><span class="mut">{t('files.du.bytes', { count: d.bytes })}</span></div>
    {/if}
    {#snippet footer()}
      <span class="grow"></span>
      <button class="btn pri" onclick={() => (info = null)}>{t('common.actions.done')}</button>
    {/snippet}
  </Modal>
{:else if info?.k === 'props'}
  {@const p = info}
  {@const e = p.entry}
  <Modal title={t('files.props.title')} icon="info" width={520} onclose={() => (info = null)}>
    <div class="kv selectable">
      <span>{t('files.props.name')}</span><code class:sus={e.suspiciousName || hasUnsafeChars(e.name)}>{entryName(e)}</code>
      <span>{t('files.props.path')}</span><code>{shownName(p.path)}</code>
      <span>{t('files.props.location')}</span><span>{remote ? (host?.label ?? t('files.props.server')) : t('files.props.thisComputer')}</span>
      <span>{t('files.props.type')}</span><span>{kindLabel(e)}</span>
      {#if e.kind === 'symlink'}<span>{t('files.props.target')}</span><code>{shownName(e.linkTarget ?? '—')}</code>{/if}
      <span>{t('files.props.size')}</span><span>{isDirLike(e) ? '—' : t('files.props.sizeValue', { size: fmtBytes(e.size), count: e.size })}</span>
      <span>{t('files.props.modified')}</span><span>{e.mtime ? fmtDateTime(e.mtime * 1000) : '—'}</span>
      <span>{t('files.props.permissions')}</span><code>{e.permString} · {octal(e.permissions)}</code>
      <span>{t('files.props.owner')}</span><span>{e.group ? t('files.props.ownerGroup', { owner: e.owner || '—', group: e.group }) : e.owner || '—'}</span>
    </div>
    {#if e.suspiciousName || hasUnsafeChars(e.name)}
      <div class="banner warn"><Icon name="alert" size={14} />{t('files.suspicious.props')}</div>
    {/if}
    {#snippet footer()}
      <button class="btn" onclick={() => copyPaths([p.path])}><Icon name="copy" size={14} />{t('files.menu.copyPath')}</button>
      {#if remote && isDirLike(e)}<button class="btn" onclick={() => diskUsage(p.path)}><Icon name="chart" size={14} />{t('files.menu.diskUsage')}</button>{/if}
      <span class="grow"></span>
      <button class="btn pri" onclick={() => (info = null)}>{t('common.actions.close')}</button>
    {/snippet}
  </Modal>
{/if}

<style>
  .pane { flex: 1; min-height: 0; min-width: 0; height: 100%; display: flex; flex-direction: column; background: var(--bg); position: relative; }
  .pane.drop::after { content: ''; position: absolute; inset: 0; border: 2px dashed color-mix(in srgb, var(--accent) 70%, transparent); border-radius: 4px; pointer-events: none; z-index: 3; background: color-mix(in srgb, var(--accent) 5%, transparent); }

  .bar { display: flex; align-items: center; gap: 6px; height: 40px; flex: none; padding: 0 8px 0 10px; border-bottom: 1px solid var(--line); background: var(--card); min-width: 0; }
  .compact .bar { height: 34px; padding: 0 4px 0 6px; gap: 2px; background: var(--bg); }
  .lbl { display: flex; align-items: center; gap: 7px; font-weight: 650; white-space: nowrap; max-width: 34%; min-width: 0; flex: none; color: var(--fg); }
  .lbl :global(svg) { color: var(--muted); flex: none; }
  .btnlbl { background: none; border: 1px solid transparent; border-radius: var(--rad-s); padding: 3px 6px; margin-left: -6px; cursor: pointer; font: inherit; font-weight: 650; }
  .btnlbl:hover { background: color-mix(in srgb, var(--fg) 6%, transparent); border-color: var(--line); }
  .nav, .tools { display: flex; align-items: center; flex: none; }
  .iconbtn:disabled { opacity: 0.35; cursor: default; background: none; }
  .compact .iconbtn { width: 24px; height: 24px; }

  .crumbs { flex: 1; min-width: 0; display: flex; align-items: center; height: 28px; padding: 0 8px; border-radius: var(--rad-s); background: var(--inp); border: 1px solid var(--line); font: 12px var(--mono); color: var(--muted); overflow: hidden; white-space: nowrap; cursor: text; scrollbar-width: none; }
  .compact .crumbs { height: 26px; background: transparent; border-color: transparent; padding: 0 4px; }
  .compact .crumbs:hover { border-color: var(--line); }
  .crumbs i { font-style: normal; opacity: 0.5; margin: 0 2px; flex: none; }
  .crumb { background: none; border: none; color: inherit; font: inherit; padding: 1px 3px; border-radius: 4px; cursor: pointer; flex: none; }
  .crumb:hover { color: var(--fg); background: color-mix(in srgb, var(--fg) 8%, transparent); }
  .crumb.last { color: var(--fg); font-weight: 600; }
  .pathin { flex: 1; height: 28px; }
  .bm { display: flex; align-items: center; flex: none; margin-left: -2px; }
  .bm .iconbtn { width: 24px; }
  .bm .bmlist { width: 16px; margin-left: -3px; }
  .bm :global(.filled) { fill: currentColor; }

  .filter { display: flex; align-items: center; gap: 8px; height: 32px; flex: none; padding: 0 6px 0 12px; border-bottom: 1px solid var(--line); color: var(--muted); font-size: 12px; }
  .finput { flex: 1; min-width: 0; background: none; border: none; outline: none; color: var(--fg); font-size: 12.5px; user-select: text; -webkit-user-select: text; }
  .finput::placeholder { color: var(--faint); }

  .list { flex: 1; min-height: 0; overflow: auto; outline: none; position: relative; }
  .list:focus-visible { box-shadow: inset 0 0 0 1px color-mix(in srgb, var(--accent) 45%, transparent); }
  .fl th { user-select: none; white-space: nowrap; }
  .fl th:hover { color: var(--fg); }
  .sorth { width: 100%; min-width: 0; background: none; border: none; padding: 0; margin: 0; font: inherit; color: inherit; letter-spacing: inherit; text-transform: inherit; cursor: pointer; display: inline-flex; align-items: center; border-radius: 3px; }
  .sorth:focus-visible { outline: 2px solid color-mix(in srgb, var(--accent) 60%, transparent); outline-offset: 2px; }
  .fl th.sorted { color: var(--fg); }
  .fl th .arrow { font-size: 8px; margin-left: 4px; color: var(--accent); vertical-align: 1px; }
  .fl tbody td { height: var(--rh); padding-top: 0; padding-bottom: 0; }
  .compact .fl td, .compact .fl th { padding-left: 8px; padding-right: 8px; }
  .fl tr.spacer td { padding: 0; height: auto; border: none; background: none !important; }
  .fl tbody tr { cursor: default; }
  .fl tr.cur td:first-child { box-shadow: inset 2px 0 0 color-mix(in srgb, var(--accent) 45%, transparent); }
  .fl tr.sel.cur td:first-child { box-shadow: inset 2px 0 0 var(--accent); }
  .list:not(:focus) .fl tr.sel td { background: color-mix(in srgb, var(--accent) 11%, transparent); }
  .fl tr.up td { color: var(--muted); }
  .fl :global(svg) { flex: none; color: var(--muted); }
  .fl tr.row-dir td:first-child :global(svg) { color: var(--accent); }
  .nm .n { min-width: 0; flex: 0 1 auto; }
  .nm .lt { color: var(--muted); font-size: 11.5px; flex: 0 10 auto; min-width: 20px; }
  .nm.sus .n, .fl .nm.sus :global(svg) { color: var(--warn); }

  .state { display: flex; flex-direction: column; align-items: center; justify-content: center; gap: 10px; padding: 36px 20px; text-align: center; min-height: 100%; }
  .state.small { min-height: 0; padding: 26px 16px; }
  .state .acts { flex-wrap: wrap; justify-content: center; }
  .state p { max-width: 380px; font-size: 12px; word-break: break-word; }
  .state :global(.errico) { color: var(--danger); }
  .spinner.big { width: 20px; height: 20px; }
  .banner.inline { margin: 8px; }

  .foot { height: 24px; flex: none; display: flex; align-items: center; gap: 6px; padding: 0 12px; border-top: 1px solid var(--line2); font-size: 11.5px; color: var(--muted); white-space: nowrap; overflow: hidden; }
  .compact .foot { padding: 0 8px; }

  .hash { display: block; font: 12.5px/1.6 var(--mono); padding: 10px 12px; border: 1px solid var(--line); border-radius: var(--rad-s); background: var(--inp); word-break: break-all; }
  .du { display: flex; align-items: baseline; gap: 10px; }
  .du b { font-size: 24px; font-weight: 720; letter-spacing: -0.02em; }
  .kv code.sus { color: var(--warn); }
</style>
