// In-memory backend used when the UI runs in a normal browser (development, screenshots).
// It mimics the Rust commands closely enough to exercise every screen.

import type * as T from './types';

type Handler = (e: T.WmEvent) => void;
const listeners = new Set<Handler>();
const emit = (e: T.WmEvent) => setTimeout(() => listeners.forEach((l) => l(e)), 0);

export function mockListen(h: Handler): () => void {
  listeners.add(h);
  return () => listeners.delete(h);
}

const now = Date.now();
const id = () => Math.random().toString(36).slice(2, 10) + Math.random().toString(36).slice(2, 10);

const baseHost = (over: Partial<T.Host>): T.Host => ({
  id: id(), label: '', address: '', port: 22, user: 'deploy', folderId: null, environment: 'none', color: null, tags: [], notes: '',
  auth: { identityId: null, keyId: null, useAgent: true, usePassword: true, useKeyboardInteractive: true },
  jumpChain: [], agentForwarding: false, autoReconnect: true, tmuxSession: null, shellIntegration: false, startupCommand: null,
  envVars: [], keepaliveSecs: 30, compression: false, legacyAlgorithms: false, encoding: 'utf-8', sftpStartDir: null, termTheme: null,
  favorite: false, archived: false, os: 'ubuntu', createdAt: now, updatedAt: now, lastUsed: null, ...over,
});

const folders: T.Folder[] = [
  { id: 'f-prod', name: 'Production', parentId: null, defaults: { user: 'deploy', port: null, identityId: null, jumpChain: null, environment: 'production', color: null }, collapsed: false, updatedAt: now },
  { id: 'f-stg', name: 'Staging', parentId: null, defaults: { user: null, port: null, identityId: null, jumpChain: null, environment: 'staging', color: null }, collapsed: false, updatedAt: now },
  { id: 'f-home', name: 'Homelab', parentId: null, defaults: { user: 'pi', port: null, identityId: null, jumpChain: null, environment: null, color: null }, collapsed: true, updatedAt: now },
];

const keys: T.KeyInfo[] = [
  { id: 'k-work', name: 'work-ed25519', algorithm: 'ssh-ed25519', bits: 256, comment: 'deploy@workstation', publicKey: 'ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIGm2xQe4mVb8sKx2nH7pLd0cZr5tJw9yUa3fGi6oNk1M deploy@workstation', fingerprint: 'SHA256:Qe4mVb8sKx2nH7pLd0cZr5tJw9yUa3fGi6oNk1MvXs', hasPassphrase: true, sourcePath: null, createdAt: now - 86400000 * 260, updatedAt: now,
    label: 'Ed25519', randomart: '+--[ED25519 256]--+\n|        ..o+B*=o |\n|       . o.*=O+  |\n|        o =.B.o  |\n|       . = *.E   |\n|        S + o .  |\n|       . = .     |\n|        o o      |\n|       . +       |\n|        o.       |\n+----[SHA256]-----+', usedByHosts: [], usedByIdentities: [], warnings: [], inAgent: true },
  { id: 'k-yubi', name: 'yubikey-sk', algorithm: 'sk-ssh-ed25519@openssh.com', bits: 256, comment: 'yubikey', publicKey: 'sk-ssh-ed25519@openssh.com AAAAGnNrLXNzaC1lZDI1NTE5QG9wZW5zc2guY29t yubikey', fingerprint: 'SHA256:7Hq2LmZ0c9VbTnR3wXyA5kPfE8sDg1uJo4iQ6hWtYc', hasPassphrase: false, sourcePath: null, createdAt: now - 86400000 * 300, updatedAt: now,
    label: 'Ed25519 · FIDO2', randomart: '+--[ED25519 256]--+\n|                 |\n|      .          |\n|     o o         |\n|    . = S        |\n|     + B o       |\n|    o.*.B .      |\n|   ..+*X+=       |\n|    oE**OB.      |\n+----[SHA256]-----+', usedByHosts: [], usedByIdentities: [], warnings: [], inAgent: false },
  { id: 'k-legacy', name: 'legacy-rsa', algorithm: 'ssh-rsa', bits: 2048, comment: 'old laptop', publicKey: 'ssh-rsa AAAAB3NzaC1yc2EAAAADAQABAAABAQC old laptop', fingerprint: 'SHA256:pX9aK3dN7wQe2LrT5yUv8bHn1mZc4sFg6jDk0oPiRtE', hasPassphrase: true, sourcePath: '/home/you/.ssh/id_rsa', createdAt: now - 86400000 * 2000, updatedAt: now,
    label: 'RSA 2048', randomart: '+---[RSA 2048]----+\n|    .o.          |\n|   .  o .        |\n|  .  . o .       |\n| .    . S        |\n|  . . .o.        |\n| . o oo=.        |\n|  =.*=X+.        |\n| ..=BO%E.        |\n+----[SHA256]-----+', usedByHosts: [], usedByIdentities: [], warnings: ['weak'], inAgent: false },
  { id: 'k-ci', name: 'deploy-ci', algorithm: 'ecdsa-sha2-nistp256', bits: 256, comment: 'ci', publicKey: 'ecdsa-sha2-nistp256 AAAAE2VjZHNhLXNoYTItbmlzdHAyNTY ci', fingerprint: 'SHA256:Wm3xQ8n0vK2cJp7TzR4eYbL1uHs9aDf6gEi5oN2f2Lk', hasPassphrase: false, sourcePath: null, createdAt: now - 86400000 * 100, updatedAt: now,
    label: 'ECDSA P-256', randomart: '+---[ECDSA 256]---+\n|        .        |\n|       o .       |\n|      . = .      |\n|     . = S       |\n|    . o O o      |\n|     o.@.B .     |\n|    ..O*X+=      |\n|    oE**OB.      |\n+----[SHA256]-----+', usedByHosts: [], usedByIdentities: [], warnings: ['noPassphrase'], inAgent: false },
];

const hosts: T.Host[] = [
  baseHost({ id: 'h-api1', label: 'prod-api-01', address: '10.0.4.11', folderId: 'f-prod', favorite: true, tags: ['api', 'eu-west'], auth: { identityId: null, keyId: 'k-work', useAgent: true, usePassword: false, useKeyboardInteractive: true }, lastUsed: now - 60000, tmuxSession: 'main' }),
  baseHost({ id: 'h-api2', label: 'prod-api-02', address: '10.0.4.12', folderId: 'f-prod', auth: { identityId: null, keyId: 'k-work', useAgent: true, usePassword: false, useKeyboardInteractive: true }, lastUsed: now - 7200000 }),
  baseHost({ id: 'h-db1', label: 'prod-db-01', address: '10.0.4.20', user: 'postgres', folderId: 'f-prod', os: 'debian', auth: { identityId: null, keyId: 'k-yubi', useAgent: true, usePassword: false, useKeyboardInteractive: true }, lastUsed: now - 18000000 }),
  baseHost({ id: 'h-proxy', label: 'edge-proxy-fra', address: 'fra.example.net', user: 'admin', folderId: 'f-prod', os: 'rocky', lastUsed: now - 86400000 }),
  baseHost({ id: 'h-stgweb', label: 'staging-web', address: '10.0.8.5', user: 'root', folderId: 'f-stg', os: 'alpine', lastUsed: now - 720000 }),
  baseHost({ id: 'h-stgdb', label: 'staging-db', address: '10.0.8.9', user: 'postgres', folderId: 'f-stg', os: 'debian', lastUsed: now - 86400000 * 3 }),
  baseHost({ id: 'h-nas', label: 'homelab-nas', address: '192.168.1.40', user: 'pi', folderId: 'f-home', favorite: true, os: 'debian', lastUsed: now - 86400000 }),
  baseHost({ id: 'h-pihole', label: 'pihole', address: '192.168.1.2', user: 'pi', folderId: 'f-home', os: 'raspbian', lastUsed: now - 86400000 * 4 }),
  baseHost({ id: 'h-runner', label: 'build-runner', address: '192.168.1.60', user: 'ci', folderId: 'f-home', auth: { identityId: null, keyId: 'k-ci', useAgent: false, usePassword: false, useKeyboardInteractive: false }, lastUsed: now - 86400000 * 7 }),
];
for (const k of keys) k.usedByHosts = hosts.filter((h) => h.auth.keyId === k.id).map((h) => h.id);

let mockWorkspaces: T.Workspace[] = [];

const db = {
  unlocked: false,
  vaultExists: true,
  history: {} as Record<string, string[]>,
  trash: {} as Record<string, T.Host[]>,
  recoveryKey: '' as string,
  recoveryAt: null as number | null,
  profiles: [
    { id: 'default', name: 'Personal', active: true, vaultExists: true, createdAt: now - 86400000 * 40, lastUsed: now },
    { id: 'p-work', name: 'Work', active: false, vaultExists: true, createdAt: now - 86400000 * 9, lastUsed: now - 86400000 },
  ] as T.ProfileInfo[],
  settings: null as T.Settings | null,
  library: { hosts, folders, identities: [{ id: 'i-ops', name: 'ops', user: 'ops', keyId: 'k-work', useAgent: true, usePassword: false, updatedAt: now }], savedPasswords: ['host:h-stgweb'] } as T.Library,
  keys,
  snippets: [
    { id: 's1', name: 'Restart service', command: 'sudo systemctl restart {{service}} && systemctl is-active {{service}}', description: 'Restart a systemd unit and check it', tags: ['systemd', 'ops'], updatedAt: now },
    { id: 's2', name: 'Tail API logs', command: 'journalctl -u api -f -n 100', description: '', tags: ['logs'], updatedAt: now },
    { id: 's3', name: 'Deploy release', command: 'cd /srv/api && ./deploy.sh {{version}}', description: '', tags: ['deploy'], updatedAt: now },
    { id: 's4', name: 'Disk usage', command: 'df -h / && du -sh /var/log', description: '', tags: [], updatedAt: now },
    { id: 's5', name: 'Update packages', command: 'sudo apt update && apt list --upgradable', description: '', tags: ['apt'], updatedAt: now },
  ] as T.Snippet[],
  tunnels: [
    { id: 't1', name: 'Prod Postgres', hostId: 'h-db1', kind: 'local', bindAddress: '127.0.0.1', bindPort: 5432, destHost: 'localhost', destPort: 5432, autoStart: true, updatedAt: now },
    { id: 't2', name: 'Grafana', hostId: 'h-nas', kind: 'local', bindAddress: '127.0.0.1', bindPort: 3000, destHost: 'localhost', destPort: 3000, autoStart: true, updatedAt: now },
    { id: 't3', name: 'SOCKS via edge', hostId: 'h-proxy', kind: 'dynamic', bindAddress: '127.0.0.1', bindPort: 1080, destHost: '', destPort: 0, autoStart: false, updatedAt: now },
    { id: 't4', name: 'Webhook dev', hostId: 'h-api1', kind: 'remote', bindAddress: '0.0.0.0', bindPort: 9000, destHost: 'localhost', destPort: 8080, autoStart: false, updatedAt: now },
  ] as T.Tunnel[],
  statuses: {
    t1: { id: 't1', status: 'running', connections: 2, bytesIn: 14_200_000, bytesOut: 2_100_000, error: null, boundPort: 5432 },
    t2: { id: 't2', status: 'running', connections: 0, bytesIn: 0, bytesOut: 0, error: null, boundPort: 3000 },
  } as Record<string, T.TunnelStatus>,
  transfers: [
    { id: 'x1', hostId: 'h-api1', hostLabel: 'prod-api-01', direction: 'upload', name: 'dist.tar.gz', source: '/home/you/projects/api/dist.tar.gz', dest: '/srv/api/releases', state: 'running', bytesDone: 35_600_000, bytesTotal: 48_000_000, filesDone: 0, filesTotal: 1, speedBps: 141_000_000, etaSecs: 1, error: null, startedAt: now - 2000, finishedAt: null, checksumOk: null, attempts: 1 },
    { id: 'x2', hostId: 'h-api1', hostLabel: 'prod-api-01', direction: 'download', name: 'backup-2026-11-24.tar.gz', source: '/srv/api/backup-2026-11-24.tar.gz', dest: '/home/you/Downloads', state: 'running', bytesDone: 800_000_000, bytesTotal: 1_290_000_000, filesDone: 0, filesTotal: 1, speedBps: 84_200_000, etaSecs: 9, error: null, startedAt: now - 9000, finishedAt: null, checksumOk: null, attempts: 1 },
    { id: 'x3', hostId: 'h-stgweb', hostLabel: 'staging-web', direction: 'download', name: 'logs', source: '/var/log/app', dest: '/home/you/Downloads', state: 'failed', bytesDone: 12_000_000, bytesTotal: 31_000_000, filesDone: 120, filesTotal: 312, speedBps: 0, etaSecs: null, error: 'Connection lost — retry 2/4', startedAt: now - 60000, finishedAt: now - 30000, checksumOk: null, attempts: 2 },
    { id: 'x4', hostId: 'h-api1', hostLabel: 'prod-api-01', direction: 'upload', name: 'docker-compose.yml', source: '/home/you/projects/api/docker-compose.yml', dest: '/srv/api', state: 'done', bytesDone: 2400, bytesTotal: 2400, filesDone: 1, filesTotal: 1, speedBps: 0, etaSecs: null, error: null, startedAt: now - 120000, finishedAt: now - 119900, checksumOk: true, attempts: 1 },
  ] as T.TransferInfo[],
  knownHosts: [
    { host: '10.0.4.11', port: 22, algorithm: 'ssh-ed25519', fingerprint: 'SHA256:7Hq2LmZ0c9VbTnR3wXyA5kPfE8sDg1uJo4iQ6hWtYcM', publicKey: 'AAAA', addedAt: now - 86400000 * 200, source: 'watermelon' },
    { host: '192.168.1.40', port: 22, algorithm: 'ecdsa-sha2-nistp256', fingerprint: 'SHA256:pX9aK3dN7wQe2LrT5yUv8bHn1mZc4sFg6jDk0oPiRtE', publicKey: 'AAAA', addedAt: now - 86400000 * 20, source: 'known_hosts' },
  ] as T.KnownHost[],
  devices: [
    { id: 'dev-this', name: 'workstation', platform: 'linux', appVersion: '0.1.0', lastSeen: now, revoked: false, fingerprint: 'K7QD-4ZMX-8RTA', addedBy: null, epoch: 3 },
    { id: 'dev-win', name: 'Desktop', platform: 'windows', appVersion: '0.1.0', lastSeen: now - 120000, revoked: false, fingerprint: 'P2WN-6HCE-0YBG', addedBy: 'dev-this', epoch: 3 },
    { id: 'dev-old', name: 'Old laptop', platform: 'macos', appVersion: '0.0.9', lastSeen: now - 86400000 * 41, revoked: false, fingerprint: 'M5JX-T1QV-9DKS', addedBy: 'dev-win', epoch: 2 },
  ] as T.DeviceInfo[],
};

function defaultSettings(): T.Settings {
  return {
    accent: '#C41E3A', appearance: 'dark', motion: 'system', language: 'system',
    terminal: { fontFamily: 'JetBrains Mono, Cascadia Code, Fira Code, DejaVu Sans Mono, monospace', fontSize: 13, lineHeight: 1.25, cursorStyle: 'block', cursorBlink: true, scrollback: 10000, copyOnSelect: false, theme: 'watermelon', bell: 'visual', renderer: 'auto' },
    security: { autoLockMinutes: 15, lockOnSleep: true, lockOnScreenLock: true, pasteWarning: 'always', osc52Write: 'ask', linkOpen: 'ask', pqKexFirst: true, legacyAlgorithms: false, agentForwardingDefault: false, checkUpdates: true, clearClipboardSeconds: 30 },
    transfers: { parallelFiles: 4, verifyChecksum: false, conflictDefault: 'ask', bandwidthLimitKbps: 0, keepAwake: true, exclude: ['.git', 'node_modules'], keepExec: false },
    notifications: { transferDone: true, disconnect: true, agentInput: true, agentDone: true, commandDone: false },
    sync: { enabled: true, backend: 'folder', folderPath: '/home/you/Syncthing/watermelon', what: { hosts: true, identities: true, keys: ['k-work'], snippets: true, settings: true, history: false }, lastSync: now - 120000 },
    keybindings: {},
    agentProjects: [
      { path: '/home/you/projects/api', name: 'api', pinned: true, lastUsed: now },
      { path: '/home/you/projects/infra', name: 'infra', pinned: true, lastUsed: now - 3600000 },
      { path: '/home/you/projects/docs', name: 'docs', pinned: false, lastUsed: now - 7200000 },
    ],
    highlightRules: [
      { pattern: '\\b(ERROR|FATAL|CRITICAL|FAIL(ED)?)\\b', color: '#ff7b72', enabled: true },
      { pattern: '\\b(WARN(ING)?)\\b', color: '#e3b341', enabled: true },
    ],
    sidebarCollapsed: false, deviceId: 'dev-this', deviceName: 'workstation', onboarded: true,
  };
}
db.settings = defaultSettings();

const REMOTE: T.FileEntry[] = [
  ['dir', 'releases', 0, 'drwxr-xr-x'], ['dir', 'shared', 0, 'drwxr-xr-x'], ['dir', 'logs', 0, 'drwxr-x---'], ['dir', 'config', 0, 'drwxr-x---'],
  ['file', 'docker-compose.yml', 2400, '-rw-r--r--'], ['file', 'deploy.sh', 3100, '-rwxr-xr-x'], ['file', 'backup-2026-11-24.tar.gz', 1_290_000_000, '-rw-r--r--'],
  ['file', 'README.md', 4000, '-rw-r--r--'], ['file', '.env', 1200, '-rw-------'], ['symlink', 'current', 10, 'lrwxrwxrwx'],
].map(([kind, name, size, perm]) => ({ name: name as string, kind: kind as T.FileEntry['kind'], size: size as number, mtime: Math.floor(now / 1000) - Math.floor(Math.random() * 400000), permissions: 0o644, permString: perm as string, owner: 'deploy', group: 'deploy', linkTarget: kind === 'symlink' ? 'releases/2026-11-24' : null, suspiciousName: false, targetIsDir: kind === 'symlink' }));

const LOCAL: T.FileEntry[] = [
  ['dir', 'src', 0], ['dir', 'target', 0], ['dir', 'migrations', 0], ['file', 'Cargo.toml', 1100], ['file', 'Cargo.lock', 86000],
  ['file', 'dist.tar.gz', 48_000_000], ['file', 'deploy.sh', 3100], ['file', 'README.md', 4000], ['file', '.gitignore', 212],
].map(([kind, name, size]) => ({ name: name as string, kind: kind as T.FileEntry['kind'], size: size as number, mtime: Math.floor(now / 1000) - Math.floor(Math.random() * 400000), permissions: 0o644, permString: kind === 'dir' ? 'drwxr-xr-x' : '-rw-r--r--', owner: '1000', group: '1000', linkTarget: null, suspiciousName: false, targetIsDir: false }));

const files: Record<string, string> = {
  '/etc/nginx/sites-available/api.conf': 'server {\n    listen 443 ssl;\n    http2 on;\n    server_name api.example.com;\n\n    # Rate limit login attempts\n    limit_req zone=login burst=10 nodelay;\n\n    location / {\n        proxy_pass http://127.0.0.1:8080;\n        proxy_set_header Host $host;\n    }\n}\n',
};

// ------------------------------------------------------------------ terminals

interface MockTerm { onData: (d: Uint8Array) => void; host: string; line: string; user: string; home: string; cwd: string; fullscreen?: boolean }
const terms = new Map<string, MockTerm>();
const enc = new TextEncoder();
type OnData = (d: Uint8Array) => void;

/** The channel travels with its own call, so terminals opened at the same time never swap output. */
export function mockChannel(onData: OnData): unknown {
  return { __mockChannel: onData };
}

function channelOf(arg: unknown): OnData {
  return (arg as { __mockChannel?: OnData } | null)?.__mockChannel ?? (() => {});
}

function prompt(t: MockTerm) {
  const shown = t.cwd === t.home ? '~' : t.cwd.startsWith(t.home + '/') ? '~' + t.cwd.slice(t.home.length) : t.cwd;
  // OSC 7 reports the folder, like the shell hook the real app installs
  return `\x1b]7;file://${t.host}${encodeURI(t.cwd)}\x07\x1b[1;32m${t.user}@${t.host}\x1b[0m:\x1b[34m${shown}\x1b[0m$ `;
}

function resolveCd(t: MockTerm, arg: string): string {
  arg = arg.replace(/^--\s*/, '').replace(/^'(.*)'$/, '$1');
  if (!arg || arg === '~') return t.home;
  const start = arg.startsWith('/') ? [] : (arg.startsWith('~/') ? t.home : t.cwd).split('/');
  const parts = start.filter(Boolean);
  for (const seg of (arg.startsWith('~/') ? arg.slice(2) : arg).split('/')) {
    if (!seg || seg === '.') continue;
    if (seg === '..') parts.pop();
    else parts.push(seg);
  }
  return '/' + parts.join('/');
}

function openTerm(onData: OnData, host: string, user: string, home: string): string {
  const sid = id();
  const t: MockTerm = { onData, host, line: '', user, home, cwd: home };
  terms.set(sid, t);
  setTimeout(() => {
    t.onData(enc.encode(`\x1b[2mLast login: Tue Nov 25 04:12:09 2026 from 10.0.4.12\x1b[0m\r\n`));
    t.onData(enc.encode(`Welcome to ${host} (simulated session — running outside the desktop app)\r\n\r\n` + prompt(t)));
  }, 120);
  return sid;
}

function termInput(sid: string, data: string) {
  const t = terms.get(sid);
  if (!t) return;
  for (const ch of data) {
    // a pretend full-screen program: `htop` until q
    if (t.fullscreen) {
      if (ch === 'q') {
        t.fullscreen = false;
        t.onData(enc.encode('\x1b[?1049l' + prompt(t)));
      }
      continue;
    }
    if (ch === '\r') {
      const cmd = t.line.trim();
      if (cmd === 'htop' || cmd === 'top' || cmd.startsWith('vim') || cmd.startsWith('less')) {
        t.line = '';
        t.fullscreen = true;
        t.onData(enc.encode(`\r\n\x1b[?1049h\x1b[H\x1b[2J ${cmd} (simulated full-screen program) — press q to quit\r\n`));
        continue;
      }
      t.line = '';
      let out = '';
      if (cmd === 'ls') out = 'releases  shared  logs  config  docker-compose.yml  deploy.sh  README.md\r\n';
      else if (cmd === 'uptime') out = ' 04:31:12 up 41 days,  3:02,  2 users,  load average: 0.42, 0.38, 0.35\r\n';
      else if (cmd.startsWith('echo ')) out = cmd.slice(5) + '\r\n';
      else if (cmd === 'pwd') out = t.cwd + '\r\n';
      else if (cmd === 'cd' || cmd.startsWith('cd ')) t.cwd = resolveCd(t, cmd.slice(2).trim());
      else if (cmd) out = `${cmd.split(' ')[0]}: simulated\r\n`;
      t.onData(enc.encode('\r\n' + out + prompt(t)));
    } else if (ch === '\x7f') {
      if (t.line) {
        t.line = t.line.slice(0, -1);
        t.onData(enc.encode('\b \b'));
      }
    } else if (ch >= ' ') {
      t.line += ch;
      t.onData(enc.encode(ch));
    }
  }
}

// ------------------------------------------------------------------ dispatcher

const delay = (ms: number) => new Promise((r) => setTimeout(r, ms));
const manualUnlock = typeof location !== 'undefined' && new URLSearchParams(location.search).get('mockUnlock') === 'manual';
let manualUnlockSeen = false;

function locked() {
  if (!db.unlocked) throw { kind: 'locked', message: 'The vault is locked' };
}

export async function mockInvoke<R>(cmd: string, a: Record<string, any>): Promise<R> {
  await delay(cmd.startsWith('terminal_write') ? 0 : 40);
  const r = (v: unknown) => v as R;
  switch (cmd) {
    case 'app_state':
      return r({ version: '0.1.0', platform: 'linux', vaultExists: db.vaultExists, unlocked: db.unlocked, deviceName: 'workstation', dataDir: '~/.local/share/watermelon', recoveryKeyCreatedAt: db.recoveryAt, recoveryLegacy: false });
    // The desktop app asks for these secrets in its secure prompt window. The browser
    // preview has none, so it answers them itself, as if the user typed the right thing.
    case 'vault_recovery_create': {
      await delay(500);
      const A = '0123456789ABCDEFGHJKMNPQRSTVWXYZ';
      const raw = Array.from(crypto.getRandomValues(new Uint8Array(32)), (b) => A[b & 31]).join('');
      db.recoveryKey = raw;
      db.recoveryAt = Date.now();
      console.info('[mock] recovery key shown in the prompt window:', raw.match(/.{4}/g)!.join('-'));
      return r(true);
    }
    case 'vault_recovery_remove':
      await delay(300);
      db.recoveryKey = '';
      db.recoveryAt = null;
      return r(undefined);
    case 'vault_recover': {
      await delay(600);
      if (!db.recoveryKey) throw { kind: 'invalid', message: 'This vault has no recovery key' };
      db.unlocked = true;
      return r(undefined);
    }
    case 'vault_start_over': {
      await delay(300);
      const cur = db.profiles.find((p) => p.active)!;
      const archived = { id: 'p-' + id().slice(0, 8), name: `${cur.name} (archived ${new Date().toISOString().slice(0, 10)})`, active: false, vaultExists: true, createdAt: Date.now(), lastUsed: 0 };
      db.profiles.push(archived);
      db.vaultExists = false;
      if (db.settings) db.settings.onboarded = false;
      db.recoveryKey = '';
      db.recoveryAt = null;
      return r(archived);
    }
    case 'profiles_list':
      return r(structuredClone(db.profiles));
    case 'profile_create': {
      const name = String(a.name).trim().replace(/\s+/g, ' ');
      if (!name) throw { kind: 'invalid', message: 'Give the profile a name' };
      if (db.profiles.some((p) => p.name.toLowerCase() === name.toLowerCase())) throw { kind: 'invalid', message: 'There is already a profile with that name' };
      const p = { id: 'p-' + id().slice(0, 8), name, active: false, vaultExists: false, createdAt: Date.now(), lastUsed: 0 };
      db.profiles.push(p);
      return r(p);
    }
    case 'profile_rename': {
      const p = db.profiles.find((x) => x.id === a.id);
      if (!p) throw { kind: 'notFound', message: 'Profile not found' };
      p.name = String(a.name).trim();
      return r(p);
    }
    case 'profile_remove':
      if (db.profiles.find((x) => x.id === a.id)?.active || a.id === 'default') throw { kind: 'invalid', message: "This profile can't be removed while it is open" };
      db.profiles = db.profiles.filter((x) => x.id !== a.id);
      return r(undefined);
    case 'profile_switch':
      // the desktop app restarts into the profile; the preview just pretends
      for (const p of db.profiles) p.active = p.id === a.id;
      db.unlocked = false;
      setTimeout(() => location.reload(), 150);
      return r(undefined);
    case 'vault_create':
      await delay(400);
      db.vaultExists = true;
      db.unlocked = true;
      return r(undefined);
    case 'vault_unlock':
      await delay(400);
      // ?mockUnlock=manual: the first unlock window (the one the lock screen opens by
      // itself) is "closed", so the lock screen can be looked at; Unlock then works.
      if (manualUnlock && !manualUnlockSeen) {
        manualUnlockSeen = true;
        throw { kind: 'cancelled', message: 'Cancelled' };
      }
      db.unlocked = true;
      return r(undefined);
    case 'vault_lock':
      db.unlocked = false;
      emit({ type: 'vaultLocked' });
      return r(undefined);
    case 'vault_change_password':
    case 'activity':
    case 'onboarding_done':
      return r(undefined);
    case 'update_status':
      return r({ state: 'idle', current: '0.1.0', version: null, notes: null, url: null, error: null, checkedAt: null });
    case 'update_check':
      return r({ state: 'ready', current: '0.1.0', version: '0.1.1', notes: 'feat(sftp): faster listings', url: 'https://github.com/rulosdev/watermelon/releases/tag/v0.1.1', error: null, checkedAt: Date.now() });
    case 'update_install':
      return r(undefined);
    case 'settings_get':
      return r(structuredClone(db.settings));
    case 'settings_set':
      db.settings = a.settings;
      return r(structuredClone(db.settings));
    case 'library_get':
      locked();
      return r(structuredClone(db.library));
    case 'host_save': {
      const h: T.Host = a.host;
      if (!h.address) throw { kind: 'invalid', message: 'The address is required' };
      if (!h.label) h.label = h.address;
      if (!h.id) {
        h.id = id();
        h.createdAt = Date.now();
        db.library.hosts.push(h);
      } else {
        const i = db.library.hosts.findIndex((x) => x.id === h.id);
        if (i >= 0) db.library.hosts[i] = h;
        else db.library.hosts.push(h);
      }
      emit({ type: 'libraryChanged' });
      return r(h);
    }
    case 'host_delete':
      db.library.hosts = db.library.hosts.filter((h) => h.id !== a.id);
      emit({ type: 'libraryChanged' });
      return r(undefined);
    case 'host_duplicate': {
      const h = structuredClone(db.library.hosts.find((x) => x.id === a.id)!);
      h.id = id();
      h.label += ' copy';
      db.library.hosts.push(h);
      emit({ type: 'libraryChanged' });
      return r(h);
    }
    case 'folder_save': {
      const f: T.Folder = a.folder;
      if (!f.id) f.id = id();
      const i = db.library.folders.findIndex((x) => x.id === f.id);
      if (i >= 0) db.library.folders[i] = f;
      else db.library.folders.push(f);
      emit({ type: 'libraryChanged' });
      return r(f);
    }
    case 'folder_delete':
      db.library.folders = db.library.folders.filter((f) => f.id !== a.id);
      for (const h of db.library.hosts) if (h.folderId === a.id) h.folderId = null;
      emit({ type: 'libraryChanged' });
      return r(undefined);
    case 'identity_save': {
      const i: T.Identity = a.identity;
      if (!i.id) i.id = id();
      const k = db.library.identities.findIndex((x) => x.id === i.id);
      if (k >= 0) db.library.identities[k] = i;
      else db.library.identities.push(i);
      emit({ type: 'libraryChanged' });
      return r(i);
    }
    case 'identity_delete':
      db.library.identities = db.library.identities.filter((x) => x.id !== a.id);
      emit({ type: 'libraryChanged' });
      return r(undefined);
    case 'password_forget':
      db.library.savedPasswords = db.library.savedPasswords.filter((p) => p !== a.owner);
      emit({ type: 'libraryChanged' });
      return r(undefined);
    case 'snippets_list':
      return r(structuredClone(db.snippets));
    case 'snippet_save': {
      const s: T.Snippet = a.snippet;
      if (!s.id) s.id = id();
      const i = db.snippets.findIndex((x) => x.id === s.id);
      if (i >= 0) db.snippets[i] = s;
      else db.snippets.push(s);
      emit({ type: 'libraryChanged' });
      return r(s);
    }
    case 'snippet_delete':
      db.snippets = db.snippets.filter((s) => s.id !== a.id);
      emit({ type: 'libraryChanged' });
      return r(undefined);
    case 'snippet_run':
      await delay(700);
      return r((a.hostIds as string[]).map((hid, i) => {
        const h = db.library.hosts.find((x) => x.id === hid);
        return i === 2
          ? { hostId: hid, label: h?.label ?? hid, exitCode: 5, stdout: '', stderr: 'Failed to restart api.service: Unit api.service not found.', durationMs: 300, error: null }
          : { hostId: hid, label: h?.label ?? hid, exitCode: 0, stdout: 'active\n', stderr: '', durationMs: 800 + i * 90, error: null };
      }));
    case 'workspaces_list':
      return r(structuredClone(mockWorkspaces));
    case 'workspace_save': {
      const w = { ...a.workspace, id: a.workspace.id || id(), updatedAt: Date.now() };
      const i = mockWorkspaces.findIndex((x) => x.id === w.id);
      if (i >= 0) mockWorkspaces[i] = w;
      else mockWorkspaces.push(w);
      return r(structuredClone(w));
    }
    case 'workspace_delete':
      mockWorkspaces = mockWorkspaces.filter((w) => w.id !== a.id);
      return r(undefined);
    case 'known_hosts_list':
      return r(structuredClone(db.knownHosts));
    case 'known_host_delete':
      db.knownHosts = db.knownHosts.filter((k) => !(k.host === a.host && k.port === a.port));
      return r(undefined);
    case 'history_get':
      return r([...(db.history[a.hostId] ?? ['systemctl status api', 'df -h', 'journalctl -u api -n 50', 'cd /srv/api && ls -la'])]);
    case 'history_add': {
      const list = (db.history[a.hostId] ??= ['systemctl status api', 'df -h', 'journalctl -u api -n 50', 'cd /srv/api && ls -la']);
      const i = list.indexOf(a.line);
      if (i >= 0) list.splice(i, 1);
      list.push(a.line);
      return r(undefined);
    }
    case 'history_remove':
      db.history[a.hostId] = (db.history[a.hostId] ?? []).filter((l) => l !== a.line);
      return r(undefined);
    case 'history_clear':
      db.history[a.hostId] = [];
      return r(undefined);
    case 'hosts_save_many': {
      const out: T.Host[] = [];
      for (const h of a.hosts as T.Host[]) {
        const i = db.library.hosts.findIndex((x) => x.id === h.id);
        if (i >= 0) db.library.hosts[i] = h;
        else db.library.hosts.push({ ...h, id: h.id || id() });
        out.push(h);
      }
      emit({ type: 'libraryChanged' });
      return r(out);
    }
    case 'hosts_delete_many': {
      const token = id();
      db.trash[token] = db.library.hosts.filter((h) => a.ids.includes(h.id));
      db.library.hosts = db.library.hosts.filter((h) => !a.ids.includes(h.id));
      emit({ type: 'libraryChanged' });
      return r(token);
    }
    case 'hosts_restore': {
      const back = db.trash[a.token];
      if (!back) throw { kind: 'notFound', message: 'Too late to undo' };
      delete db.trash[a.token];
      db.library.hosts.push(...back);
      emit({ type: 'libraryChanged' });
      return r(back.length);
    }
    case 'local_write_text':
      return r(undefined);
    case 'snippets_export_file':
      return r(a.ids ? a.ids.length : db.snippets.length);
    case 'snippets_import_file': {
      db.snippets.push({ id: id(), name: 'Imported: disk usage', command: 'df -h', description: 'From a file', tags: ['imported'], updatedAt: Date.now() } as T.Snippet);
      emit({ type: 'libraryChanged' });
      return r(1);
    }
    case 'terminal_log_start':
      emit({ type: 'terminalLog', sessionId: a.id, path: a.path });
      return r(undefined);
    case 'terminal_log_stop':
      emit({ type: 'terminalLog', sessionId: a.id, path: null });
      return r(undefined);
    case 'keys_list':
      return r(structuredClone(db.keys));
    case 'key_generate': {
      await delay(500);
      const k: T.KeyInfo = { ...structuredClone(db.keys[0]), id: id(), name: a.name || 'new-key', label: a.algorithm.startsWith('rsa') ? 'RSA 4096' : a.algorithm.startsWith('ecdsa') ? 'ECDSA P-256' : 'Ed25519', hasPassphrase: a.protect, warnings: a.protect ? [] : ['noPassphrase'], usedByHosts: [], inAgent: false, createdAt: Date.now() };
      db.keys.push(k);
      emit({ type: 'libraryChanged' });
      return r(k);
    }
    case 'key_import':
    case 'key_rename':
    case 'key_change_passphrase':
    case 'key_export':
    case 'key_uninstall':
      return r(undefined);
    case 'key_delete':
      db.keys = db.keys.filter((k) => k.id !== a.id);
      emit({ type: 'libraryChanged' });
      return r(undefined);
    case 'key_public':
      return r(db.keys.find((k) => k.id === a.id)?.publicKey ?? '');
    case 'key_install':
      await delay(500);
      return r('added');
    case 'key_rotate':
      await delay(1200);
      return r({ newKeyId: id(), steps: [{ hostId: 'h-api1', label: 'prod-api-01', installed: true, verified: true, oldRemoved: true, error: null }, { hostId: 'h-api2', label: 'prod-api-02', installed: true, verified: true, oldRemoved: true, error: null }] });
    case 'keys_scan':
      await delay(600);
      return r([{ path: '/home/you/.ssh/id_ed25519', algorithm: 'ssh-ed25519', fingerprint: 'SHA256:abc', comment: 'you@laptop', encrypted: false, publicKey: null }, { path: '/home/you/Downloads/client.pem', algorithm: 'ssh-rsa', fingerprint: '', comment: '', encrypted: true, publicKey: null }]);
    case 'agent_identities':
      return r([{ algorithm: 'ssh-ed25519', fingerprint: 'SHA256:Qe4mVb8sKx2nH7pLd0cZr5tJw9yUa3fGi6oNk1MvXs', comment: 'deploy@workstation' }]);
    case 'connection_connect':
    case 'connection_test': {
      const hid = a.hostId ?? a.host?.id;
      await delay(500);
      const d: T.ConnectionDetails = { hostId: hid, serverVersion: 'SSH-2.0-OpenSSH_10.0', kex: 'mlkem768x25519-sha256', cipher: 'chacha20-poly1305@openssh.com', mac: 'hmac-sha2-512-etm@openssh.com', hostKeyAlgorithm: 'ssh-ed25519', hostKeyFingerprint: 'SHA256:7Hq2LmZ0c9VbTnR3wXyA5kPfE8sDg1uJo4iQ6hWtYcM', user: 'deploy', latencyMs: 18, connectedAt: Date.now(), via: [] };
      return r(d);
    }
    case 'connections_list':
      return r([...terms.values()].length ? [{ hostId: 'h-api1', serverVersion: '', kex: 'mlkem768x25519-sha256', cipher: 'chacha20-poly1305@openssh.com', mac: 'hmac-sha2-512-etm', hostKeyAlgorithm: 'ssh-ed25519', hostKeyFingerprint: 'SHA256:7Hq2', user: 'deploy', latencyMs: 18, connectedAt: Date.now(), via: [] }] : []);
    case 'connection_close':
    case 'prompt_choice_respond':
      return r(undefined);
    case 'prompt_focus':
      return r(true);
    case 'clipboard_read_text':
      return r(await navigator.clipboard.readText().catch(() => ''));
    case 'terminal_open': {
      const h = db.library.hosts.find((x) => x.id === a.hostId);
      emit({ type: 'connectionState', hostId: a.hostId, state: 'connecting', message: null });
      await delay(300);
      emit({ type: 'connectionState', hostId: a.hostId, state: 'connected', message: null });
      emit({ type: 'latency', hostId: a.hostId, latencyMs: 18 });
      return r(openTerm(channelOf(a.onData), h?.label ?? 'server', h?.user || 'deploy', '/srv/api'));
    }
    case 'terminal_open_local': {
      const sid = openTerm(channelOf(a.onData), 'workstation', 'you', '/home/you');
      if (a.command) setTimeout(() => termInput(sid, a.command + '\r'), 300);
      return r(sid);
    }
    case 'terminal_write':
      termInput(a.id, a.data);
      return r(undefined);
    case 'terminal_paste':
      termInput(a.id, String(a.text).replace(/\n/g, '\r'));
      return r(undefined);
    case 'terminal_resize':
      return r(undefined);
    case 'terminal_close':
      terms.delete(a.id);
      return r(undefined);
    case 'terminals_list':
      return r([]);
    case 'shells_list':
      return r(['/bin/bash', '/usr/bin/zsh', '/usr/bin/fish']);
    case 'sftp_home':
      return r('/srv/api');
    case 'sftp_list':
      await delay(150);
      return r({ path: a.path || '/srv/api', entries: structuredClone(REMOTE) });
    case 'sftp_stat':
      return r(REMOTE[0]);
    case 'sftp_read_text': {
      const content = files[a.path] ?? `# ${a.path}\n\nSimulated file content.\n`;
      return r({ path: a.path, content, size: content.length, mtime: Math.floor(now / 1000), binary: false, truncated: false, permissions: 0o644 });
    }
    case 'sftp_read_base64':
      return r('');
    case 'sftp_write_text':
      await delay(300);
      files[a.path] = a.content;
      return r(Math.floor(Date.now() / 1000));
    case 'sftp_checksum':
      await delay(400);
      return r('9f2c1e7a54b0d3e8c6a1f4b7d2e9c0a5b8f3e6d1c4a7b0e3f6a9c2d5e8b1f4a7');
    case 'sftp_du':
      return r(88 * 1024 ** 3);
    case 'sftp_search':
      return r(['/srv/api/logs/app.log', '/srv/api/logs/app.log.1']);
    case 'sftp_compress':
      return r(`${a.paths[0]}.tar.gz`);
    case 'sftp_open_local': {
      // like the core: programs and scripts are refused, documents and media open
      const name = String(a.path).split('/').pop() ?? '';
      if (/\.(exe|msi|jar|sh|desktop|bat|py|appimage)$/i.test(name) || !name.includes('.')) {
        return r({ path: null, mime: 'application/x-msdownload', refused: 'application/x-msdownload files can run code, so they never open in another app.' });
      }
      return r({ path: '/tmp/watermelon/open/abc/' + name, mime: 'application/pdf', refused: null });
    }
    case 'sftp_mkdir':
    case 'sftp_create_file':
    case 'sftp_rename':
    case 'sftp_delete':
    case 'sftp_chmod':
    case 'sftp_symlink':
    case 'sftp_extract':
      return r(undefined);
    case 'local_home':
      return r('/home/you');
    case 'local_list':
      return r({ path: a.path || '/home/you/projects/api', entries: structuredClone(LOCAL) });
    case 'local_mkdir':
    case 'local_rename':
      return r(undefined);
    case 'local_trash':
      return r(true);
    case 'local_create_file':
      return r(undefined);
    case 'local_copy':
      return r((a.sources as string[]).length);
    case 'dev_smoke':
      return r(null);
    case 'transfer_start': {
      const req: T.TransferRequest = a.request;
      const ids = req.sources.map((src) => {
        const t: T.TransferInfo = { id: id(), hostId: req.hostId, hostLabel: db.library.hosts.find((h) => h.id === req.hostId)?.label ?? '', direction: req.direction, name: src.split('/').pop() ?? src, source: src, dest: req.destDir, state: 'running', bytesDone: 0, bytesTotal: 25_000_000, filesDone: 0, filesTotal: 1, speedBps: 0, etaSecs: null, error: null, startedAt: Date.now(), finishedAt: null, checksumOk: null, attempts: 1 };
        db.transfers.push(t);
        const tick = setInterval(() => {
          t.bytesDone = Math.min(t.bytesTotal, t.bytesDone + 2_500_000);
          t.speedBps = 25_000_000;
          t.etaSecs = (t.bytesTotal - t.bytesDone) / t.speedBps;
          if (t.bytesDone >= t.bytesTotal) {
            t.state = 'done';
            t.finishedAt = Date.now();
            t.filesDone = 1;
            clearInterval(tick);
          }
          emit({ type: 'transfer', ...t });
        }, 250);
        return t.id;
      });
      return r(ids);
    }
    case 'transfers_list':
      return r(structuredClone(db.transfers));
    case 'transfer_pause':
    case 'transfer_resume':
    case 'transfer_cancel': {
      const t = db.transfers.find((x) => x.id === a.id);
      if (t) {
        t.state = cmd === 'transfer_pause' ? 'paused' : cmd === 'transfer_resume' ? 'running' : 'cancelled';
        emit({ type: 'transfer', ...t });
      }
      return r(undefined);
    }
    case 'transfer_retry':
      return r(id());
    case 'transfers_clear':
      db.transfers = db.transfers.filter((t) => ['queued', 'running', 'paused'].includes(t.state));
      return r(undefined);
    case 'transfers_pause_all':
      return r(undefined);
    case 'tunnels_list':
      return r({ tunnels: structuredClone(db.tunnels), statuses: Object.values(db.statuses) });
    case 'tunnel_save': {
      const t: T.Tunnel = a.tunnel;
      if (!t.id) t.id = id();
      const i = db.tunnels.findIndex((x) => x.id === t.id);
      if (i >= 0) db.tunnels[i] = t;
      else db.tunnels.push(t);
      emit({ type: 'libraryChanged' });
      return r(t);
    }
    case 'tunnel_delete':
      db.tunnels = db.tunnels.filter((t) => t.id !== a.id);
      emit({ type: 'libraryChanged' });
      return r(undefined);
    case 'tunnel_start': {
      const t = db.tunnels.find((x) => x.id === a.id)!;
      if (!['127.0.0.1', 'localhost', '::1'].includes(t.bindAddress) && !a.allowPublic)
        throw { kind: 'invalid', message: `Listening on ${t.bindAddress} makes the tunnel reachable from other machines. Confirm to continue.` };
      const s: T.TunnelStatus = { id: t.id, status: 'running', connections: 0, bytesIn: 0, bytesOut: 0, error: null, boundPort: t.bindPort };
      db.statuses[t.id] = s;
      emit({ type: 'tunnel', ...s });
      return r(s);
    }
    case 'tunnel_stop': {
      delete db.statuses[a.id];
      emit({ type: 'tunnel', id: a.id, status: 'stopped', connections: 0, bytesIn: 0, bytesOut: 0, error: null, boundPort: null });
      return r(undefined);
    }
    case 'server_stats': {
      const j = () => Math.random() * 6 - 3;
      return r({
        osName: 'Ubuntu 24.04.3 LTS', osId: 'ubuntu', kernel: '6.8.0-49-generic', hostname: 'prod-api-01', uptimeSecs: 41 * 86400 + 3 * 3600, cores: 8,
        cpuPercent: 34 + j(), load: [0.42, 0.38, 0.35], memTotal: 16 * 1024 ** 3, memUsed: 5.1 * 1024 ** 3, swapTotal: 2 * 1024 ** 3, swapUsed: 0,
        disks: [{ mount: '/', fs: 'ext4', size: 468 * 1024 ** 3, used: 121 * 1024 ** 3 }, { mount: '/var/lib/docker', fs: 'xfs', size: 200 * 1024 ** 3, used: 61 * 1024 ** 3 }],
        netRxBps: 12.4e6 + j() * 1e6, netTxBps: 3.1e6 + j() * 1e5,
        processes: [
          { pid: 2841, user: 'deploy', cpu: 21.4, mem: 1.4, command: 'api --config /srv/api/current/config.toml' },
          { pid: 1022, user: 'www-data', cpu: 6.1, mem: 0.4, command: 'nginx: worker process' },
          { pid: 913, user: 'root', cpu: 3.8, mem: 2.9, command: 'dockerd -H fd://' },
          { pid: 28417, user: 'deploy', cpu: 1.2, mem: 0.1, command: 'sshd: deploy@pts/0' },
          { pid: 677, user: 'root', cpu: 0.3, mem: 0.2, command: 'fail2ban-server -xf start' },
        ],
        services: [
          { name: 'api.service', state: 'active', sub: 'running', description: 'Web API' },
          { name: 'nginx.service', state: 'active', sub: 'running', description: 'nginx web server' },
          { name: 'docker.service', state: 'active', sub: 'running', description: 'Docker' },
          { name: 'fail2ban.service', state: 'active', sub: 'running', description: 'Fail2Ban' },
        ],
        sampledAt: Date.now(),
      } satisfies T.ServerStats);
    }
    case 'service_action':
      await delay(500);
      return r('');
    case 'service_logs':
      return r('Nov 25 04:12:01 prod-api-01 systemd[1]: Started api.service - Web API.\nNov 25 04:12:02 prod-api-01 api[2841]: listening on 127.0.0.1:8080\n');
    case 'agents_list':
      return r([
        { sessionId: 'a1', kind: 'claude', displayName: 'Claude Code', state: 'working', cwd: '/home/you/projects/api', pid: 4411, cpuPercent: 38, memoryBytes: 1.2e9, startedAt: now - 14 * 60000, lastActivity: now, title: null },
        { sessionId: 'a2', kind: 'codex', displayName: 'Codex', state: 'waiting', cwd: '/home/you/projects/infra', pid: 4520, cpuPercent: 0.4, memoryBytes: 3.1e8, startedAt: now - 3 * 60000, lastActivity: now - 60000, title: null },
        { sessionId: 'a3', kind: 'gemini', displayName: 'Gemini CLI', state: 'finished', cwd: '/home/you/projects/docs', pid: 4602, cpuPercent: 0, memoryBytes: 0, startedAt: now - 6 * 60000, lastActivity: now - 30000, title: null },
      ]);
    case 'agent_attach_image':
      return r('/home/you/.local/share/watermelon/tmp/attachments/image-1a2b3c4d.png');
    case 'project_remember':
    case 'project_forget':
      return r(undefined);
    case 'sync_status':
    case 'sync_configure': {
      if (cmd === 'sync_configure') {
        db.settings!.sync.enabled = a.enabled;
        if (a.folder) db.settings!.sync.folderPath = a.folder;
        if (a.what) db.settings!.sync.what = a.what;
      }
      return r({ settings: structuredClone(db.settings!.sync), devices: structuredClone(db.devices), thisDevice: 'dev-this', hasKey: true, removed: false, removedBy: null, fingerprint: 'K7QD-4ZMX-8RTA', epoch: 3, waiting: false });
    }
    case 'sync_now':
      await delay(600);
      return r({ added: 2, updated: 1, deleted: 0, changed: true, devices: db.devices });
    // The code and the confirmation live in the secure window, which mock mode doesn't
    // have: these answer as if the user went through them.
    case 'sync_join':
      await delay(1500);
      db.settings!.sync.enabled = true;
      db.settings!.sync.folderPath = a.folder;
      return r({ added: 2, updated: 1, deleted: 0, changed: true, devices: db.devices });
    case 'sync_pair':
      await delay(1500);
      return r({ name: 'Pixel 9' });
    case 'sync_remove_snapshot':
      return r(true);
    case 'sync_leave':
      db.settings!.sync.enabled = false;
      return r(undefined);
    case 'device_revoke': {
      // The device, and (by default) the ones it added, and so on.
      const gone = new Set<string>([a.id]);
      for (let grew = true; grew && a.includeAdded !== false; ) {
        grew = false;
        for (const d of db.devices) if (d.addedBy && gone.has(d.addedBy) && !gone.has(d.id) && d.id !== 'dev-this') { gone.add(d.id); grew = true; }
      }
      db.devices = db.devices.map((d) => (gone.has(d.id) ? { ...d, revoked: true } : d));
      return r(undefined);
    }
    case 'device_rename':
      return r(undefined);
    case 'import_scan':
      await delay(400);
      return r({
        sources: [
          { source: 'sshConfig', path: '~/.ssh/config', found: true, count: 14, detail: '14 hosts · 2 jump hosts' },
          { source: 'knownHosts', path: '~/.ssh/known_hosts', found: true, count: 31, detail: '31 host keys' },
          { source: 'keys', path: '~/.ssh', found: true, count: 3, detail: 'id_ed25519, work_ed25519, deploy_ci' },
          { source: 'putty', path: null, found: false, count: 0, detail: 'Not found on this system' },
          { source: 'filezilla', path: null, found: false, count: 0, detail: 'Not found on this system' },
        ],
        sshConfigHosts: ['web-1', 'web-2', 'db', 'bastion', 'nas'].map((alias, i) => ({ alias, hostname: `10.0.0.${10 + i}`, user: 'deploy', port: 22, identityFiles: ['~/.ssh/id_ed25519'], proxyJump: alias === 'db' ? ['bastion'] : [], localForwards: [], remoteForwards: [], dynamicForwards: [], forwardAgent: null, identitiesOnly: null, proxyCommand: false, proxyInMatch: false, unsupported: [] })),
        keys: [{ path: '/home/you/.ssh/id_ed25519', algorithm: 'ssh-ed25519', fingerprint: 'SHA256:abc', comment: 'you@laptop', encrypted: false, publicKey: null }],
        unsupportedOptions: ['Match host *.internal'],
      });
    case 'import_apply':
      await delay(500);
      return r({ hostsAdded: (a.selection.sshConfigAliases ?? []).length, keysAdded: (a.selection.keyPaths ?? []).length, knownHostsAdded: a.selection.knownHosts ? 31 : 0, skipped: [], notes: [] });
    case 'hosts_import_file':
      return r({ hostsAdded: 3, keysAdded: 0, knownHostsAdded: 0, skipped: [], notes: [] });
    case 'hosts_export_file':
      return r(db.library.hosts.length);
    case 'backup_export':
      return r(undefined);
    case 'backup_import':
      return r({ hostsAdded: 2, keysAdded: 1, knownHostsAdded: 4, skipped: [], notes: [] });
    default:
      console.warn('[mock] unhandled command', cmd, a);
      return r(undefined);
  }
}

/** Test helpers for the browser preview. */
export const mockDemo = {
  /** The main window only shows "answer in the Watermelon window"; the prompt itself is
   *  previewed at /prompt.html#demo=hostKeyChanged (see prompt.ts). Closed after a while. */
  hostKeyPrompt(kind: 'new' | 'newType' | 'changed' = 'changed') {
    const promptId = id();
    setTimeout(() => emit({ type: 'promptClosed', promptId }), 6000);
    emit({ type: 'hostKeyPrompt', promptId, hostId: 'h-api1', host: '10.0.4.11', port: 22, algorithm: kind === 'changed' ? 'ecdsa-sha2-nistp256' : 'ssh-ed25519', fingerprint: 'SHA256:pX9aK3dN7wQe2LrT5yUv8bHn1mZc4sFg6jDk0oPiRtE', randomart: keys[0].randomart, kind, known: kind === 'newType' ? [{ algorithm: 'ecdsa-sha2-nistp256', fingerprint: 'SHA256:7Hq2LmZ0c9VbTnR3wXyA5kPfE8sDg1uJo4iQ6hWtYcM' }] : undefined, savedAlgorithm: kind === 'changed' ? 'ssh-ed25519' : null, savedFingerprint: kind === 'changed' ? 'SHA256:7Hq2LmZ0c9VbTnR3wXyA5kPfE8sDg1uJo4iQ6hWtYcM' : null, savedAt: kind === 'changed' ? now - 86400000 * 260 : null });
  },
  choicePrompt() {
    emit({ type: 'choicePrompt', promptId: id(), title: '3 items already exist', message: 'Including /srv/api/docker-compose.yml. Choose what happens to all of them.', choices: [{ id: 'cancel', label: 'Cancel transfer', primary: false, danger: false }, { id: 'skip', label: 'Skip existing', primary: false, danger: false }, { id: 'overwrite', label: 'Replace all', primary: true, danger: true }], defaultChoice: 'cancel' });
  },
};
if (typeof window !== 'undefined') (window as any).__wmDemo = mockDemo;
