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
  ligatures: boolean;
  renderer: 'auto' | 'webgl' | 'dom';
}

export interface SecuritySettings {
  autoLockMinutes: number;
  lockOnSleep: boolean;
  pasteWarning: 'always' | 'production' | 'never';
  osc52Write: 'ask' | 'allow' | 'deny';
  linkOpen: 'ask' | 'allow';
  pqKexFirst: boolean;
  legacyAlgorithms: boolean;
  agentForwardingDefault: boolean;
  checkUpdates: boolean;
  crashReports: 'ask' | 'never';
  clearClipboardSeconds: number;
}

export interface TransferSettings {
  parallelFiles: number;
  verifyChecksum: boolean;
  conflictDefault: 'ask' | 'overwrite' | 'skip' | 'rename' | 'newer';
  bandwidthLimitKbps: number;
  keepAwake: boolean;
  exclude: string[];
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
  language: 'en' | 'es';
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
}

export interface Choice { id: string; label: string; primary: boolean; danger: boolean }

export interface ChoicePrompt {
  promptId: string;
  title: string;
  message: string;
  choices: Choice[];
  defaultChoice: string;
}

export type ConnState = 'connecting' | 'authenticating' | 'connected' | 'reconnecting' | 'disconnected' | 'failed';

export type WmEvent =
  | { type: 'connectionState'; hostId: Id; state: ConnState; message: string | null }
  | ({ type: 'hostKeyPrompt' } & HostKeyPrompt)
  | ({ type: 'authPrompt' } & AuthPrompt)
  | ({ type: 'choicePrompt' } & ChoicePrompt)
  | { type: 'promptClosed'; promptId: string }
  | ({ type: 'transfer' } & TransferInfo)
  | ({ type: 'tunnel' } & TunnelStatus)
  | { type: 'terminalExit'; sessionId: string; code: number | null; reason: string }
  | { type: 'terminalLog'; sessionId: string; path: string | null }
  | { type: 'terminalState'; sessionId: string; state: ConnState }
  | { type: 'agentSessions'; sessions: AgentSession[] }
  | { type: 'vaultLocked' }
  | { type: 'libraryChanged' }
  | { type: 'notify'; title: string; body: string; kind: string };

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

export interface SyncStatus { settings: SyncSettings; devices: DeviceInfo[]; thisDevice: string; hasKey: boolean }
export interface MergeReport {
  added: number;
  updated: number;
  deleted: number;
  devices: DeviceInfo[];
  /** Snapshots this device couldn't read (e.g. written with an older key) and skipped. */
  unreadable?: number;
  warning?: string | null;
}
export interface Pairing { code: string; confirmation: string; qrSvg: string }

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
  unsupported: string[];
}
export interface ImportScan { sources: SourceScan[]; sshConfigHosts: SshConfigHost[]; keys: FoundKey[]; unsupportedOptions: string[] }
export interface ImportSelection { sshConfigAliases: string[]; knownHosts: boolean; keyPaths: string[]; putty: boolean; filezilla: boolean }
export interface ImportReport { hostsAdded: number; keysAdded: number; knownHostsAdded: number; skipped: string[] }

export interface WmError { kind: string; message: string }
