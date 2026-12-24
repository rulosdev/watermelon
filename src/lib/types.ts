// Mirrors crates/wm-core/src/model.rs and events.rs (camelCase JSON).

export type Id = string;
export type Environment = 'production' | 'staging' | 'dev' | 'none';

export interface HostAuth {
  identityId: Id | null;
  keyId: Id | null;
  useAgent: boolean;
  usePassword: boolean;
  useKeyboardInteractive: boolean;
}

export interface EnvVar { name: string; value: string }

export interface Host {
  id: Id;
  label: string;
  address: string;
  port: number;
  user: string;
  folderId: Id | null;
  environment: Environment;
  color: string | null;
  tags: string[];
  /** Remote folders saved for quick access in Files. */
  bookmarks?: string[];
  notes: string;
  auth: HostAuth;
  jumpChain: Id[];
  agentForwarding: boolean;
  autoReconnect: boolean;
  tmuxSession: string | null;
  shellIntegration: boolean;
  startupCommand: string | null;
  envVars: EnvVar[];
  keepaliveSecs: number;
  compression: boolean;
  legacyAlgorithms: boolean;
  encoding: string;
  sftpStartDir: string | null;
  termTheme: string | null;
  favorite: boolean;
  archived: boolean;
  os: string | null;
  createdAt: number;
  updatedAt: number;
  lastUsed: number | null;
}

export interface FolderDefaults {
  user: string | null;
  port: number | null;
  identityId: Id | null;
  jumpChain: Id[] | null;
  environment: Environment | null;
  color: string | null;
}

export interface Folder {
  id: Id;
  name: string;
  parentId: Id | null;
  defaults: FolderDefaults;
  collapsed: boolean;
  updatedAt: number;
}

export interface Identity {
  id: Id;
  name: string;
  user: string | null;
  keyId: Id | null;
  useAgent: boolean;
  usePassword: boolean;
  updatedAt: number;
}

export interface KeyRecord {
  id: Id;
  name: string;
  algorithm: string;
  bits: number | null;
  comment: string;
  publicKey: string;
  fingerprint: string;
  hasPassphrase: boolean;
  sourcePath: string | null;
  createdAt: number;
  updatedAt: number;
}

export interface KeyInfo extends KeyRecord {
  label: string;
  randomart: string;
  usedByHosts: Id[];
  usedByIdentities: Id[];
  warnings: string[];
  inAgent: boolean;
}

export interface KnownHost {
  host: string;
  port: number;
  algorithm: string;
  fingerprint: string;
  publicKey: string;
  addedAt: number;
  source: string;
}

export interface Snippet {
  id: Id;
  name: string;
  command: string;
  description: string;
  tags: string[];
  updatedAt: number;
}

export type TunnelKind = 'local' | 'remote' | 'dynamic';

export interface Tunnel {
  id: Id;
  name: string;
  hostId: Id;
  kind: TunnelKind;
  bindAddress: string;
  bindPort: number;
  destHost: string;
  destPort: number;
  autoStart: boolean;
  updatedAt: number;
}

export interface TunnelStatus {
  id: Id;
  status: 'stopped' | 'starting' | 'running' | 'error';
  connections: number;
  bytesIn: number;
  bytesOut: number;
  error: string | null;
  boundPort: number | null;
}

export interface Workspace { id: Id; name: string; layout: unknown; updatedAt: number }

export interface DeviceInfo {
  id: Id;
  name: string;
  platform: string;
  appVersion: string;
  lastSeen: number;
  revoked: boolean;
  /** Short fingerprint of its sync keys ("ABCD-EFGH-JKMN"). */
  fingerprint: string;
  /** The device that added it to the sync, if known. */
  addedBy: Id | null;
  /** The sync key generation its latest file was written with (0: not seen yet). */
  epoch: number;
}

export interface TerminalSettings {
  fontFamily: string;
  fontSize: number;
  lineHeight: number;
  cursorStyle: 'block' | 'bar' | 'underline';
  cursorBlink: boolean;
  scrollback: number;
  copyOnSelect: boolean;
  theme: string;
  bell: 'visual' | 'sound' | 'none';
  renderer: 'auto' | 'webgl' | 'dom';
}

export interface SecuritySettings {
  autoLockMinutes: number;
  lockOnSleep: boolean;
  lockOnScreenLock: boolean;
  pasteWarning: 'always' | 'production' | 'never';
  osc52Write: 'ask' | 'allow' | 'deny';
  linkOpen: 'ask' | 'allow';
  pqKexFirst: boolean;
  legacyAlgorithms: boolean;
  agentForwardingDefault: boolean;
  checkUpdates: boolean;
  clearClipboardSeconds: number;
}

export interface TransferSettings {
  parallelFiles: number;
  verifyChecksum: boolean;
  conflictDefault: 'ask' | 'overwrite' | 'skip' | 'rename' | 'newer';
  bandwidthLimitKbps: number;
  keepAwake: boolean;
  exclude: string[];
  /** Downloads keep the server's execute bits (off: they never become executable). */
  keepExec: boolean;
}

export interface NotificationSettings {
  transferDone: boolean;
  disconnect: boolean;
  agentInput: boolean;
  agentDone: boolean;
  commandDone: boolean;
}

export interface SyncWhat {
  hosts: boolean;
  identities: boolean;
  keys: Id[];
  snippets: boolean;
  settings: boolean;
  history: boolean;
}

export interface SyncSettings {
  enabled: boolean;
  backend: string;
  folderPath: string | null;
  what: SyncWhat;
  lastSync: number | null;
}

export interface AgentProject { path: string; name: string; pinned: boolean; lastUsed: number }
export interface HighlightRule { pattern: string; color: string; enabled: boolean }

export interface Settings {
  accent: string;
  appearance: 'dark' | 'light' | 'system';
  /** 'system' follows the OS reduce-motion setting */
  motion: 'system' | 'full' | 'reduced';
  /** 'system' follows the OS language */
  language: 'system' | 'en' | 'es';
  terminal: TerminalSettings;
  security: SecuritySettings;
  transfers: TransferSettings;
  notifications: NotificationSettings;
  sync: SyncSettings;
  keybindings: Record<string, string>;
  agentProjects: AgentProject[];
  highlightRules: HighlightRule[];
  sidebarCollapsed: boolean;
  deviceId: string;
  deviceName: string;
  onboarded: boolean;
}

export interface Library {
  hosts: Host[];
  folders: Folder[];
  identities: Identity[];
  /** "host:<id>" / "identity:<id>" with a saved password */
  savedPasswords: string[];
}

export interface AppState {
  version: string;
  platform: string;
  vaultExists: boolean;
  unlocked: boolean;
  deviceName: string;
  dataDir: string;
  /** When the vault's recovery key was made; null when it has none. */
  recoveryKeyCreatedAt: number | null;
  /** That recovery key was made by an older version: replacing it finishes securing the vault. */
  recoveryLegacy?: boolean;
}

/** Where updates stand (src-tauri/src/updates.rs). */
export interface UpdateStatus {
  /** off: this copy isn't updated from here (a development build); ready: downloaded and
   *  verified, quitting or a restart installs it; available: a newer version to get from
   *  its page (installed from a .deb or .rpm). */
  state: 'off' | 'idle' | 'checking' | 'current' | 'downloading' | 'ready' | 'available' | 'failed';
  current: string;
  version: string | null;
  notes: string | null;
  url: string | null;
  error: string | null;
  checkedAt: number | null;
}

export interface ProfileInfo {
  id: string;
  name: string;
  active: boolean;
  vaultExists: boolean;
  createdAt: number;
  lastUsed: number;
}

export interface FileEntry {
  /** Raw name as the server has it; use it for every operation. */
  name: string;
  /** Escaped form for display, set only when the raw name has control or bidi characters. */
  displayName?: string | null;
  kind: 'file' | 'dir' | 'symlink' | 'other';
  size: number;
  mtime: number;
  permissions: number;
  permString: string;
  owner: string;
  group: string;
  linkTarget: string | null;
  suspiciousName: boolean;
  targetIsDir: boolean;
}

export interface DirListing { path: string; entries: FileEntry[] }

/** What "Open with local app" did. */
export interface OpenLocal {
  /** The private local copy handed to the desktop; null when it was refused. */
  path: string | null;
  /** The file's type as the desktop sees it. */
  mime: string;
  /** Why it wasn't opened (programs, scripts, other types): offer a download instead. */
  refused: string | null;
}

export interface TextFile {
  path: string;
  content: string;
  size: number;
  mtime: number;
  binary: boolean;
  truncated: boolean;
  permissions: number;
  /** The bytes weren't valid UTF-8; saving would change the file. */
  lossy?: boolean;
}

export interface ConnectionDetails {
  hostId: Id;
  serverVersion: string;
  kex: string;
  cipher: string;
  mac: string;
  hostKeyAlgorithm: string;
  hostKeyFingerprint: string;
  user: string;
  /** Measured by a connection test; live connections report theirs in `store.latency`. */
  latencyMs: number | null;
  connectedAt: number;
  via: string[];
}

export interface SessionInfo {
  id: string;
  kind: 'remote' | 'local';
  hostId: Id | null;
  title: string;
  cwd: string | null;
  pid: number | null;
  shell: string | null;
  startedAt: number;
}

export type TransferState = 'queued' | 'running' | 'paused' | 'done' | 'failed' | 'cancelled';

export interface TransferInfo {
  id: string;
  hostId: Id;
  hostLabel: string;
  direction: 'upload' | 'download' | 'remote';
  name: string;
  source: string;
  dest: string;
  destHostId?: Id | null;
  destHostLabel?: string | null;
  state: TransferState;
  bytesDone: number;
  bytesTotal: number;
  filesDone: number;
  filesTotal: number;
  speedBps: number;
  etaSecs: number | null;
  error: string | null;
  startedAt: number | null;
  finishedAt: number | null;
  checksumOk: boolean | null;
  attempts: number;
}

export interface TransferRequest {
  hostId: Id;
  direction: 'upload' | 'download' | 'remote';
  sources: string[];
  destDir: string;
  destHostId?: Id | null;
  conflict?: 'ask' | 'overwrite' | 'skip' | 'rename' | 'newer' | null;
}

export interface AgentSession {
  sessionId: string;
  kind: string;
  displayName: string;
  state: 'working' | 'waiting' | 'finished' | 'idle';
  cwd: string | null;
  pid: number;
  cpuPercent: number;
  memoryBytes: number;
  startedAt: number;
  lastActivity: number;
  title: string | null;
}

export interface HostKeyPrompt {
  promptId: string;
  hostId: Id | null;
  host: string;
  port: number;
  algorithm: string;
  fingerprint: string;
  randomart: string;
  /** 'newType': a known server offered a key type that isn't saved yet (its saved keys are in `known`). */
  kind: 'new' | 'newType' | 'changed';
  known?: { algorithm: string; fingerprint: string }[];
  savedAlgorithm: string | null;
  savedFingerprint: string | null;
  savedAt: number | null;
}

/** Keys the UI translates the core's text by, per field ("title", "message", "error",
 *  "choice.<id>", "field.<n>"…); see crates/wm-core/src/texts.rs and coreText(). */
export type CoreTexts = Record<string, { key: string; args?: Record<string, string> }>;

export interface PromptField { label: string; echo: boolean }

export interface AuthPrompt {
  promptId: string;
  kind: 'password' | 'passphrase' | 'keyboardInteractive' | 'newPassphrase' | 'sudo' | 'backupPassword';
  title: string;
  host: string | null;
  user: string | null;
  keyName: string | null;
  instructions: string;
  fields: PromptField[];
  canRemember: boolean;
  error: string | null;
  /** Text the server chose (keyboard-interactive), already cleaned; shown as coming from the server. */
  serverMessage?: string | null;
  tr?: CoreTexts;
}

export interface Choice { id: string; label: string; primary: boolean; danger: boolean }

export interface ChoicePrompt {
  promptId: string;
  title: string;
  message: string;
  choices: Choice[];
  defaultChoice: string;
  /** A trust decision, asked in the secure prompt window: the main window can't answer it. */
  secure?: boolean;
  tr?: CoreTexts;
}

/** The vault's own questions, in the secure prompt window. The answers are, in order:
 *  unlock/confirm: the master password; create: the new password twice; change: current,
 *  new, new; recover: recovery key, new, new. */
export type VaultPromptKind = 'unlock' | 'create' | 'change' | 'recover' | 'confirm';
export interface VaultPrompt { promptId: string; kind: VaultPromptKind; title: string; message: string; profile: string | null; error: string | null; tr?: CoreTexts }
export interface TextView { promptId: string; title: string; message: string; label: string; placeholder: string; secret: boolean; tr?: CoreTexts }
export interface SecretShown { promptId: string; title: string; message: string; secret: string; qrSvg: string | null; ackLabel: string | null; tr?: CoreTexts }
/** What a prompt window shows (prompt_get). Only prompt windows can read it. */
export type PromptView =
  | ({ type: 'auth' } & AuthPrompt)
  | ({ type: 'vault' } & VaultPrompt)
  | ({ type: 'text' } & TextView)
  | ({ type: 'secret' } & SecretShown)
  | ({ type: 'hostKey' } & HostKeyPrompt)
  | ({ type: 'choice' } & ChoicePrompt);
/** What the main window learns about a vault, text or secret prompt: never the secret. */
export interface PromptNotice { promptId: string; kind: VaultPromptKind | 'text' | 'secret'; title: string; tr?: CoreTexts }
/** A prompt open in a secure window, for the main window's "answer in the Watermelon window" notes. */
export interface PendingPrompt {
  promptId: string;
  kind: string;
  title: string;
  /** Host-key prompts: the host record it is for, when there is one. */
  hostId?: string | null;
  /** Host-key and login prompts: the "address:port" connected to. */
  target?: string | null;
  /** The core's key for `title` (shown translated with `coreText`). */
  tr?: CoreTexts[string] | null;
  /** A title of this app's own, translated when shown (host-key notes). */
  titleKey?: { key: string; args?: Record<string, string> } | null;
}

export type ConnState = 'connecting' | 'authenticating' | 'connected' | 'reconnecting' | 'disconnected' | 'failed';

export type WmEvent =
  | { type: 'connectionState'; hostId: Id; state: ConnState; message: string | null }
  | { type: 'latency'; hostId: Id; latencyMs: number | null }
  | ({ type: 'hostKeyPrompt' } & HostKeyPrompt)
  | ({ type: 'authPrompt' } & AuthPrompt)
  | ({ type: 'choicePrompt' } & ChoicePrompt)
  | ({ type: 'securePrompt' } & PromptNotice)
  | { type: 'promptClosed'; promptId: string }
  | ({ type: 'transfer' } & TransferInfo)
  | ({ type: 'tunnel' } & TunnelStatus)
  | { type: 'terminalExit'; sessionId: string; code: number | null; reason: string }
  | { type: 'terminalLog'; sessionId: string; path: string | null }
  | { type: 'terminalState'; sessionId: string; state: ConnState }
  | { type: 'agentSessions'; sessions: AgentSession[] }
  | { type: 'vaultLocked' }
  | { type: 'libraryChanged' }
  | { type: 'notify'; title: string; body: string; kind: string; tr?: CoreTexts };

export interface RunResult {
  hostId: Id;
  label: string;
  exitCode: number | null;
  stdout: string;
  stderr: string;
  durationMs: number;
  error: string | null;
}

export interface RotateStep { hostId: Id; label: string; installed: boolean; verified: boolean; oldRemoved: boolean; error: string | null }
export interface RotateReport { newKeyId: Id; steps: RotateStep[] }

export interface FoundKey { path: string; algorithm: string; fingerprint: string; comment: string; encrypted: boolean; publicKey: string | null }

export interface Disk { mount: string; fs: string; size: number; used: number }
export interface Process { pid: number; user: string; cpu: number; mem: number; command: string }
export interface Service { name: string; state: string; sub: string; description: string }
export interface ServerStats {
  osName: string;
  osId: string;
  kernel: string;
  hostname: string;
  uptimeSecs: number;
  cores: number;
  cpuPercent: number | null;
  load: [number, number, number];
  memTotal: number;
  memUsed: number;
  swapTotal: number;
  swapUsed: number;
  disks: Disk[];
  netRxBps: number | null;
  netTxBps: number | null;
  processes: Process[];
  services: Service[];
  sampledAt: number;
}

export interface SyncStatus {
  settings: SyncSettings;
  devices: DeviceInfo[];
  thisDevice: string;
  /** This device belongs to a sync group. */
  hasKey: boolean;
  /** Another device revoked this one: it doesn't sync until it leaves and joins again. */
  removed: boolean;
  /** The name of the device that did. */
  removedBy: string | null;
  /** This device's fingerprint ("ABCD-EFGH-JKMN"). */
  fingerprint: string | null;
  /** The sync key generation this device has; a device with a lower `epoch` hasn't picked up the latest key yet. */
  epoch: number;
  /** This device knows of a newer key it doesn't have yet, so it shares nothing for now. */
  waiting: boolean;
}
/** `addedBy`: the device whose own roster vouches for it; `via`: the device this one heard of it from, when that's another. */
export interface NewDevice { id: Id; name: string; fingerprint: string; addedBy: string | null; via: string | null }
export interface MergeReport {
  added: number;
  updated: number;
  deleted: number;
  /** Anything changed at all (saved passwords and history included). */
  changed?: boolean;
  devices: DeviceInfo[];
  /** Sync files that were skipped (see `warning`). */
  unreadable?: number;
  warning?: string | null;
  /** Devices this sync learned about from another device (also announced in a notice). */
  newDevices?: NewDevice[];
}
export interface PairResult { name: string }

export interface SourceScan { source: string; path: string | null; found: boolean; count: number; detail: string }
export interface ForwardSpec { bindAddress: string; bindPort: number; destHost: string; destPort: number }
export interface SshConfigHost {
  alias: string;
  hostname: string;
  user: string | null;
  port: number | null;
  identityFiles: string[];
  proxyJump: string[];
  localForwards: ForwardSpec[];
  remoteForwards: ForwardSpec[];
  dynamicForwards: ForwardSpec[];
  forwardAgent: boolean | null;
  identitiesOnly: boolean | null;
  /** A ProxyCommand applies (Watermelon doesn't run it). */
  proxyCommand: boolean;
  /** A Match block that isn't evaluated may send it through a proxy. */
  proxyInMatch: boolean;
  unsupported: string[];
}
export interface ImportScan { sources: SourceScan[]; sshConfigHosts: SshConfigHost[]; keys: FoundKey[]; unsupportedOptions: string[] }
export interface ImportSelection { sshConfigAliases: string[]; knownHosts: boolean; keyPaths: string[]; putty: boolean; filezilla: boolean }
/** `skipped`: records left out, with the reason. `notes`: what changed on the way in. */
export interface ImportReport { hostsAdded: number; keysAdded: number; knownHostsAdded: number; skipped: string[]; notes: string[] }

/** `detail`: the variable part of the message (a server's or the system's own words), for
 *  kinds whose text the UI translates. */
export interface WmError { kind: string; message: string; detail?: string | null }
