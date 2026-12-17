// Typed wrappers for every IPC command. Outside Tauri (plain browser, used for UI
// development and screenshots) calls go to an in-memory mock backend.

import type * as T from './types';
import { has, t } from './i18n.svelte';
import { UNSAFE } from '../sections/parts/SftpFiles';

export const isTauri = typeof window !== 'undefined' && '__TAURI_INTERNALS__' in window;

type Args = Record<string, unknown>;

async function call<R>(cmd: string, args: Args = {}): Promise<R> {
  if (!isTauri) {
    const m = await import('./mock');
    return m.mockInvoke<R>(cmd, args);
  }
  const { invoke } = await import('@tauri-apps/api/core');
  return invoke<R>(cmd, args);
}

/** Opens a byte stream (terminal output). Works with Tauri channels and the mock. */
async function byteChannel(onData: (d: Uint8Array) => void): Promise<unknown> {
  if (!isTauri) {
    const m = await import('./mock');
    return m.mockChannel(onData);
  }
  const { Channel } = await import('@tauri-apps/api/core');
  const ch = new Channel<ArrayBuffer | number[]>();
  ch.onmessage = (msg) => {
    if (msg instanceof ArrayBuffer) onData(new Uint8Array(msg));
    else if (Array.isArray(msg)) onData(Uint8Array.from(msg));
  };
  return ch;
}

/** An error for the user, in the UI's language. The core's errors carry a `kind`; most
 *  kinds have their own text here, with the core's detail (a server's or the system's
 *  own words) filled in. Kinds whose whole text is specific (`invalid`, `io`, `other`)
 *  keep the core's message. */
export function errorMessage(e: unknown): string {
  if (e && typeof e === 'object' && 'message' in e) {
    const err = e as T.WmError;
    const key = `errors.${err.kind}`;
    if (err.kind && has(key)) {
      const needsDetail = /\{detail\}/.test(t(key, {}));
      if (!needsDetail) return t(key);
      if (typeof err.detail === 'string' && err.detail) return t(key, { detail: err.detail });
    }
    return String(err.message);
  }
  return String(e);
}

export function errorKind(e: unknown): string {
  if (e && typeof e === 'object' && 'kind' in e) return String((e as T.WmError).kind);
  return 'other';
}

export async function onEvent(handler: (e: T.WmEvent) => void): Promise<() => void> {
  if (!isTauri) {
    const m = await import('./mock');
    return m.mockListen(handler);
  }
  const { listen } = await import('@tauri-apps/api/event');
  return listen<T.WmEvent>('wm-event', (ev) => handler(ev.payload));
}

/** Update status changes: checks, downloads, an update ready to install. */
export async function onUpdate(handler: (s: T.UpdateStatus) => void): Promise<() => void> {
  if (!isTauri) return () => {};
  const { listen } = await import('@tauri-apps/api/event');
  return listen<T.UpdateStatus>('wm-update', (ev) => handler(ev.payload));
}

export const api = {
  // app & vault
  appState: () => call<T.AppState>('app_state'),
  updateStatus: () => call<T.UpdateStatus>('update_status'),
  /** Asks for a newer version now, and downloads it; resolves when that is done. */
  updateCheck: () => call<T.UpdateStatus>('update_check'),
  /** Installs the downloaded update and restarts into it: on success the app goes away. */
  updateInstall: () => call<void>('update_install'),
  // The vault's secrets are typed (or shown) in the secure prompt window, never here.
  // Each call opens it and resolves when that is done; it rejects with kind 'cancelled'
  // when the user closes the window.
  vaultCreate: () => call<void>('vault_create'),
  vaultUnlock: () => call<void>('vault_unlock'),
  vaultLock: () => call<void>('vault_lock'),
  vaultChangePassword: () => call<void>('vault_change_password'),
  /** Makes (or replaces) the recovery key and shows it in the prompt window. True when
   *  the user confirmed saving it. */
  vaultRecoveryCreate: () => call<boolean>('vault_recovery_create'),
  vaultRecoveryRemove: () => call<void>('vault_recovery_remove'),
  /** Forgot the password: recovery key and a new password, in the prompt window. */
  vaultRecover: () => call<void>('vault_recover'),
  vaultStartOver: () => call<T.ProfileInfo>('vault_start_over'),
  profilesList: () => call<T.ProfileInfo[]>('profiles_list'),
  profileCreate: (name: string) => call<T.ProfileInfo>('profile_create', { name }),
  profileRename: (id: string, name: string) => call<T.ProfileInfo>('profile_rename', { id, name }),
  profileRemove: (id: string) => call<void>('profile_remove', { id }),
  /** Restarts Watermelon into that profile. */
  profileSwitch: (id: string) => call<void>('profile_switch', { id }),
  activity: () => call<void>('activity'),
  settingsGet: () => call<T.Settings>('settings_get'),
  settingsSet: (settings: T.Settings) => call<T.Settings>('settings_set', { settings }),
  onboardingDone: () => call<void>('onboarding_done'),

  // library
  libraryGet: () => call<T.Library>('library_get'),
  hostSave: (host: T.Host) => call<T.Host>('host_save', { host }),
  hostDelete: (id: string) => call<void>('host_delete', { id }),
  hostDuplicate: (id: string) => call<T.Host>('host_duplicate', { id }),
  folderSave: (folder: T.Folder) => call<T.Folder>('folder_save', { folder }),
  folderDelete: (id: string) => call<void>('folder_delete', { id }),
  identitySave: (identity: T.Identity) => call<T.Identity>('identity_save', { identity }),
  identityDelete: (id: string) => call<void>('identity_delete', { id }),
  passwordForget: (owner: string) => call<void>('password_forget', { owner }),
  snippetsList: () => call<T.Snippet[]>('snippets_list'),
  snippetSave: (snippet: T.Snippet) => call<T.Snippet>('snippet_save', { snippet }),
  snippetDelete: (id: string) => call<void>('snippet_delete', { id }),
  /** Writes snippets (all when ids is null) to a JSON file; returns how many were written. */
  snippetsExportFile: (path: string, ids: string[] | null = null) => call<number>('snippets_export_file', { path, ids }),
  /** Adds snippets from a JSON file (an array of {name, command, description?, tags?}, or {snippets: [...]});
   *  skips ones with the same name and command; returns how many were added. */
  snippetsImportFile: (path: string) => call<number>('snippets_import_file', { path }),
  snippetRun: (command: string, vars: Record<string, string>, hostIds: string[], confirmed: boolean) =>
    call<T.RunResult[]>('snippet_run', { command, vars, hostIds, confirmed }),
  workspacesList: () => call<T.Workspace[]>('workspaces_list'),
  workspaceSave: (workspace: T.Workspace) => call<T.Workspace>('workspace_save', { workspace }),
  workspaceDelete: (id: string) => call<void>('workspace_delete', { id }),
  knownHostsList: () => call<T.KnownHost[]>('known_hosts_list'),
  knownHostDelete: (host: string, port: number) => call<void>('known_host_delete', { host, port }),
  historyGet: (hostId: string) => call<string[]>('history_get', { hostId }),
  historyAdd: (hostId: string, line: string) => call<void>('history_add', { hostId, line }),
  historyRemove: (hostId: string, line: string) => call<void>('history_remove', { hostId, line }),
  historyClear: (hostId: string) => call<void>('history_clear', { hostId }),
  /** Many hosts in one vault write. */
  hostsSaveMany: (hosts: T.Host[]) => call<T.Host[]>('hosts_save_many', { hosts }),
  /** Deletes hosts; returns a token that hostsRestore accepts for 2 minutes (undo). */
  hostsDeleteMany: (ids: string[]) => call<string>('hosts_delete_many', { ids }),
  hostsRestore: (token: string) => call<number>('hosts_restore', { token }),
  /** Tees a terminal's output to a file; `plain` strips colors and control codes. */
  terminalLogStart: (id: string, path: string, plain: boolean) => call<void>('terminal_log_start', { id, path, plain }),
  terminalLogStop: (id: string) => call<void>('terminal_log_stop', { id }),

  // keys
  keysList: () => call<T.KeyInfo[]>('keys_list'),
  keyGenerate: (name: string, algorithm: string, comment: string, protect: boolean) =>
    call<T.KeyRecord>('key_generate', { name, algorithm, comment, protect }),
  keyImport: (path: string, name?: string) => call<T.KeyRecord>('key_import', { path, name: name ?? null }),
  keyRename: (id: string, name: string) => call<void>('key_rename', { id, name }),
  keyDelete: (id: string) => call<void>('key_delete', { id }),
  keyChangePassphrase: (id: string) => call<void>('key_change_passphrase', { id }),
  keyPublic: (id: string) => call<string>('key_public', { id }),
  keyExport: (id: string, path: string, format: 'openssh' | 'public') => call<void>('key_export', { id, path, format }),
  keyInstall: (keyId: string, hostId: string) => call<string>('key_install', { keyId, hostId }),
  keyUninstall: (keyId: string, hostId: string) => call<void>('key_uninstall', { keyId, hostId }),
  keyRotate: (id: string, algorithm: string, protect: boolean) => call<T.RotateReport>('key_rotate', { id, algorithm, protect }),
  keysScan: () => call<T.FoundKey[]>('keys_scan'),
  agentIdentities: () => call<Record<string, string>[]>('agent_identities'),

  // connections & prompts
  connectionConnect: (hostId: string) => call<T.ConnectionDetails>('connection_connect', { hostId }),
  connectionClose: (hostId: string) => call<void>('connection_close', { hostId }),
  connectionsList: () => call<T.ConnectionDetails[]>('connections_list'),
  connectionTest: (host: T.Host) => call<T.ConnectionDetails>('connection_test', { host }),
  /** Ordinary choices only: secure ones (and host keys) are answered in their prompt window. */
  choiceRespond: (promptId: string, choice: string) => call<void>('prompt_choice_respond', { promptId, choice }),
  /** Brings a prompt's window forward (opening it again if it was lost). False when the
   *  prompt is no longer open: start the action over. */
  promptFocus: (promptId: string) => call<boolean>('prompt_focus', { promptId }),
  /** The clipboard's text, read natively (WebKitGTK refuses `navigator.clipboard.readText`). */
  clipboardReadText: () => call<string>('clipboard_read_text'),

  // terminals
  terminalOpen: async (hostId: string, cols: number, rows: number, onData: (d: Uint8Array) => void) =>
    call<string>('terminal_open', { hostId, cols, rows, onData: await byteChannel(onData) }),
  terminalOpenLocal: async (
    opts: { cols: number; rows: number; shell?: string | null; cwd?: string | null; command?: string | null },
    onData: (d: Uint8Array) => void,
  ) =>
    call<string>('terminal_open_local', {
      cols: opts.cols,
      rows: opts.rows,
      shell: opts.shell ?? null,
      cwd: opts.cwd ?? null,
      command: opts.command ?? null,
      onData: await byteChannel(onData),
    }),
  /** `user`: typed by the user (keeps auto-lock away); false for the terminal's own
   *  replies to the program (cursor reports, mouse, focus). */
  terminalWrite: (id: string, data: string, user = true) => call<void>('terminal_write', { id, data, user }),
  terminalPaste: (id: string, text: string, bracketed: boolean) => call<void>('terminal_paste', { id, text, bracketed }),
  terminalResize: (id: string, cols: number, rows: number) => call<void>('terminal_resize', { id, cols, rows }),
  terminalClose: (id: string) => call<void>('terminal_close', { id }),
  terminalsList: () => call<T.SessionInfo[]>('terminals_list'),
  shellsList: () => call<string[]>('shells_list'),

  // sftp
  sftpHome: (hostId: string) => call<string>('sftp_home', { hostId }),
  sftpList: (hostId: string, path: string) => call<T.DirListing>('sftp_list', { hostId, path }),
  sftpStat: (hostId: string, path: string) => call<T.FileEntry>('sftp_stat', { hostId, path }),
  sftpMkdir: (hostId: string, path: string) => call<void>('sftp_mkdir', { hostId, path }),
  sftpCreateFile: (hostId: string, path: string) => call<void>('sftp_create_file', { hostId, path }),
  sftpRename: (hostId: string, from: string, to: string) => call<void>('sftp_rename', { hostId, from, to }),
  sftpDelete: (hostId: string, paths: string[]) => call<void>('sftp_delete', { hostId, paths }),
  sftpChmod: (hostId: string, paths: string[], mode: number, recursive: boolean) => call<void>('sftp_chmod', { hostId, paths, mode, recursive }),
  sftpSymlink: (hostId: string, target: string, link: string) => call<void>('sftp_symlink', { hostId, target, link }),
  sftpReadText: (hostId: string, path: string, maxBytes?: number) => call<T.TextFile>('sftp_read_text', { hostId, path, maxBytes: maxBytes ?? null }),
  sftpReadBase64: (hostId: string, path: string) => call<string>('sftp_read_base64', { hostId, path }),
  /** `force` saves over a file that wasn't valid UTF-8 when it was read (it would change it). */
  sftpWriteText: (hostId: string, path: string, content: string, expectedMtime: number | null, sudo: boolean, force = false) =>
    call<number>('sftp_write_text', { hostId, path, content, expectedMtime, sudo, force }),
  sftpChecksum: (hostId: string, path: string) => call<string>('sftp_checksum', { hostId, path }),
  sftpCompress: (hostId: string, paths: string[], archive: string) => call<string>('sftp_compress', { hostId, paths, archive }),
  sftpExtract: (hostId: string, path: string) => call<void>('sftp_extract', { hostId, path }),
  sftpDu: (hostId: string, path: string) => call<number>('sftp_du', { hostId, path }),
  sftpSearch: (hostId: string, dir: string, pattern: string) => call<string[]>('sftp_search', { hostId, dir, pattern }),
  sftpOpenLocal: (hostId: string, path: string) => call<T.OpenLocal>('sftp_open_local', { hostId, path }),
  localHome: () => call<string>('local_home'),
  localList: (path: string) => call<T.DirListing>('local_list', { path }),
  localMkdir: (path: string) => call<void>('local_mkdir', { path }),
  localRename: (from: string, to: string) => call<void>('local_rename', { from, to }),
  /** Moves to the trash; fails (deleting nothing) when no trash exists unless `permanent`. */
  localTrash: (paths: string[], permanent = false) => call<boolean>('local_trash', { paths, permanent }),
  localCreateFile: (path: string) => call<void>('local_create_file', { path }),
  localCopy: (sources: string[], destDir: string) => call<number>('local_copy', { sources, destDir }),
  /** Writes a text file chosen by the user in a save dialog (UTF-8, owner-only). */
  localWriteText: (path: string, content: string) => call<void>('local_write_text', { path, content }),
  /** Smoke test hook (debug builds with WATERMELON_SMOKE=1, else null). `answers` are typed
   *  into the next prompt by the backend's smoke answerer. */
  devSmoke: (line: string | null = null, answers: string[] | null = null) => call<Record<string, string> | null>('dev_smoke', { line, answers }),

  // transfers
  transferStart: (request: T.TransferRequest) => call<string[]>('transfer_start', { request }),
  transfersList: () => call<T.TransferInfo[]>('transfers_list'),
  transferPause: (id: string) => call<void>('transfer_pause', { id }),
  transferResume: (id: string) => call<void>('transfer_resume', { id }),
  transferCancel: (id: string) => call<void>('transfer_cancel', { id }),
  transferRetry: (id: string) => call<string>('transfer_retry', { id }),
  transfersClear: () => call<void>('transfers_clear'),
  transfersPauseAll: () => call<void>('transfers_pause_all'),

  // tunnels
  tunnelsList: () => call<{ tunnels: T.Tunnel[]; statuses: T.TunnelStatus[] }>('tunnels_list'),
  tunnelSave: (tunnel: T.Tunnel) => call<T.Tunnel>('tunnel_save', { tunnel }),
  tunnelDelete: (id: string) => call<void>('tunnel_delete', { id }),
  tunnelStart: (id: string, allowPublic: boolean) => call<T.TunnelStatus>('tunnel_start', { id, allowPublic }),
  tunnelStop: (id: string) => call<void>('tunnel_stop', { id }),

  // stats
  serverStats: (hostId: string) => call<T.ServerStats>('server_stats', { hostId }),
  serviceAction: (hostId: string, name: string, action: 'start' | 'stop' | 'restart' | 'reload') =>
    call<string>('service_action', { hostId, name, action }),
  serviceLogs: (hostId: string, name: string) => call<string>('service_logs', { hostId, name }),

  // agents
  agentsList: () => call<T.AgentSession[]>('agents_list'),
  agentAttachImage: (data: string, ext: string) => call<string>('agent_attach_image', { data, ext }),
  projectRemember: (path: string, name?: string | null, pinned?: boolean | null) =>
    call<void>('project_remember', { path, name: name ?? null, pinned: pinned ?? null }),
  projectForget: (path: string) => call<void>('project_forget', { path }),

  // sync
  syncStatus: () => call<T.SyncStatus>('sync_status'),
  syncConfigure: (enabled: boolean, folder: string | null, what: T.SyncWhat | null) => call<T.SyncStatus>('sync_configure', { enabled, folder, what }),
  syncNow: () => call<T.MergeReport>('sync_now'),
  /** Shows the pairing code and confirms the new device in the secure window; resolves with its name. */
  syncPair: () => call<T.PairResult>('sync_pair'),
  /** The code is typed in the secure window, never here. */
  syncJoin: (folder: string) => call<T.MergeReport>('sync_join', { folder }),
  /** Deletes this device's encrypted file from the sync folder; false when there was none. */
  syncRemoveSnapshot: () => call<boolean>('sync_remove_snapshot'),
  /** Leaves the sync: deletes this device's files from the folder and forgets its membership. */
  syncLeave: () => call<void>('sync_leave'),
  /** `includeAdded`: also revoke the devices this one added (the default). */
  deviceRevoke: (id: string, includeAdded = true) => call<void>('device_revoke', { id, includeAdded }),
  deviceRename: (name: string) => call<void>('device_rename', { name }),

  // import / export
  importScan: () => call<T.ImportScan>('import_scan'),
  importApply: (selection: T.ImportSelection) => call<T.ImportReport>('import_apply', { selection }),
  hostsImportFile: (path: string) => call<T.ImportReport>('hosts_import_file', { path }),
  hostsExportFile: (path: string) => call<number>('hosts_export_file', { path }),
  backupExport: (path: string) => call<void>('backup_export', { path }),
  backupImport: (path: string) => call<T.ImportReport>('backup_import', { path }),
};

export type Api = typeof api;

// ------------------------------------------------------------------ native helpers

export async function pickFile(opts: { title?: string; directory?: boolean; save?: boolean; defaultPath?: string; filters?: { name: string; extensions: string[] }[] } = {}): Promise<string | null> {
  if (!isTauri) {
    const { store } = await import('./state.svelte');
    return (await store.ask({ title: opts.title ?? t('common.pick.path'), input: opts.defaultPath ?? '', placeholder: '/path/to/file', confirm: t('common.actions.ok') })) || null;
  }
  const dialog = await import('@tauri-apps/plugin-dialog');
  if (opts.save) {
    return (await dialog.save({ title: opts.title, defaultPath: opts.defaultPath, filters: opts.filters })) ?? null;
  }
  const r = await dialog.open({ title: opts.title, directory: opts.directory ?? false, multiple: false, defaultPath: opts.defaultPath, filters: opts.filters });
  return typeof r === 'string' ? r : null;
}

export async function pickFiles(opts: { title?: string; directory?: boolean } = {}): Promise<string[]> {
  if (!isTauri) {
    const { store } = await import('./state.svelte');
    const p = await store.ask({ title: opts.title ?? t('common.pick.paths'), message: t('common.pick.pathsHint'), input: '', confirm: t('common.actions.ok') });
    return p ? p.split(',').map((s) => s.trim()).filter(Boolean) : [];
  }
  const dialog = await import('@tauri-apps/plugin-dialog');
  const r = await dialog.open({ title: opts.title, directory: opts.directory ?? false, multiple: true });
  return Array.isArray(r) ? r : r ? [r] : [];
}

export async function openUrl(url: string): Promise<void> {
  if (!/^https?:\/\//i.test(url)) throw new Error('Only http(s) links can be opened');
  if (!isTauri) {
    window.open(url, '_blank', 'noopener');
    return;
  }
  const { openUrl: open } = await import('@tauri-apps/plugin-opener');
  await open(url);
}

export async function revealPath(path: string): Promise<void> {
  if (!isTauri) return;
  const { revealItemInDir } = await import('@tauri-apps/plugin-opener');
  await revealItemInDir(path);
}

/** Text for a notification: no controls (line breaks aside) and nothing that hides or
 *  reorders text (the shared list), at most `max` characters, cut between code points
 *  (half a surrogate pair is not valid UTF-8, and the notification would be dropped).
 *  Then escaped: servers render markup in the body (Plasma) and some in the title too
 *  (dunst with markup=full), and these carry server names and paths. */
function notifyText(s: string, max: number): string {
  const clean = Array.from(s.replace(UNSAFE, (c) => (c === '\n' ? c : '')).trim());
  const t = clean.length > max ? clean.slice(0, max - 1).join('') + '…' : clean.join('');
  return t.replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;');
}

/** A desktop notification, only while unlocked (it would show host names and paths over
 *  the lock screen). */
export async function notify(title: string, body: string): Promise<void> {
  const { store } = await import('./state.svelte');
  if (!store.unlocked) return;
  const t = notifyText(title, 120);
  const b = notifyText(body, 400);
  if (!isTauri) {
    console.info('[notify]', t, b);
    return;
  }
  const n = await import('@tauri-apps/plugin-notification');
  let ok = await n.isPermissionGranted();
  if (!ok) ok = (await n.requestPermission()) === 'granted';
  if (ok) n.sendNotification({ title: t, body: b });
}

export async function copyText(text: string): Promise<void> {
  await navigator.clipboard.writeText(text);
}
