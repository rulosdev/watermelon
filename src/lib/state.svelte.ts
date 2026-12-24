// Global application state (Svelte 5 runes). Sections read from `store` and call `api`.

import { tick } from 'svelte';
import { api, errorKind, errorMessage, notify, onEvent } from './api';
import { coreText, fmtDay, fmtList, fmtNumber, fmtRelative, fmtTime, setLanguage, t } from './i18n.svelte';
import type * as T from './types';

export type SectionId = 'hosts' | 'files' | 'transfers' | 'tunnels' | 'keys' | 'snippets' | 'stats' | 'agents' | 'settings' | 'sync';

export type TabKind = 'terminal' | 'local' | 'sftp' | 'editor' | 'grid' | 'section';

export interface Tab {
  id: string;
  kind: TabKind;
  title: string;
  hostId?: string | null;
  section?: SectionId;
  /** sftp/editor: path; local: cwd */
  path?: string | null;
  /** local terminal: command typed after start (AI agents) */
  command?: string | null;
  shell?: string | null;
  /** terminal: SFTP companion pane open */
  companion?: boolean;
  /** terminal: a second terminal beside the first (its own session) */
  split?: boolean;
  /** terminal: the shell's current folder, as last reported (not saved with the session) */
  cwd?: string | null;
  /** grid: host ids or "local" */
  members?: string[];
  /** set by the terminal component */
  sessionId?: string | null;
  exited?: boolean;
  /** stats section: which host */
  statsHost?: string | null;
  /** restored from the last session: connect only when first shown */
  deferred?: boolean;
  /** terminal: output arrived while another tab was in front (cleared when shown) */
  unread?: boolean;
  /** terminal: the bell rang while another tab was in front (cleared when shown) */
  rang?: boolean;
}

/** Set by the desktop app before any script runs (lib.rs, `shell_plugin`); absent in the
 *  browser preview. */
const boot: { profile?: unknown; hostname?: unknown } =
  (typeof window !== 'undefined' && (window as { __WM_BOOT__?: { profile?: unknown; hostname?: unknown } }).__WM_BOOT__) || {};
/** The profile this run opened (Watermelon restarts to switch). */
export const PROFILE_ID = typeof boot.profile === 'string' && boot.profile ? boot.profile : 'default';
/** This computer's host name, as local shells report it (OSC 7). */
export const LOCAL_HOSTNAME = typeof boot.hostname === 'string' ? boot.hostname : '';

// localStorage is one store for every profile. What tells about a vault's work (the tab
// layout, last folders, bookmarks, the agent command) lives under the profile's own keys.
const profilePrefix = (id: string) => `wm.p.${id}.`;

/** The localStorage key for `name` in the open profile. */
export function profileKey(name: string): string {
  return profilePrefix(PROFILE_ID) + name;
}

/** Every localStorage key a profile keeps. */
function keysOf(id: string): string[] {
  const prefix = profilePrefix(id);
  return Array.from({ length: localStorage.length }, (_, i) => localStorage.key(i)).filter((k): k is string => !!k?.startsWith(prefix));
}

/** Removes every key a profile kept (a removed profile). */
export function clearProfileStorage(id: string = PROFILE_ID): void {
  try {
    for (const k of keysOf(id)) localStorage.removeItem(k);
  } catch {
    /* no storage */
  }
}

/** Hands a profile's keys to another profile id. "Start over" keeps the old vault as a
 *  new profile: its layout, last folders and bookmarks go with it. */
export function moveProfileStorage(from: string, to: string): void {
  if (from === to) return;
  try {
    const prefix = profilePrefix(from);
    for (const k of keysOf(from)) {
      const v = localStorage.getItem(k);
      if (v !== null) localStorage.setItem(profilePrefix(to) + k.slice(prefix.length), v);
      localStorage.removeItem(k);
    }
  } catch {
    /* no storage */
  }
}

// Keys from before profiles had their own. They may belong to any profile, so only what
// can be matched to the open vault is taken over (see `adoptSharedKeys`), once it is
// unlocked; the rest stays for the other profiles. What can't be matched to any vault is
// dropped now.
const LEGACY_SESSION = 'wm.session.v1';
const LEGACY_LAST_DIR = 'wm.lastDir.';
if (typeof localStorage !== 'undefined') {
  try {
    for (const k of ['wm.localBookmarks', 'wm.agentLauncher', 'wm.collapsed', `${LEGACY_LAST_DIR}local`]) localStorage.removeItem(k);
  } catch {
    /* no storage */
  }
}

const SESSION_KEY = profileKey('session.v1');

/** The parts of a tab worth restoring (never session ids or commands). */
function persistable(t: Tab) {
  return { kind: t.kind, title: t.title.replace(/^● /, ''), hostId: t.hostId ?? null, section: t.section, path: t.path ?? null, companion: !!t.companion, split: !!t.split, members: t.members, shell: t.shell ?? null, statsHost: t.statsHost ?? null };
}

export interface Toast {
  id: number;
  kind: 'info' | 'success' | 'warning' | 'error';
  title: string;
  body?: string;
  /** `undoesDelete`: the button is the only way back from a delete. */
  action?: { label: string; run: () => void; undoesDelete?: boolean };
}

/** How long a toast stays up, in ms: longer with a button to reach, longest when it is the
 *  only way back. The count stops while it is pointed at or focused (see Overlays.svelte). */
export function toastTime(toast: Toast): number {
  if (toast.action) return toast.action.undoesDelete ? 30_000 : 12_000;
  return toast.kind === 'error' ? 9000 : 5000;
}

export interface AskOptions {
  title: string;
  message?: string;
  /** show a text field with this initial value */
  input?: string;
  /** the field hides what is typed (passwords) */
  password?: boolean;
  placeholder?: string;
  confirm?: string;
  cancel?: string;
  danger?: boolean;
  /** the user must type this text to enable the confirm button */
  typeToConfirm?: string;
}

export interface MenuItem {
  label?: string;
  icon?: string;
  kbd?: string;
  danger?: boolean;
  disabled?: boolean;
  separator?: boolean;
  header?: string;
  run?: () => void;
}

/** `label` is a getter: read in the current language each time, so the sidebar and the
 *  palette follow a language change. */
export const SECTIONS: { id: SectionId; readonly label: string; icon: string }[] = [
  { id: 'hosts', get label() { return t('app.sections.hosts'); }, icon: 'server' },
  { id: 'files', get label() { return t('app.sections.files'); }, icon: 'folder' },
  { id: 'transfers', get label() { return t('app.sections.transfers'); }, icon: 'swap' },
  { id: 'tunnels', get label() { return t('app.sections.tunnels'); }, icon: 'tunnel' },
  { id: 'keys', get label() { return t('app.sections.keys'); }, icon: 'key' },
  { id: 'snippets', get label() { return t('app.sections.snippets'); }, icon: 'bolt' },
  { id: 'stats', get label() { return t('app.sections.stats'); }, icon: 'chart' },
  { id: 'agents', get label() { return t('app.sections.agents'); }, icon: 'spark' },
  { id: 'sync', get label() { return t('app.sections.sync'); }, icon: 'sync' },
  { id: 'settings', get label() { return t('app.sections.settings'); }, icon: 'gear' },
];

// Titles saved with a tab (and in layouts) when nothing better is known; shown in the
// current language by `tabTitle`.
const LOCAL_TITLE = 'Local';
const FILES_TITLE = 'Files';

/** A tab's title as shown. A section tab is named by its section in the current language
 *  (its saved title is from when it opened); so are the default local and file titles.
 *  Other titles (host names, file names, shells) are shown as saved. */
export function tabTitle(tab: Tab): string {
  if (tab.kind === 'section') return SECTIONS.find((s) => s.id === tab.section)?.label ?? tab.title;
  if (tab.kind === 'local' && tab.title === LOCAL_TITLE) return t('app.tabs.local');
  if (tab.kind === 'sftp' && tab.title === FILES_TITLE && store.hostById(tab.hostId)?.label !== FILES_TITLE) return t('app.tabs.files');
  return tab.title;
}

/** `name` is a getter, in the current language. */
export const ACCENTS: { readonly name: string; hex: string }[] = [
  { get name() { return t('app.accents.cardinal'); }, hex: '#C41E3A' },
  { get name() { return t('app.accents.crimson'); }, hex: '#DC143C' },
  { get name() { return t('app.accents.watermelon'); }, hex: '#FF5A6E' },
  { get name() { return t('app.accents.imperial'); }, hex: '#E63946' },
  { get name() { return t('app.accents.vermilion'); }, hex: '#F04A2D' },
  { get name() { return t('app.accents.scarlet'); }, hex: '#FF2A3A' },
  { get name() { return t('app.accents.neon'); }, hex: '#FF2E63' },
  { get name() { return t('app.accents.signal'); }, hex: '#FF1F1F' },
  { get name() { return t('app.accents.rose'); }, hex: '#E11D48' },
  { get name() { return t('app.accents.coral'); }, hex: '#FF6B6B' },
];

let tabSeq = 0;
/** The old-recovery-key suggestion was shown in this run (see afterUnlock). */
let legacyRecoveryNudged = false;
let toastSeq = 0;

class Store {
  booted = $state(false);
  app = $state<T.AppState | null>(null);
  /** Where updates stand (lib/updates.ts keeps it current). */
  update = $state<T.UpdateStatus | null>(null);
  settings = $state<T.Settings | null>(null);
  library = $state<T.Library>({ hosts: [], folders: [], identities: [], savedPasswords: [] });
  keys = $state<T.KeyInfo[]>([]);
  snippets = $state<T.Snippet[]>([]);
  tunnels = $state<T.Tunnel[]>([]);
  tunnelStatus = $state<Record<string, T.TunnelStatus>>({});
  transfers = $state<T.TransferInfo[]>([]);
  agents = $state<T.AgentSession[]>([]);
  conn = $state<Record<string, { state: T.ConnState; message: string | null }>>({});
  details = $state<Record<string, T.ConnectionDetails>>({});
  /** Milliseconds to each connected host and back, as last measured. */
  latency = $state<Record<string, number | null>>({});
  termState = $state<Record<string, T.ConnState>>({});

  tabs = $state<Tab[]>([]);
  activeTabId = $state<string | null>(null);

  /** Ordinary questions, answered in the main window (Prompts.svelte). */
  choicePrompts = $state<T.ChoicePrompt[]>([]);
  /** Password prompts open in their secure window. */
  authPending = $state<T.AuthPrompt[]>([]);
  /** Everything open in a secure prompt window (passwords, the vault's questions, secrets,
   *  host keys, trust decisions): the main window only says where to answer. */
  securePending = $state<T.PendingPrompt[]>([]);
  toasts = $state<Toast[]>([]);
  paletteOpen = $state(false);
  /** The setup screen is mid-way: keep it up even while app state and settings reload. */
  setupRunning = $state(false);
  /** Bumped whenever colors change (accent, dark/light, OS theme), for canvases that
   *  paint their own colors (terminals, the editor). */
  themeVersion = $state(0);
  /** Terminal sessions that ended, by session id (tabs and broadcast panes alike). */
  exitedSessions = $state<Record<string, true>>({});
  /** Terminal sessions being logged to a file: session id → path. */
  terminalLogs = $state<Record<string, string>>({});
  /** Terminal sessions running something that closing would end, by session id: the app
   *  tab they live in and what runs (a command seen through shell integration, or a
   *  full-screen program). */
  busy = $state<Record<string, { tabId: string; what: string }>>({});
  private settingsQueue: Promise<void> = Promise.resolve();
  hostEditor = $state<{ host: T.Host; isNew: boolean } | null>(null);
  menu = $state<{ x: number; y: number; items: MenuItem[] } | null>(null);
  askDialog = $state<(AskOptions & { resolve: (v: string | null) => void }) | null>(null);
  /** terminal session -> types text at its prompt through the paste path (sanitized,
   *  bracketed); false when that session is gone */
  termInsert: Record<string, (text: string, submit?: boolean) => boolean> = {};

  private unlisten: (() => void) | null = null;
  private reloadTimer: ReturnType<typeof setTimeout> | null = null;

  get unlocked(): boolean {
    return !!this.app?.unlocked;
  }

  get activeTab(): Tab | null {
    return this.tabs.find((t) => t.id === this.activeTabId) ?? null;
  }

  hostById(id: string | null | undefined): T.Host | undefined {
    return id ? this.library.hosts.find((h) => h.id === id) : undefined;
  }

  envOf(host: T.Host | undefined): T.Environment {
    if (!host) return 'none';
    if (host.environment !== 'none') return host.environment;
    let f = host.folderId;
    for (let i = 0; f && i < 32; i++) {
      const folder = this.library.folders.find((x) => x.id === f);
      if (!folder) break;
      if (folder.defaults.environment && folder.defaults.environment !== 'none') return folder.defaults.environment;
      f = folder.parentId;
    }
    return 'none';
  }

  // ------------------------------------------------------------ boot

  async init(): Promise<void> {
    this.unlisten = await onEvent((e) => this.handleEvent(e));
    this.app = await api.appState();
    this.settings = await api.settingsGet();
    this.applyTheme();
    if (this.app.unlocked) {
      await this.loadAll();
      this.restoreSession();
    }
    this.booted = true;
    // keep auto-lock informed about real user activity (throttled)
    let last = 0;
    const ping = () => {
      const now = Date.now();
      if (now - last > 30_000 && this.unlocked) {
        last = now;
        api.activity().catch(() => {});
      }
    };
    window.addEventListener('keydown', ping, true);
    window.addEventListener('pointerdown', ping, true);
  }

  destroy(): void {
    this.unlisten?.();
  }

  async refreshApp(): Promise<void> {
    this.app = await api.appState();
  }

  async loadAll(): Promise<void> {
    const [lib, keys, snippets, tun, transfers] = await Promise.all([
      api.libraryGet(),
      api.keysList(),
      api.snippetsList(),
      api.tunnelsList(),
      api.transfersList(),
    ]);
    this.library = lib;
    this.keys = keys;
    this.snippets = snippets;
    this.tunnels = tun.tunnels;
    this.tunnelStatus = Object.fromEntries(tun.statuses.map((s) => [s.id, s]));
    this.transfers = transfers;
    api.agentsList().then((a) => (this.agents = a)).catch(() => {});
  }

  async reloadSettings(): Promise<void> {
    this.settings = await api.settingsGet();
    this.applyTheme();
  }

  async reloadTransfers(): Promise<void> {
    this.transfers = await api.transfersList();
  }

  /** Mutates a tab through the store (avoids writing to a component prop). */
  updateTab(id: string, patch: Partial<Tab>): void {
    const t = this.tabs.find((x) => x.id === id);
    if (t) Object.assign(t, patch);
  }

  scheduleReload(): void {
    if (this.reloadTimer) clearTimeout(this.reloadTimer);
    this.reloadTimer = setTimeout(() => {
      if (this.unlocked) this.loadAll().catch((e) => this.error(t('app.toasts.refreshFailed'), e));
    }, 120);
  }

  async afterUnlock(): Promise<void> {
    await this.refreshApp();
    this.settings = await api.settingsGet();
    this.applyTheme();
    await this.loadAll();
    this.restoreSession();
    const held = this.lockedToasts;
    this.lockedToasts = [];
    for (const t of held) this.toast(t.kind, t.title, t.body, t.action);
    // A recovery key made by an older version: suggested once per run (Settings → Security
    // keeps saying it until the key is replaced).
    if (this.app?.recoveryLegacy && !legacyRecoveryNudged && !this.setupRunning) {
      legacyRecoveryNudged = true;
      this.toast('info', t('app.toasts.newRecoveryKey'), t('app.toasts.newRecoveryKeyBody'), {
        label: t('app.toasts.openSecurity'),
        run: () => this.openSection('settings', { path: 'security' }),
      });
    }
  }

  // ------------------------------------------------------------ theme & settings

  applyTheme(): void {
    const s = this.settings;
    if (!s) return;
    setLanguage(s.language);
    const root = document.documentElement;
    // Hex only: settings can come from another device, and var(--accent) is used all over
    // the styles (a url() there would load from anywhere).
    const accent = /^#(?:[0-9a-f]{3}){1,2}$/i.test(s.accent) ? s.accent : '#C41E3A';
    root.style.setProperty('--accent', accent);
    root.style.setProperty('--accent-fg', contrastFg(accent));
    const light = s.appearance === 'light' || (s.appearance === 'system' && window.matchMedia('(prefers-color-scheme: light)').matches);
    const reduced = s.motion === 'reduced' || ((s.motion ?? 'system') === 'system' && window.matchMedia('(prefers-reduced-motion: reduce)').matches);
    root.dataset.motion = reduced ? 'reduced' : 'full';
    const flips = themeApplied && root.classList.contains('light') !== light;
    themeApplied = true;
    const swap = () => {
      root.classList.toggle('light', light);
      this.themeVersion++;
    };
    if (!flips || reduced) return swap();
    // A cross-fade of two pictures of the window: fading every color at once would pass
    // through a moment where text and background are the same grey.
    if (typeof document.startViewTransition === 'function') {
      document.startViewTransition(async () => {
        swap();
        await tick();
      });
      return;
    }
    root.classList.add('wm-theme-fade');
    clearTimeout(themeFadeTimer);
    themeFadeTimer = setTimeout(() => root.classList.remove('wm-theme-fade'), 320);
    swap();
  }

  async saveSettings(next: T.Settings): Promise<void> {
    try {
      this.settings = await api.settingsSet(next);
      this.applyTheme();
    } catch (e) {
      this.error(t('app.toasts.settingsNotSaved'), e);
    }
  }

  /** Patches run one after another, each on the latest saved settings, so two quick
   *  changes can't overwrite each other. */
  patchSettings(patch: (s: T.Settings) => void): Promise<void> {
    const run = async () => {
      if (!this.settings) return;
      const copy: T.Settings = JSON.parse(JSON.stringify(this.settings));
      patch(copy);
      await this.saveSettings(copy);
    };
    this.settingsQueue = this.settingsQueue.then(run, run);
    return this.settingsQueue;
  }

  // ------------------------------------------------------------ events

  private handleEvent(e: T.WmEvent): void {
    switch (e.type) {
      case 'connectionState': {
        this.conn[e.hostId] = { state: e.state, message: e.message };
        if (e.state !== 'connected') delete this.latency[e.hostId];
        if (e.state === 'connected') {
          api
            .connectionsList()
            .then((list) => {
              for (const d of list) this.details[d.hostId] = d;
            })
            .catch(() => {});
        }
        if (e.state === 'failed' && e.message && !/cancelled/i.test(e.message)) {
          const h = this.hostById(e.hostId);
          this.toast('error', h ? t('app.toasts.connectFailed', { host: h.label }) : t('app.toasts.connectFailedUnknown'), e.message);
        }
        if ((e.state === 'reconnecting' || e.state === 'disconnected') && this.settings?.notifications.disconnect && !document.hasFocus()) {
          const h = this.hostById(e.hostId);
          notify(t('app.notify.connectionLost'), h ? t('app.notify.hostDisconnected', { host: h.label }) : t('app.notify.someHostDisconnected')).catch(() => {});
        }
        break;
      }
      case 'latency':
        this.latency[e.hostId] = e.latencyMs;
        break;
      // Secure prompts are answered in their own window; asked again (a wrong password),
      // the same id comes back, so these replace by id instead of adding.
      case 'hostKeyPrompt':
        this.pendingSecure({ promptId: e.promptId, kind: 'hostKey', title: e.host, titleKey: { key: e.kind === 'changed' ? 'app.hostKey.changed' : 'app.hostKey.check', args: { host: e.host } }, hostId: e.hostId, target: `${e.host}:${e.port}` });
        break;
      case 'choicePrompt': {
        const { type: _t, ...p } = e;
        if (p.secure) this.pendingSecure({ promptId: p.promptId, kind: 'choice', title: p.title, tr: p.tr?.title });
        else this.choicePrompts = [...this.choicePrompts, p];
        break;
      }
      case 'authPrompt': {
        const { type: _t, ...p } = e;
        this.authPending = [...this.authPending.filter((x) => x.promptId !== p.promptId), p];
        this.pendingSecure({ promptId: p.promptId, kind: 'auth', title: p.title, tr: p.tr?.title, target: p.host });
        break;
      }
      case 'securePrompt':
        this.pendingSecure({ promptId: e.promptId, kind: e.kind, title: e.title, tr: e.tr?.title });
        break;
      case 'promptClosed':
        this.choicePrompts = this.choicePrompts.filter((p) => p.promptId !== e.promptId);
        this.authPending = this.authPending.filter((p) => p.promptId !== e.promptId);
        this.securePending = this.securePending.filter((p) => p.promptId !== e.promptId);
        break;
      case 'transfer': {
        const { type: _t, ...info } = e;
        const i = this.transfers.findIndex((t) => t.id === info.id);
        const prev = i >= 0 ? this.transfers[i] : null;
        if (i >= 0) this.transfers[i] = info;
        else this.transfers = [...this.transfers, info];
        if (prev && prev.state !== info.state) {
          if (info.state === 'done' && this.settings?.notifications.transferDone) {
            this.toast('success', t(info.direction === 'upload' ? 'app.toasts.uploaded' : info.direction === 'download' ? 'app.toasts.downloaded' : 'app.toasts.copied', { name: info.name }), info.checksumOk ? t('app.toasts.checksumOk') : undefined);
            if (!document.hasFocus()) notify(t('app.notify.transferFinished'), info.name).catch(() => {});
          }
          if (info.state === 'failed') this.toast('error', t('app.toasts.transferFailed', { name: info.name }), info.error ?? undefined);
        }
        break;
      }
      case 'tunnel': {
        const { type: _t, ...s } = e;
        this.tunnelStatus[s.id] = s;
        break;
      }
      case 'terminalExit':
        this.exitedSessions[e.sessionId] = true;
        for (const t of this.tabs) if (t.sessionId === e.sessionId) t.exited = true;
        break;
      case 'terminalState':
        this.termState[e.sessionId] = e.state;
        break;
      case 'terminalLog':
        if (e.path) this.terminalLogs[e.sessionId] = e.path;
        else delete this.terminalLogs[e.sessionId];
        break;
      case 'agentSessions': {
        const before = new Map(this.agents.map((a) => [a.sessionId, a.state]));
        this.agents = e.sessions;
        const n = this.settings?.notifications;
        for (const a of e.sessions) {
          const was = before.get(a.sessionId);
          if (was && was !== a.state) {
            if (a.state === 'waiting' && n?.agentInput) notify(t('app.notify.agentNeedsYou', { agent: a.displayName }), a.cwd ?? '').catch(() => {});
            if (a.state === 'finished' && n?.agentDone) notify(t('app.notify.agentFinished', { agent: a.displayName }), a.cwd ?? '').catch(() => {});
          }
        }
        break;
      }
      case 'vaultLocked':
        this.onLocked();
        break;
      case 'libraryChanged':
        this.scheduleReload();
        break;
      case 'notify': {
        // in the language of this moment: a toast is short-lived
        const title = coreText(e.title, e.tr?.title);
        const body = coreText(e.body, e.tr?.body);
        // An error about the prompt window must reach the lock screen now, not after an
        // unlock it may be blocking. (Other toasts wait while locked: they can name hosts.)
        if (e.kind === 'error' && !this.unlocked) this.toastNow('error', title, body);
        else this.toast((['success', 'warning', 'error'].includes(e.kind) ? e.kind : 'info') as Toast['kind'], title, body);
        if (!document.hasFocus()) notify(title, body).catch(() => {});
        break;
      }
    }
  }

  private pendingSecure(p: T.PendingPrompt): void {
    const i = this.securePending.findIndex((x) => x.promptId === p.promptId);
    if (i >= 0) this.securePending[i] = p;
    else this.securePending = [...this.securePending, p];
  }

  /** The app stays mounted under the lock screen (sessions and unsaved edits survive);
   *  only data from the vault and floating UI go away. The host editor draft is kept. */
  onLocked(): void {
    // A toast can name hosts, and its undo no longer works. Only on the way from open to
    // locked: later ones are messages for the lock screen.
    if (this.unlocked) this.toasts = [];
    if (this.app) this.app = { ...this.app, unlocked: false };
    this.setupRunning = false;
    this.library = { hosts: [], folders: [], identities: [], savedPasswords: [] };
    this.keys = [];
    this.snippets = [];
    this.paletteOpen = false;
    this.menu = null;
    this.askDialog?.resolve(null);
    this.askDialog = null;
    // Secure prompts close through their own promptClosed events (locking cancels them):
    // the unlock window that comes next must stay listed.
    this.choicePrompts = [];
  }

  async lock(): Promise<void> {
    await api.vaultLock();
    this.onLocked();
  }

  // ------------------------------------------------------------ toasts & menus

  /** Toasts raised while the vault is locked (by sessions still running underneath) wait
   *  until it's unlocked: they can name hosts and commands. */
  private lockedToasts: Omit<Toast, 'id'>[] = [];

  toast(kind: Toast['kind'], title: string, body?: string, action?: Toast['action']): void {
    if (!this.unlocked && this.app?.vaultExists && this.booted) {
      this.lockedToasts = [...this.lockedToasts.slice(-4), { kind, title, body, action }];
      return;
    }
    const id = ++toastSeq;
    this.toasts = [...this.toasts, { id, kind, title, body, action }];
  }

  /** Lock-screen messages (profiles, start over) are shown right away. */
  toastNow(kind: Toast['kind'], title: string, body?: string): void {
    const id = ++toastSeq;
    this.toasts = [...this.toasts, { id, kind, title, body }];
  }

  /** Forgets the open workspace (tabs, drafts) — after "start over", the next vault must
   *  not see anything from the old one. `archivedProfile`: the profile that now keeps the
   *  old vault. */
  resetWorkspace(archivedProfile?: string): void {
    for (const t of this.tabs) if (t.sessionId) api.terminalClose(t.sessionId).catch(() => {});
    this.tabs = [];
    this.activeTabId = null;
    this.closedTabs = [];
    this.hostEditor = null;
    this.exitedSessions = {};
    this.terminalLogs = {};
    this.lockedToasts = [];
    // The layout, last folders, bookmarks and agent command belong to the old vault:
    // they move with it to the profile that now keeps it (or go, if there is none).
    if (archivedProfile) moveProfileStorage(PROFILE_ID, archivedProfile);
    else clearProfileStorage();
  }

  error(title: string, e: unknown): void {
    // by kind: the message is translated (a bare "cancelled" string is the core's word too)
    if (errorKind(e) === 'cancelled' || /^cancelled$/i.test(String((e as { message?: unknown })?.message ?? e))) return;
    this.toast('error', title, errorMessage(e));
  }

  dismissToast(id: number): void {
    this.toasts = this.toasts.filter((t) => t.id !== id);
  }

  /** In-app confirm/prompt. Resolves to the typed text (or "" for confirms), or null when cancelled. */
  ask(opts: AskOptions): Promise<string | null> {
    return new Promise((resolve) => {
      this.askDialog?.resolve(null);
      this.askDialog = { ...opts, resolve };
    });
  }

  async confirm(title: string, message: string, confirm = t('common.actions.continue'), danger = false): Promise<boolean> {
    return (await this.ask({ title, message, confirm, danger })) !== null;
  }

  openMenu(ev: MouseEvent, items: MenuItem[]): void {
    ev.preventDefault();
    ev.stopPropagation();
    this.menu = { x: ev.clientX, y: ev.clientY, items };
  }

  /** A menu that drops from a button (keyboard activation has no pointer position). */
  openMenuBelow(ev: MouseEvent, items: MenuItem[]): void {
    ev.preventDefault();
    ev.stopPropagation();
    const r = (ev.currentTarget as HTMLElement).getBoundingClientRect();
    this.menu = { x: r.left, y: r.bottom + 6, items };
  }

  // ------------------------------------------------------------ tabs

  private newTabId(): string {
    return `tab-${++tabSeq}`;
  }

  activate(id: string): void {
    this.activeTabId = id;
    const t = this.tabs.find((x) => x.id === id);
    if (t?.deferred) t.deferred = false;
  }

  /** Saves the open tabs (layout only) so the next launch can restore them. */
  saveSession(): void {
    if (!this.unlocked) return;
    const active = this.tabs.findIndex((t) => t.id === this.activeTabId);
    localStorage.setItem(SESSION_KEY, JSON.stringify({ tabs: this.tabs.map(persistable), active }));
  }

  /** Takes over the pre-profile keys that belong to this vault: the saved layout when
   *  every host in it is one of ours, and the last folders of our hosts. */
  private adoptSharedKeys(): void {
    try {
      const ours = (id: string | null | undefined) => !!id && this.library.hosts.some((h) => h.id === id);
      const raw = localStorage.getItem(LEGACY_SESSION);
      if (raw !== null) {
        let fits = false;
        try {
          const { tabs } = JSON.parse(raw) as { tabs: Omit<Tab, 'id'>[] };
          fits = Array.isArray(tabs) && tabs.every((t) => !t.hostId || ours(t.hostId)) && tabs.every((t) => (t.members ?? []).every((m) => m === 'local' || ours(m)));
        } catch {
          localStorage.removeItem(LEGACY_SESSION); // damaged: nobody's
        }
        if (fits) {
          if (localStorage.getItem(SESSION_KEY) === null) localStorage.setItem(SESSION_KEY, raw);
          localStorage.removeItem(LEGACY_SESSION);
        }
      }
      const dirs = Array.from({ length: localStorage.length }, (_, i) => localStorage.key(i)).filter((k): k is string => !!k?.startsWith(LEGACY_LAST_DIR));
      for (const k of dirs) {
        const hostId = k.slice(LEGACY_LAST_DIR.length);
        if (!ours(hostId)) continue;
        const v = localStorage.getItem(k);
        const to = profileKey(`lastDir.${hostId}`);
        if (v !== null && localStorage.getItem(to) === null) localStorage.setItem(to, v);
        localStorage.removeItem(k);
      }
    } catch {
      /* no storage */
    }
  }

  restoreSession(): void {
    this.adoptSharedKeys();
    if (this.tabs.length) return;
    try {
      const raw = localStorage.getItem(SESSION_KEY);
      if (!raw) return;
      const { tabs, active } = JSON.parse(raw) as { tabs: Omit<Tab, 'id'>[]; active: number };
      this.openLayout(tabs, active);
    } catch {
      /* ignore a damaged session */
    }
  }

  /** Opens tabs from a saved layout; terminals wait until they are shown. A section that
   *  is already open is reused rather than opened twice. */
  openLayout(tabs: Omit<Tab, 'id'>[], active = 0): void {
    /** The tab each saved one became (null: its host is gone), by position in `tabs`. */
    const became: (Tab | null)[] = [];
    const created: Tab[] = [];
    for (const t of tabs) {
      if (t.hostId && !this.hostById(t.hostId)) {
        became.push(null);
        continue;
      }
      const open = t.kind === 'section' ? [...this.tabs, ...created].find((x) => x.kind === 'section' && x.section === t.section) : undefined;
      if (open) {
        became.push(open);
        continue;
      }
      // nothing connects until its tab is shown (no burst of prompts at launch)
      const tab = { ...t, id: this.newTabId(), deferred: t.kind !== 'section' } as Tab;
      created.push(tab);
      became.push(tab);
    }
    this.tabs = [...this.tabs, ...created];
    // the tab that was in front, else the nearest one that still exists
    const at = Math.min(Math.max(active, 0), became.length - 1);
    const pick = became[at] ?? became.slice(at + 1).find(Boolean) ?? [...became.slice(0, at)].reverse().find(Boolean);
    if (pick) this.activate(pick.id);
  }

  /** The open tabs as a workspace layout. */
  private currentLayout(): { tabs: ReturnType<typeof persistable>[]; active: number } {
    return { tabs: this.tabs.map(persistable), active: this.tabs.findIndex((t) => t.id === this.activeTabId) };
  }

  /** Saves the open tabs under a name. Saving under a name that exists replaces it, after
   *  asking. */
  async saveWorkspace(name: string): Promise<void> {
    if (!this.tabs.length) {
      this.toast('info', t('app.workspaces.nothingToSave'), t('app.workspaces.nothingToSaveBody'));
      return;
    }
    try {
      const same = (await api.workspacesList()).find((w) => w.name.trim().toLowerCase() === name.trim().toLowerCase());
      if (same && !(await this.confirm(t('app.workspaces.replaceTitle', { name: same.name }), t('app.workspaces.replaceExisting', { count: this.tabs.length }), t('common.actions.replace')))) return;
      await api.workspaceSave({ id: same?.id ?? '', name, layout: this.currentLayout(), updatedAt: 0 });
      this.toast('success', t(same ? 'app.workspaces.updated' : 'app.workspaces.saved', { name }), t('app.workspaces.savedBody', { count: this.tabs.length }));
    } catch (e) {
      this.error(t('app.workspaces.saveFailed'), e);
    }
  }

  /** Asks for a name, then saves the open tabs under it. */
  async saveWorkspaceAs(): Promise<void> {
    if (!this.tabs.length) return this.saveWorkspace('');
    const name = (await this.ask({ title: t('app.workspaces.saveAsTitle'), message: t('app.workspaces.saveAsMessage', { count: this.tabs.length }), input: t('app.workspaces.defaultName'), confirm: t('common.actions.save') }))?.trim();
    if (name) await this.saveWorkspace(name);
  }

  /** Puts the open tabs in a saved workspace, after asking. */
  async replaceWorkspace(w: T.Workspace): Promise<void> {
    if (!this.tabs.length) return this.saveWorkspace(w.name);
    if (!(await this.confirm(t('app.workspaces.replaceTitle', { name: w.name }), t('app.workspaces.replaceOpen', { count: this.tabs.length }), t('common.actions.replace')))) return;
    try {
      await api.workspaceSave({ ...w, layout: this.currentLayout() });
      this.toast('success', t('app.workspaces.updated', { name: w.name }), t('common.count.tabs', { count: this.tabs.length }));
    } catch (e) {
      this.error(t('app.workspaces.updateFailed'), e);
    }
  }

  /** Opens a saved workspace next to the tabs already open. */
  openWorkspace(w: T.Workspace): void {
    const layout = (w.layout ?? {}) as { tabs?: Omit<Tab, 'id'>[]; active?: number };
    const tabs = Array.isArray(layout.tabs) ? layout.tabs : [];
    if (!tabs.length) {
      this.toast('info', t('app.workspaces.empty', { name: w.name }));
      return;
    }
    this.openLayout(tabs, typeof layout.active === 'number' ? layout.active : 0);
  }

  async renameWorkspace(w: T.Workspace): Promise<void> {
    const name = (await this.ask({ title: t('app.workspaces.renameTitle'), input: w.name, confirm: t('common.actions.rename') }))?.trim();
    if (!name || name === w.name) return;
    try {
      await api.workspaceSave({ ...w, name });
    } catch (e) {
      this.error(t('app.workspaces.renameFailed'), e);
    }
  }

  async deleteWorkspace(w: T.Workspace): Promise<void> {
    try {
      await api.workspaceDelete(w.id);
      this.toast('info', t('app.workspaces.deleted', { name: w.name }), undefined, {
        label: t('common.actions.undo'),
        undoesDelete: true,
        // a new id: the old one is remembered as deleted for sync
        run: () => api.workspaceSave({ ...w, id: '' }).catch((e) => this.error(t('app.workspaces.restoreFailed'), e)),
      });
    } catch (e) {
      this.error(t('app.workspaces.deleteFailed'), e);
    }
  }

  addTab(tab: Omit<Tab, 'id'>): Tab {
    const t: Tab = { ...tab, id: this.newTabId() };
    this.tabs = [...this.tabs, t];
    this.activeTabId = t.id;
    return this.tabs[this.tabs.length - 1];
  }

  /** Tabs with unsaved changes show "● " in their title. */
  isDirty(t: Tab): boolean {
    return t.title.startsWith('● ');
  }

  /** Closes tabs, asking once if any has unsaved changes. Every close path uses this. */
  async requestClose(ids: string[]): Promise<boolean> {
    const tabs = this.tabs.filter((t) => ids.includes(t.id));
    const dirty = tabs.filter((t) => this.isDirty(t));
    if (dirty.length) {
      const names = fmtList(dirty.map((d) => d.title.slice(2)));
      const ok = await this.confirm(
        t('app.close.unsavedTitle', { count: dirty.length }),
        t('app.close.unsavedMessage', { count: dirty.length, names }),
        t('app.close.anyway'),
        true,
      );
      if (!ok) return false;
    }
    const running = this.runningIn(tabs);
    if (running.length) {
      const ok = await this.confirm(
        t('app.close.runningTitle', { count: running.length }),
        `${running.slice(0, 4).join('\n')}${running.length > 4 ? `\n${t('app.close.more', { count: running.length - 4 })}` : ''}\n\n${t('app.close.endsRunning', { count: running.length })}`,
        t('app.close.anyway'),
        true,
      );
      if (!ok) return false;
    }
    for (const t of tabs) this.closeTab(t.id);
    return true;
  }

  /** What closing these tabs would stop: commands, full-screen programs and working AI
   *  agents, one line each ("npm run build · in prod-api-01"). */
  runningIn(tabs: Tab[]): string[] {
    const ids = new Set(tabs.map((t) => t.id));
    const title = (id: string) => {
      const tab = this.tabs.find((x) => x.id === id);
      return tab ? tabTitle(tab) : t('app.running.aTerminal');
    };
    const out = Object.values(this.busy)
      .filter((b) => ids.has(b.tabId))
      // the command stays out of t(): it is shown exactly as typed
      .map((b) => `${b.what.length > 60 ? b.what.slice(0, 59) + '…' : b.what} · ${t('app.running.inTab', { tab: title(b.tabId) })}`);
    for (const tab of tabs) {
      const a = tab.sessionId ? this.agents.find((x) => x.sessionId === tab.sessionId && x.state === 'working') : undefined;
      if (a && !Object.values(this.busy).some((b) => b.tabId === tab.id)) out.push(t('app.running.agentWorking', { agent: a.displayName, tab: tabTitle(tab) }));
    }
    return out;
  }

  /** Recently closed tabs (layout only), newest last, for "Reopen closed tab". */
  private closedTabs: ReturnType<typeof persistable>[] = [];

  reopenTab(): void {
    const t = this.closedTabs.pop();
    if (!t) return;
    if (t.hostId && !this.hostById(t.hostId)) return this.reopenTab();
    // a section that is open again already: show that one instead of a second copy
    if (t.kind === 'section' && t.section) return this.openSection(t.section, { ...(t.path ? { path: t.path } : {}), ...(t.statsHost ? { statsHost: t.statsHost } : {}) });
    this.addTab({ ...t, members: t.members ?? undefined } as Omit<Tab, 'id'>);
  }

  closeTab(id: string): void {
    const i = this.tabs.findIndex((t) => t.id === id);
    if (i < 0) return;
    const tab = this.tabs[i];
    this.closedTabs = [...this.closedTabs.slice(-19), persistable(tab)];
    if (tab.sessionId) api.terminalClose(tab.sessionId).catch(() => {});
    this.tabs = this.tabs.filter((t) => t.id !== id);
    if (this.activeTabId === id) {
      // through activate(): a restored neighbour connects once it is shown
      const next = this.tabs[i] ?? this.tabs[i - 1] ?? null;
      if (next) this.activate(next.id);
      else this.activeTabId = null;
    }
  }

  openSection(section: SectionId, extra: Partial<Tab> = {}): void {
    const existing = this.tabs.find((t) => t.kind === 'section' && t.section === section);
    if (existing) {
      Object.assign(existing, extra);
      this.activate(existing.id);
      return;
    }
    const label = SECTIONS.find((s) => s.id === section)?.label ?? section;
    this.addTab({ kind: 'section', section, title: label, ...extra });
  }

  /** Opens a terminal on the host. If one is already open it is brought forward, unless
   *  `fresh` asks for another session. */
  connect(hostId: string, opts: { companion?: boolean; fresh?: boolean } = {}): void {
    const h = this.hostById(hostId);
    if (!h) return;
    if (!opts.fresh) {
      const open = this.tabs.find((t) => t.kind === 'terminal' && t.hostId === hostId && !t.exited);
      if (open) {
        if (opts.companion) open.companion = true;
        this.activate(open.id);
        return;
      }
    }
    this.addTab({ kind: 'terminal', hostId, title: h.label, companion: opts.companion ?? false });
  }

  openLocal(opts: { cwd?: string | null; command?: string | null; shell?: string | null; title?: string } = {}): void {
    this.addTab({ kind: 'local', title: opts.title ?? LOCAL_TITLE, path: opts.cwd ?? null, command: opts.command ?? null, shell: opts.shell ?? null });
  }

  openSftp(hostId: string, path: string | null = null): void {
    const h = this.hostById(hostId);
    this.addTab({ kind: 'sftp', hostId, title: `${h?.label ?? FILES_TITLE}`, path });
  }

  openEditor(hostId: string, path: string): void {
    const existing = this.tabs.find((t) => t.kind === 'editor' && t.hostId === hostId && t.path === path);
    if (existing) {
      this.activate(existing.id);
      return;
    }
    this.addTab({ kind: 'editor', hostId, path, title: path.split('/').pop() || path });
  }

  openGrid(members: string[], title = t('app.tabs.broadcast')): void {
    this.addTab({ kind: 'grid', members, title });
  }

  /** Full SFTP tab for the active tab's server, in the shell's current folder (or the edited file's folder). */
  openSftpHere(): void {
    const tab = this.activeTab;
    if (!tab || tab.kind === 'sftp') return;
    if (tab.hostId && tab.kind === 'terminal') return this.openSftp(tab.hostId, tab.cwd ?? null);
    if (tab.hostId && tab.kind === 'editor') return this.openSftp(tab.hostId, tab.path ? tab.path.replace(/\/[^/]*$/, '') || '/' : null);
    if (tab.kind === 'local') return this.openSection('files');
    this.toast('info', t('app.toasts.openServerFirst'), t('app.toasts.sftpHereHint'));
  }

  /** Broadcast grid with every host in the same folder as the active tab's host. */
  broadcastHere(): void {
    const h = this.hostById(this.activeTab?.hostId);
    if (!h) {
      this.toast('info', t('app.toasts.openServerFirst'), t('app.toasts.broadcastHereHint'));
      return;
    }
    const folders = this.library.folders;
    const folder = folders.find((f) => f.id === h.folderId);
    const peers = this.library.hosts
      .filter((x) => !x.archived && (folder ? x.folderId === folder.id : !x.folderId || !folders.some((f) => f.id === x.folderId)))
      .sort((a, b) => a.label.localeCompare(b.label));
    if (peers.length < 2) {
      this.toast('info', folder ? t('app.toasts.aloneInFolder', { host: h.label, folder: folder.name }) : t('app.toasts.aloneOutside', { host: h.label }), t('app.toasts.broadcastNeedsTwo'));
      return;
    }
    this.openGrid(peers.map((x) => x.id), folder?.name ?? t('app.sections.hosts'));
  }

  /** An open host editor is never replaced: its draft would be lost. */
  newHost(partial: Partial<T.Host> = {}): void {
    if (this.hostEditor) return;
    this.hostEditor = { host: { ...blankHost(this.settings), ...partial }, isNew: true };
  }

  editHost(id: string): void {
    if (this.hostEditor) return;
    const h = this.hostById(id);
    if (h) this.hostEditor = { host: JSON.parse(JSON.stringify(h)), isNew: false };
  }
}

export function blankHost(settings: T.Settings | null): T.Host {
  return {
    id: '',
    label: '',
    address: '',
    port: 22,
    user: '',
    folderId: null,
    environment: 'none',
    color: null,
    tags: [],
    notes: '',
    auth: { identityId: null, keyId: null, useAgent: true, usePassword: true, useKeyboardInteractive: true },
    jumpChain: [],
    agentForwarding: settings?.security.agentForwardingDefault ?? false,
    autoReconnect: true,
    tmuxSession: null,
    shellIntegration: false,
    startupCommand: null,
    envVars: [],
    keepaliveSecs: 30,
    compression: false,
    legacyAlgorithms: false,
    encoding: 'utf-8',
    sftpStartDir: null,
    termTheme: null,
    favorite: false,
    archived: false,
    os: null,
    createdAt: 0,
    updatedAt: 0,
    lastUsed: null,
  };
}

/** White or near-black text for a background color. */
export function contrastFg(hex: string): string {
  const h = hex.replace('#', '');
  const full = h.length === 3 ? h.split('').map((c) => c + c).join('') : h;
  const n = parseInt(full, 16);
  if (Number.isNaN(n)) return '#fff';
  const r = (n >> 16) & 255, g = (n >> 8) & 255, b = n & 255;
  const lum = (0.2126 * r + 0.7152 * g + 0.0722 * b) / 255;
  return lum > 0.72 ? '#16171b' : '#ffffff';
}

let themeApplied = false;
let themeFadeTimer: ReturnType<typeof setTimeout> | undefined;

export const store = new Store();

// Follow the OS when the theme or motion setting is "system".
if (typeof window !== 'undefined' && window.matchMedia) {
  for (const q of ['(prefers-color-scheme: light)', '(prefers-reduced-motion: reduce)']) {
    window.matchMedia(q).addEventListener('change', () => store.applyTheme());
  }
}

// ------------------------------------------------------------------ formatting helpers

export function fmtBytes(n: number | null | undefined, digits = 1): string {
  if (n == null || !Number.isFinite(n)) return '—';
  const u = ['B', 'KB', 'MB', 'GB', 'TB', 'PB'];
  let i = 0;
  let v = n;
  while (v >= 1024 && i < u.length - 1) {
    v /= 1024;
    i++;
  }
  const num = i === 0 ? fmtNumber(v) : fmtNumber(v, { maximumFractionDigits: v >= 100 ? 0 : digits, minimumFractionDigits: v >= 100 ? 0 : digits });
  return `${num} ${t(`common.size.${u[i]}`)}`;
}

export function fmtRate(bps: number | null | undefined): string {
  if (bps == null) return '—';
  return t('common.size.perSecond', { size: fmtBytes(bps) });
}

export function fmtDuration(secs: number | null | undefined): string {
  if (secs == null || !Number.isFinite(secs)) return '—';
  const s = Math.max(0, Math.round(secs));
  if (s < 60) return t('common.duration.s', { s });
  if (s < 3600) return t('common.duration.ms', { m: Math.floor(s / 60), s: s % 60 });
  if (s < 86400) return t('common.duration.hm', { h: Math.floor(s / 3600), m: Math.floor((s % 3600) / 60) });
  return t('common.duration.dh', { d: Math.floor(s / 86400), h: Math.floor((s % 86400) / 3600) });
}

export function fmtAgo(ms: number | null | undefined): string {
  if (!ms) return t('common.time.never');
  const d = (Date.now() - ms) / 1000;
  if (d < 45) return t('common.time.justNow');
  if (d < 3600) return fmtRelative(-Math.max(1, Math.round(d / 60)), 'minute');
  if (d < 86400) return fmtRelative(-Math.round(d / 3600), 'hour');
  if (d < 86400 * 30) return fmtRelative(-Math.round(d / 86400), 'day');
  return fmtDay(ms);
}

export function fmtDate(secs: number): string {
  if (!secs) return '—';
  const d = new Date(secs * 1000);
  const now = new Date();
  if (d.toDateString() === now.toDateString()) return fmtTime(d.getTime());
  if (d.getFullYear() === now.getFullYear()) return fmtDay(d.getTime(), { month: 'short', day: 'numeric' });
  return fmtDay(d.getTime());
}
