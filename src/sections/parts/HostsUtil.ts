// Small helpers shared by the host, key, tunnel, snippet and sync sections.
// Pure functions over the library so they stay easy to test.

import type * as T from '../../lib/types';

export const ENV_LABEL: Record<T.Environment, string> = {
  production: 'Production',
  staging: 'Staging',
  dev: 'Dev',
  none: 'None',
};

/** Short text for the environment badge. */
export const ENV_BADGE: Record<T.Environment, string> = {
  production: 'prod',
  staging: 'staging',
  dev: 'dev',
  none: '',
};

export const HOST_COLORS: string[] = ['#C41E3A', '#F04A2D', '#E3B341', '#3FB950', '#2DD4BF', '#5CC8F5', '#6E8BFF', '#B07CFF', '#FF6BB5', '#8A8E98'];

export function folderById(lib: T.Library, id: string | null | undefined): T.Folder | undefined {
  return id ? lib.folders.find((f) => f.id === id) : undefined;
}

/** Folders from the given one up to the root (nearest first). */
export function folderChain(lib: T.Library, id: string | null | undefined): T.Folder[] {
  const out: T.Folder[] = [];
  let f = folderById(lib, id);
  for (let i = 0; f && i < 32; i++) {
    out.push(f);
    f = folderById(lib, f.parentId);
  }
  return out;
}

export function folderPath(lib: T.Library, id: string | null | undefined): string {
  return folderChain(lib, id)
    .reverse()
    .map((f) => f.name)
    .join(' / ');
}

/** The folder and every folder below it. */
export function folderSubtree(lib: T.Library, id: string): Set<string> {
  const out = new Set<string>([id]);
  let grew = true;
  while (grew) {
    grew = false;
    for (const f of lib.folders) {
      if (f.parentId && out.has(f.parentId) && !out.has(f.id)) {
        out.add(f.id);
        grew = true;
      }
    }
  }
  return out;
}

export function hostsInFolder(lib: T.Library, id: string, recursive = true): T.Host[] {
  const ids = recursive ? folderSubtree(lib, id) : new Set([id]);
  return lib.hosts.filter((h) => !h.archived && h.folderId && ids.has(h.folderId));
}

/** Folders as a flat, depth-annotated list (tree order). */
export function folderTree(lib: T.Library): { folder: T.Folder; depth: number }[] {
  const out: { folder: T.Folder; depth: number }[] = [];
  const seen = new Set<string>();
  const walk = (parent: string | null, depth: number) => {
    const kids = lib.folders
      .filter((f) => (f.parentId ?? null) === parent || (parent === null && f.parentId && !folderById(lib, f.parentId)))
      .sort((a, b) => a.name.localeCompare(b.name));
    for (const f of kids) {
      if (seen.has(f.id) || depth > 30) continue;
      seen.add(f.id);
      out.push({ folder: f, depth });
      walk(f.id, depth + 1);
    }
  };
  walk(null, 0);
  return out;
}

/** A value a host inherits from its folders when it leaves the field empty. */
export function inherited<K extends keyof T.FolderDefaults>(lib: T.Library, folderId: string | null, key: K): { value: NonNullable<T.FolderDefaults[K]>; from: T.Folder } | null {
  for (const f of folderChain(lib, folderId)) {
    const v = f.defaults[key];
    if (v !== null && v !== undefined && v !== '' && !(Array.isArray(v) && v.length === 0) && v !== 'none') {
      return { value: v as NonNullable<T.FolderDefaults[K]>, from: f };
    }
  }
  return null;
}

export function effectiveUser(lib: T.Library, h: T.Host): { user: string; inherited: boolean } {
  if (h.user) return { user: h.user, inherited: false };
  const i = inherited(lib, h.folderId, 'user');
  return { user: i?.value ?? '', inherited: !!i };
}

export interface AuthSummary {
  icon: string;
  text: string;
  inherited: boolean;
}

export function authSummary(lib: T.Library, keys: T.KeyInfo[], h: T.Host): AuthSummary {
  const a = h.auth;
  if (a.identityId) {
    const i = lib.identities.find((x) => x.id === a.identityId);
    return { icon: 'user', text: i?.name ?? 'missing identity', inherited: false };
  }
  if (a.keyId) {
    const k = keys.find((x) => x.id === a.keyId);
    return { icon: 'key', text: k?.name ?? 'missing key', inherited: false };
  }
  const inh = inherited(lib, h.folderId, 'identityId');
  if (inh) {
    const i = lib.identities.find((x) => x.id === inh.value);
    if (i) return { icon: 'user', text: i.name, inherited: true };
  }
  if (a.useAgent) return { icon: 'key', text: 'agent', inherited: false };
  if (a.usePassword) return { icon: 'lock', text: 'password', inherited: false };
  if (a.useKeyboardInteractive) return { icon: 'lock', text: 'keyboard-interactive', inherited: false };
  return { icon: 'alert', text: 'none', inherited: false };
}

/**
 * Parses what people paste into an address field: `host`, `user@host`, `user@host:port`,
 * `[v6]:port` or a full `ssh -p 2222 -l user host` command. Returns null for plain hosts.
 */
export function parseDestination(text: string): { user: string | null; host: string; port: number | null } | null {
  let s = text.trim();
  if (!s) return null;
  let user: string | null = null;
  let port: number | null = null;
  if (/^ssh\s/.test(s)) {
    const tok = s.split(/\s+/).slice(1);
    let dest = '';
    for (let i = 0; i < tok.length; i++) {
      const t = tok[i];
      if (t === '-p' && tok[i + 1]) port = Number(tok[++i]);
      else if (t.startsWith('-p') && t.length > 2) port = Number(t.slice(2));
      else if (t === '-l' && tok[i + 1]) user = tok[++i];
      else if (/^-[bcDEeFIiJLlmOoQRSWw]$/.test(t)) i++; // options that take a value
      else if (t.startsWith('-')) continue;
      else if (!dest) dest = t;
    }
    if (!dest) return null;
    s = dest.replace(/^ssh:\/\//, '');
  } else if (/^ssh:\/\//.test(s)) {
    s = s.slice(6).replace(/\/$/, '');
  } else if (!/[@\s]/.test(s) && !/^\[.*\]:\d+$/.test(s) && !/^[^:]+:\d+$/.test(s)) {
    return null;
  }
  const at = s.lastIndexOf('@');
  if (at > 0) {
    user = s.slice(0, at);
    s = s.slice(at + 1);
  }
  const v6 = /^\[([^\]]+)\](?::(\d+))?$/.exec(s);
  if (v6) {
    s = v6[1];
    if (v6[2]) port = Number(v6[2]);
  } else {
    const m = /^([^:]+):(\d+)$/.exec(s);
    if (m) {
      s = m[1];
      port = Number(m[2]);
    }
  }
  if (!s || /\s/.test(s)) return null;
  return { user, host: s, port: port && Number.isFinite(port) ? port : null };
}

export function hostAddress(h: T.Host): string {
  return h.port && h.port !== 22 ? `${h.address}:${h.port}` : h.address;
}

export function statusClass(state: T.ConnState | undefined): string {
  switch (state) {
    case 'connected':
      return '';
    case 'connecting':
    case 'authenticating':
    case 'reconnecting':
      return 'warn';
    case 'failed':
      return 'bad';
    default:
      return 'off';
  }
}

export function statusText(state: T.ConnState | undefined): string {
  return state ? state.charAt(0).toUpperCase() + state.slice(1) : 'Not connected';
}

/** Case-insensitive search across label, address, user, tags, notes and folder. */
export function hostMatches(lib: T.Library, h: T.Host, query: string): boolean {
  const q = query.trim().toLowerCase();
  if (!q) return true;
  const hay = [h.label, h.address, h.user, h.tags.join(' '), h.notes, folderPath(lib, h.folderId), h.environment === 'none' ? '' : h.environment]
    .join('\n')
    .toLowerCase();
  return q.split(/\s+/).every((term) => hay.includes(term) || fuzzy(h.label.toLowerCase(), term));
}

/** Subsequence match: "pa1" matches "prod-api-01". */
export function fuzzy(text: string, term: string): boolean {
  let i = 0;
  for (const ch of text) {
    if (ch === term[i]) i++;
    if (i === term.length) return true;
  }
  return term.length === 0;
}

// ------------------------------------------------------------------ snippets

/** Placeholder names in order of appearance, like the backend's `snippet_placeholders`. */
export function placeholders(command: string): string[] {
  const out: string[] = [];
  let rest = command;
  for (;;) {
    const s = rest.indexOf('{{');
    if (s < 0) break;
    const after = rest.slice(s + 2);
    const e = after.indexOf('}}');
    if (e < 0) break;
    const name = after.slice(0, e).trim();
    if (name && !out.includes(name)) out.push(name);
    rest = after.slice(e + 2);
  }
  return out;
}

/** Command split into plain text and placeholder parts, for highlighting. */
export function commandParts(command: string): { text: string; v: boolean }[] {
  const out: { text: string; v: boolean }[] = [];
  let rest = command;
  for (;;) {
    const s = rest.indexOf('{{');
    if (s < 0) break;
    const e = rest.indexOf('}}', s + 2);
    if (e < 0) break;
    if (s > 0) out.push({ text: rest.slice(0, s), v: false });
    out.push({ text: rest.slice(s, e + 2), v: true });
    rest = rest.slice(e + 2);
  }
  if (rest) out.push({ text: rest, v: false });
  return out;
}

/** Fills placeholders; throws a readable error when one has no value. */
export function renderCommand(command: string, vars: Record<string, string>): string {
  let out = '';
  let rest = command;
  for (;;) {
    const s = rest.indexOf('{{');
    if (s < 0) break;
    out += rest.slice(0, s);
    const after = rest.slice(s + 2);
    const e = after.indexOf('}}');
    if (e < 0) throw new Error('A placeholder is missing its closing }}');
    const name = after.slice(0, e).trim();
    const v = vars[name];
    if (v === undefined || v === '') throw new Error(`No value for {{${name}}}`);
    out += v;
    rest = after.slice(e + 2);
  }
  return out + rest;
}

// ------------------------------------------------------------------ tunnels

export function isLoopback(addr: string): boolean {
  const a = addr.trim().toLowerCase();
  return a === '' || a === 'localhost' || a === '::1' || a === '[::1]' || /^127\.\d+\.\d+\.\d+$/.test(a);
}

export function hostPort(addr: string, port: number | string): string {
  const a = addr.includes(':') && !addr.startsWith('[') ? `[${addr}]` : addr;
  return `${a}:${port}`;
}

export function tunnelMapping(t: T.Tunnel, hostLabel: string): string {
  const bind = hostPort(t.bindAddress || '127.0.0.1', t.bindPort);
  if (t.kind === 'local') return `${bind} → ${hostLabel} → ${hostPort(t.destHost, t.destPort)}`;
  if (t.kind === 'remote') return `${hostLabel} ${bind} → ${hostPort(t.destHost, t.destPort)}`;
  return `${bind} → ${hostLabel} · SOCKS5`;
}

export const TUNNEL_LETTER: Record<T.TunnelKind, string> = { local: 'L', remote: 'R', dynamic: 'D' };

// ------------------------------------------------------------------ keys

export const KEY_ALGORITHMS: { id: string; label: string; hint: string }[] = [
  { id: 'ed25519', label: 'Ed25519', hint: 'Recommended: small, fast and widely supported' },
  { id: 'ecdsa-p256', label: 'ECDSA P-256', hint: 'For servers or policies that require NIST curves' },
  { id: 'ecdsa-p384', label: 'ECDSA P-384', hint: 'NIST curve with a larger key' },
  { id: 'rsa-3072', label: 'RSA 3072', hint: 'For old servers without Ed25519' },
  { id: 'rsa-4096', label: 'RSA 4096', hint: 'Slower; only when RSA is required' },
];

/** Chip text and class for a key warning code from the backend. */
export function keyWarning(w: string): { text: string; cls: string; title: string } {
  switch (w) {
    case 'weak':
      return { text: 'weak · rotate', cls: 'warn', title: 'RSA below 3072 bits or DSA. Rotate it to a new key.' };
    case 'noPassphrase':
      return { text: 'no passphrase', cls: 'warn', title: 'Anyone who can unlock the vault, or read the exported file, can use this key.' };
    case 'sha1Only':
      return { text: 'SHA-1 only', cls: 'warn', title: 'Only works with legacy ssh-rsa signatures.' };
    default:
      return { text: w, cls: 'warn', title: w };
  }
}

// ------------------------------------------------------------------ misc

/** Day-level date for a millisecond timestamp. */
export function fmtDay(ms: number | null | undefined): string {
  if (!ms) return '—';
  return new Date(ms).toLocaleDateString([], { year: 'numeric', month: 'short', day: 'numeric' });
}

export function plural(n: number, one: string, many = `${one}s`): string {
  return `${n} ${n === 1 ? one : many}`;
}

export function isValidPort(n: unknown): boolean {
  return typeof n === 'number' && Number.isInteger(n) && n >= 1 && n <= 65535;
}

export function deepCopy<V>(v: V): V {
  return JSON.parse(JSON.stringify(v)) as V;
}
