// Global application state (Svelte 5 runes). Sections read from `store` and call `api`.

import { api, errorMessage, notify, onEvent } from './api';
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
}

const SESSION_KEY = 'wm.session.v1';

/** The parts of a tab worth restoring (never session ids or commands). */
function persistable(t: Tab) {
  return { kind: t.kind, title: t.title.replace(/^● /, ''), hostId: t.hostId ?? null, section: t.section, path: t.path ?? null, companion: !!t.companion, split: !!t.split, members: t.members, shell: t.shell ?? null, statsHost: t.statsHost ?? null };
}

export interface Toast {
  id: number;
  kind: 'info' | 'success' | 'warning' | 'error';
  title: string;
  body?: string;
  action?: { label: string; run: () => void };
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

export const SECTIONS: { id: SectionId; label: string; icon: string }[] = [
  { id: 'hosts', label: 'Hosts', icon: 'server' },
  { id: 'files', label: 'Files', icon: 'folder' },
  { id: 'transfers', label: 'Transfers', icon: 'swap' },
  { id: 'tunnels', label: 'Tunnels', icon: 'tunnel' },
  { id: 'keys', label: 'Keys', icon: 'key' },
  { id: 'snippets', label: 'Snippets', icon: 'bolt' },
  { id: 'stats', label: 'Server stats', icon: 'chart' },
  { id: 'agents', label: 'AI agents', icon: 'spark' },
  { id: 'sync', label: 'Sync & devices', icon: 'sync' },
  { id: 'settings', label: 'Settings', icon: 'gear' },
];

export const ACCENTS: { name: string; hex: string }[] = [
  { name: 'Cardinal', hex: '#C41E3A' },
  { name: 'Crimson', hex: '#DC143C' },
  { name: 'Watermelon', hex: '#FF5A6E' },
  { name: 'Imperial', hex: '#E63946' },
  { name: 'Vermilion', hex: '#F04A2D' },
  { name: 'Scarlet', hex: '#FF2A3A' },
  { name: 'Neon', hex: '#FF2E63' },
  { name: 'Signal', hex: '#FF1F1F' },
  { name: 'Rose', hex: '#E11D48' },
  { name: 'Coral', hex: '#FF6B6B' },
];

let tabSeq = 0;
let toastSeq = 0;

class Store {
  booted = $state(false);
  app = $state<T.AppState | null>(null);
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
  termState = $state<Record<string, T.ConnState>>({});

  tabs = $state<Tab[]>([]);
  activeTabId = $state<string | null>(null);

  hostKeyPrompts = $state<T.HostKeyPrompt[]>([]);
  choicePrompts = $state<T.ChoicePrompt[]>([]);
  authPending = $state<T.AuthPrompt[]>([]);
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
  private settingsQueue: Promise<void> = Promise.resolve();
  hostEditor = $state<{ host: T.Host; isNew: boolean } | null>(null);
  menu = $state<{ x: number; y: number; items: MenuItem[] } | null>(null);
  askDialog = $state<(AskOptions & { resolve: (v: string | null) => void }) | null>(null);
  /** terminal session -> handler for "paste path" style insertions */
  termInsert: Record<string, (text: string) => void> = {};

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
      if (this.unlocked) this.loadAll().catch((e) => this.error('Could not refresh', e));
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
  }

  // ------------------------------------------------------------ theme & settings

  applyTheme(): void {
    const s = this.settings;
    if (!s) return;
    const root = document.documentElement;
    root.style.setProperty('--accent', s.accent);
    root.style.setProperty('--accent-fg', contrastFg(s.accent));
    const light = s.appearance === 'light' || (s.appearance === 'system' && window.matchMedia('(prefers-color-scheme: light)').matches);
    if (themeApplied && root.classList.contains('light') !== light) {
      // cross-fade colors for a moment instead of flashing to the other theme
      root.classList.add('wm-theme-fade');
      clearTimeout(themeFadeTimer);
      themeFadeTimer = setTimeout(() => root.classList.remove('wm-theme-fade'), 320);
    }
    themeApplied = true;
    root.classList.toggle('light', light);
    const reduced = s.motion === 'reduced' || ((s.motion ?? 'system') === 'system' && window.matchMedia('(prefers-reduced-motion: reduce)').matches);
    root.dataset.motion = reduced ? 'reduced' : 'full';
    this.themeVersion++;
  }

  async saveSettings(next: T.Settings): Promise<void> {
    try {
      this.settings = await api.settingsSet(next);
      this.applyTheme();
    } catch (e) {
      this.error('Settings not saved', e);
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
        if (e.state === 'connected') {
          api.connectionsList().then((list) => {
            for (const d of list) this.details[d.hostId] = d;
          });
        }
        if (e.state === 'failed' && e.message && !/cancelled/i.test(e.message)) {
          const h = this.hostById(e.hostId);
          this.toast('error', `Could not connect to ${h?.label ?? 'the host'}`, e.message);
        }
        if ((e.state === 'reconnecting' || e.state === 'disconnected') && this.settings?.notifications.disconnect && !document.hasFocus()) {
          const h = this.hostById(e.hostId);
          notify('Connection lost', `${h?.label ?? 'A host'} disconnected`).catch(() => {});
        }
        break;
      }
      case 'hostKeyPrompt': {
        const { type: _t, ...p } = e;
        this.hostKeyPrompts = [...this.hostKeyPrompts, p];
        break;
      }
      case 'choicePrompt': {
        const { type: _t, ...p } = e;
        this.choicePrompts = [...this.choicePrompts, p];
        break;
      }
      case 'authPrompt': {
        const { type: _t, ...p } = e;
        this.authPending = [...this.authPending, p];
        break;
      }
      case 'promptClosed':
        this.hostKeyPrompts = this.hostKeyPrompts.filter((p) => p.promptId !== e.promptId);
        this.choicePrompts = this.choicePrompts.filter((p) => p.promptId !== e.promptId);
        this.authPending = this.authPending.filter((p) => p.promptId !== e.promptId);
        break;
      case 'transfer': {
        const { type: _t, ...info } = e;
        const i = this.transfers.findIndex((t) => t.id === info.id);
        const prev = i >= 0 ? this.transfers[i] : null;
        if (i >= 0) this.transfers[i] = info;
        else this.transfers = [...this.transfers, info];
        if (prev && prev.state !== info.state) {
          if (info.state === 'done' && this.settings?.notifications.transferDone) {
            this.toast('success', `${info.direction === 'upload' ? 'Uploaded' : info.direction === 'download' ? 'Downloaded' : 'Copied'} ${info.name}`, info.checksumOk ? 'Checksum verified' : undefined);
            if (!document.hasFocus()) notify('Transfer finished', info.name).catch(() => {});
          }
          if (info.state === 'failed') this.toast('error', `Transfer failed: ${info.name}`, info.error ?? undefined);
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
            if (a.state === 'waiting' && n?.agentInput) notify(`${a.displayName} needs you`, a.cwd ?? '').catch(() => {});
            if (a.state === 'finished' && n?.agentDone) notify(`${a.displayName} finished`, a.cwd ?? '').catch(() => {});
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
      case 'notify':
        this.toast((['success', 'warning', 'error'].includes(e.kind) ? e.kind : 'info') as Toast['kind'], e.title, e.body);
        if (!document.hasFocus()) notify(e.title, e.body).catch(() => {});
        break;
    }
  }

  /** The app stays mounted under the lock screen (sessions and unsaved edits survive);
   *  only data from the vault and floating UI go away. The host editor draft is kept. */
  onLocked(): void {
    if (this.app) this.app = { ...this.app, unlocked: false };
    this.setupRunning = false;
    this.library = { hosts: [], folders: [], identities: [], savedPasswords: [] };
    this.keys = [];
    this.snippets = [];
    this.paletteOpen = false;
    this.menu = null;
    this.askDialog?.resolve(null);
    this.askDialog = null;
    this.hostKeyPrompts = [];
    this.choicePrompts = [];
    this.authPending = [];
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
    setTimeout(() => this.dismissToast(id), kind === 'error' ? 9000 : 5000);
  }

  /** Lock-screen messages (profiles, start over) are shown right away. */
  toastNow(kind: Toast['kind'], title: string, body?: string): void {
    const id = ++toastSeq;
    this.toasts = [...this.toasts, { id, kind, title, body }];
    setTimeout(() => this.dismissToast(id), kind === 'error' ? 9000 : 5000);
  }

  /** Forgets the open workspace (tabs, drafts) — after "start over", the next vault must
   *  not see anything from the old one. */
  resetWorkspace(): void {
    for (const t of this.tabs) if (t.sessionId) api.terminalClose(t.sessionId).catch(() => {});
    this.tabs = [];
    this.activeTabId = null;
    this.closedTabs = [];
    this.hostEditor = null;
    this.exitedSessions = {};
    this.terminalLogs = {};
    this.lockedToasts = [];
    localStorage.removeItem(SESSION_KEY);
  }

  error(title: string, e: unknown): void {
    const msg = errorMessage(e);
    if (/^cancelled$/i.test(msg)) return;
    this.toast('error', title, msg);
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

  async confirm(title: string, message: string, confirm = 'Continue', danger = false): Promise<boolean> {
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

  restoreSession(): void {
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

  /** Opens tabs from a saved layout; terminals wait until they are shown. */
  openLayout(tabs: Omit<Tab, 'id'>[], active = 0): void {
    const ok = tabs.filter((t) => !t.hostId || this.hostById(t.hostId));
    // nothing connects until its tab is shown (no burst of prompts at launch)
    const created = ok.map((t) => ({ ...t, id: this.newTabId(), deferred: t.kind !== 'section' }));
    this.tabs = [...this.tabs, ...created];
    const pick = created[Math.min(Math.max(active, 0), created.length - 1)];
    if (pick) this.activate(pick.id);
  }

  async saveWorkspace(name: string): Promise<void> {
    try {
      await api.workspaceSave({ id: '', name, layout: { tabs: this.tabs.map(persistable) }, updatedAt: 0 });
      this.toast('success', `Workspace “${name}” saved`, `${this.tabs.length} tabs`);
    } catch (e) {
      this.error('Could not save the workspace', e);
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
      const names = dirty.map((t) => t.title.slice(2)).join(', ');
      const ok = await this.confirm(
        dirty.length === 1 ? 'Close without saving?' : `Close ${dirty.length} files without saving?`,
        `${names} ${dirty.length === 1 ? 'has' : 'have'} unsaved changes.`,
        'Close anyway',
        true,
      );
      if (!ok) return false;
    }
    for (const t of tabs) this.closeTab(t.id);
    return true;
  }

  /** Recently closed tabs (layout only), newest last, for "Reopen closed tab". */
  private closedTabs: ReturnType<typeof persistable>[] = [];

  reopenTab(): void {
    const t = this.closedTabs.pop();
    if (!t) return;
    if (t.hostId && !this.hostById(t.hostId)) return this.reopenTab();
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
      const next = this.tabs[i] ?? this.tabs[i - 1] ?? null;
      this.activeTabId = next?.id ?? null;
    }
  }

  openSection(section: SectionId, extra: Partial<Tab> = {}): void {
    const existing = this.tabs.find((t) => t.kind === 'section' && t.section === section);
    if (existing) {
      Object.assign(existing, extra);
      this.activeTabId = existing.id;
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
    this.addTab({ kind: 'local', title: opts.title ?? 'Local', path: opts.cwd ?? null, command: opts.command ?? null, shell: opts.shell ?? null });
  }

  openSftp(hostId: string, path: string | null = null): void {
    const h = this.hostById(hostId);
    this.addTab({ kind: 'sftp', hostId, title: `${h?.label ?? 'Files'}`, path });
  }

  openEditor(hostId: string, path: string): void {
    const existing = this.tabs.find((t) => t.kind === 'editor' && t.hostId === hostId && t.path === path);
    if (existing) {
      this.activeTabId = existing.id;
      return;
    }
    this.addTab({ kind: 'editor', hostId, path, title: path.split('/').pop() || path });
  }

  openGrid(members: string[], title = 'Broadcast'): void {
    this.addTab({ kind: 'grid', members, title });
  }

  /** Full SFTP tab for the active tab's server, in the shell's current folder (or the edited file's folder). */
  openSftpHere(): void {
    const t = this.activeTab;
    if (!t || t.kind === 'sftp') return;
    if (t.hostId && t.kind === 'terminal') return this.openSftp(t.hostId, t.cwd ?? null);
    if (t.hostId && t.kind === 'editor') return this.openSftp(t.hostId, t.path ? t.path.replace(/\/[^/]*$/, '') || '/' : null);
    if (t.kind === 'local') return this.openSection('files');
    this.toast('info', 'Open a server terminal first', 'This shortcut opens the files of the server you are in.');
  }

  /** Broadcast grid with every host in the same folder as the active tab's host. */
  broadcastHere(): void {
    const h = this.hostById(this.activeTab?.hostId);
    if (!h) {
      this.toast('info', 'Open a server terminal first', 'This shortcut opens every host in its folder. You can also right-click a folder in the sidebar and pick "Connect to all".');
      return;
    }
    const folders = this.library.folders;
    const folder = folders.find((f) => f.id === h.folderId);
    const peers = this.library.hosts
      .filter((x) => !x.archived && (folder ? x.folderId === folder.id : !x.folderId || !folders.some((f) => f.id === x.folderId)))
      .sort((a, b) => a.label.localeCompare(b.label));
    if (peers.length < 2) {
      this.toast('info', `${h.label} is alone ${folder ? `in ${folder.name}` : 'outside folders'}`, 'Broadcast needs at least two hosts in the same folder.');
      return;
    }
    this.openGrid(peers.map((x) => x.id), folder?.name ?? 'Hosts');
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
  return `${i === 0 ? v : v.toFixed(v >= 100 ? 0 : digits)} ${u[i]}`;
}

export function fmtRate(bps: number | null | undefined): string {
  if (bps == null) return '—';
  return `${fmtBytes(bps)}/s`;
}

export function fmtDuration(secs: number | null | undefined): string {
  if (secs == null || !Number.isFinite(secs)) return '—';
  const s = Math.max(0, Math.round(secs));
  if (s < 60) return `${s} s`;
  if (s < 3600) return `${Math.floor(s / 60)} m ${s % 60} s`;
  if (s < 86400) return `${Math.floor(s / 3600)} h ${Math.floor((s % 3600) / 60)} m`;
  return `${Math.floor(s / 86400)} d ${Math.floor((s % 86400) / 3600)} h`;
}

export function fmtAgo(ms: number | null | undefined): string {
  if (!ms) return 'never';
  const d = (Date.now() - ms) / 1000;
  if (d < 45) return 'just now';
  if (d < 3600) return `${Math.round(d / 60)} min ago`;
  if (d < 86400) return `${Math.round(d / 3600)} h ago`;
  if (d < 86400 * 30) return `${Math.round(d / 86400)} days ago`;
  return new Date(ms).toLocaleDateString();
}

export function fmtDate(secs: number): string {
  if (!secs) return '—';
  const d = new Date(secs * 1000);
  const now = new Date();
  if (d.toDateString() === now.toDateString()) return d.toLocaleTimeString([], { hour: '2-digit', minute: '2-digit' });
  if (d.getFullYear() === now.getFullYear()) return d.toLocaleDateString([], { month: 'short', day: 'numeric' });
  return d.toLocaleDateString([], { year: 'numeric', month: 'short', day: 'numeric' });
}
