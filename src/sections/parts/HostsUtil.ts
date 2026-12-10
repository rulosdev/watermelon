// Small helpers shared by the host, key, tunnel, snippet and sync sections.
// Pure functions over the library so they stay easy to test.

import type * as T from '../../lib/types';
import { shellQuote } from './SftpFiles';
import { fmtDay as fmtDayIntl, t } from '../../lib/i18n.svelte';

export const ENV_LABEL: Record<T.Environment, string> = {
  get production() {
    return t('common.env.production');
  },
  get staging() {
    return t('common.env.staging');
  },
  get dev() {
    return t('common.env.dev');
  },
  get none() {
    return t('common.env.none');
  },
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

/** The identity a host signs in with: its own, else the nearest folder's. */
export function effectiveIdentity(lib: T.Library, h: T.Host): T.Identity | undefined {
  const id = h.auth.identityId ?? inherited(lib, h.folderId, 'identityId')?.value ?? null;
  return id ? lib.identities.find((i) => i.id === id) : undefined;
}

/** The user the backend signs in as, in its order: host, then identity, then folder. */
export function effectiveUser(lib: T.Library, h: T.Host): { user: string; inherited: boolean; from: 'host' | 'identity' | 'folder' | null; source: string | null } {
  const own = h.user.trim();
  if (own) return { user: own, inherited: false, from: 'host', source: null };
  const ident = effectiveIdentity(lib, h);
  if (ident?.user?.trim()) return { user: ident.user.trim(), inherited: true, from: 'identity', source: ident.name };
  const i = inherited(lib, h.folderId, 'user');
  return { user: i?.value ?? '', inherited: !!i, from: i ? 'folder' : null, source: i?.from.name ?? null };
}

/** The backend uses the folder's default port when the host keeps 22. */
export function effectivePort(lib: T.Library, h: T.Host): number {
  if (h.port && h.port !== 22) return h.port;
  return inherited(lib, h.folderId, 'port')?.value ?? 22;
}

/** The host's own jump chain, else the nearest folder's. */
export function effectiveJumpChain(lib: T.Library, h: T.Host): string[] {
  const chain = h.jumpChain.length ? h.jumpChain : (inherited(lib, h.folderId, 'jumpChain')?.value ?? []);
  return chain.filter((id) => id !== h.id);
}

/**
 * `#rgb` or `#rrggbb`, else null. Colors come from imports, backups and other devices,
 * and are bound into inline styles, where anything more (`#000;position:fixed;inset:0`)
 * would restyle the page, for example to cover the host-key prompt. Every color sink
 * goes through this.
 */
export function safeColor(c: string | null | undefined): string | null {
  const v = typeof c === 'string' ? c.trim() : '';
  return /^#(?:[0-9a-f]{3}){1,2}$/i.test(v) ? v : null;
}

/** The host's color, else the nearest folder's default color. */
export function hostColor(lib: T.Library, h: T.Host): string | null {
  return safeColor(h.color) ?? safeColor(inherited(lib, h.folderId, 'color')?.value);
}

/** The environment a host has or inherits from its folders. */
export function hostEnv(lib: T.Library, h: T.Host): T.Environment {
  if (h.environment !== 'none') return h.environment;
  return inherited(lib, h.folderId, 'environment')?.value ?? 'none';
}

/** `user@host` (or just the host) with the effective user. */
export function userAtHost(lib: T.Library, h: T.Host): string {
  const u = effectiveUser(lib, h).user;
  return `${u ? `${u}@` : ''}${h.address}`;
}

// What OpenSSH itself refuses in host and user names on its command line (the backend
// applies the same rules when records are saved), plus '@' in an address, whitespace, and
// control and invisible formatting characters.
const ADDRESS_UNSAFE = /[\s'`"$\\;&<>|(){},@\p{Cc}\p{Cf}]/u;
// A user name may hold plain spaces (Windows accounts like "John Smith"), as OpenSSH allows.
const USER_UNSAFE = /[^\S ]|['`";&<>|(){}\p{Cc}\p{Cf}]/u;

/** Why an address or user can't go on an `ssh` command line, or null when it can. */
export function unsafeSshPart(kind: 'address' | 'user', s: string): string | null {
  if (s.startsWith('-')) return t(kind === 'address' ? 'hosts.ssh.dashAddress' : 'hosts.ssh.dashUser');
  if (kind === 'user') {
    if (s.startsWith(' ') || s.endsWith(' ')) return t('hosts.ssh.edgeSpace');
    if (s.includes(' -')) return t('hosts.ssh.spaceDash');
  }
  const bad = (kind === 'address' ? ADDRESS_UNSAFE : USER_UNSAFE).exec(s);
  if (bad) {
    const c = bad[0];
    const shown = /[\s\p{Cc}\p{Cf}]/u.test(c) ? `U+${c.codePointAt(0)!.toString(16).toUpperCase().padStart(4, '0')}` : `“${c}”`;
    return t(kind === 'address' ? 'hosts.ssh.containsAddress' : 'hosts.ssh.containsUser', { char: shown });
  }
  if (kind === 'user' && s.endsWith('\\')) return t('hosts.ssh.endsBackslash');
  return null;
}

/**
 * An `ssh` command line that reaches the host the way Watermelon does (user, port, jump
 * hosts). Throws a readable error instead of building one when a user or address of the
 * host or a jump host isn't safe there (`-oProxyCommand=…`, shell characters): it is
 * meant to be pasted into a local shell.
 */
export function sshCommand(lib: T.Library, h: T.Host): string {
  const check = (x: T.Host) => {
    const u = effectiveUser(lib, x).user;
    const why = unsafeSshPart('address', x.address) ?? (u ? unsafeSshPart('user', u) : null);
    if (why) throw new Error(t('hosts.ssh.unsafeHost', { host: x.label || t('hosts.ssh.aHost'), reason: why }));
  };
  const hop = (x: T.Host) => {
    const p = effectivePort(lib, x);
    const a = x.address.includes(':') && p !== 22 ? `[${x.address}]` : x.address;
    const u = effectiveUser(lib, x).user;
    return `${u ? `${u}@` : ''}${a}${p !== 22 ? `:${p}` : ''}`;
  };
  const parts = ['ssh'];
  const jumps = effectiveJumpChain(lib, h)
    .map((id) => lib.hosts.find((x) => x.id === id))
    .filter((x): x is T.Host => !!x);
  for (const x of [...jumps, h]) check(x);
  // every piece is quoted too: addresses and users come from imports and sync
  if (jumps.length) parts.push('-J', shellQuote(jumps.map(hop).join(',')));
  const port = effectivePort(lib, h);
  if (port !== 22) parts.push('-p', String(port));
  // `--` ends the options, so the destination is never read as one
  parts.push('--', shellQuote(userAtHost(lib, h)));
  return parts.join(' ');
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
    return { icon: 'user', text: i?.name ?? t('hosts.auth.missingIdentity'), inherited: false };
  }
  if (a.keyId) {
    const k = keys.find((x) => x.id === a.keyId);
    return { icon: 'key', text: k?.name ?? t('hosts.auth.missingKey'), inherited: false };
  }
  const inh = inherited(lib, h.folderId, 'identityId');
  if (inh) {
    const i = lib.identities.find((x) => x.id === inh.value);
    if (i) return { icon: 'user', text: i.name, inherited: true };
  }
  if (a.useAgent) return { icon: 'key', text: t('hosts.auth.agent'), inherited: false };
  if (a.usePassword) return { icon: 'lock', text: t('hosts.auth.password'), inherited: false };
  if (a.useKeyboardInteractive) return { icon: 'lock', text: t('hosts.auth.keyboardInteractive'), inherited: false };
  return { icon: 'alert', text: t('hosts.auth.none'), inherited: false };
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

/** Address with the port when it isn't 22; pass the library to show an inherited port. */
export function hostAddress(h: T.Host, lib?: T.Library): string {
  const port = lib ? effectivePort(lib, h) : h.port;
  return port && port !== 22 ? `${h.address}:${port}` : h.address;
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
  return t(`common.conn.${state ?? 'notConnected'}`);
}

// ------------------------------------------------------------------ host search

/** Fields a search can name, like `tag:web` or `is:fav`. */
export type QueryField = 'tag' | 'user' | 'env' | 'folder' | 'port' | 'is';

export interface HostQuery {
  /** Free-text terms, lower case; every one must match somewhere. */
  text: string[];
  /** Every filter must match; the values of one filter (`env:prod,staging`) match any. */
  fields: { key: QueryField; values: string[]; negate: boolean }[];
}

/** One line for placeholders and tooltips, in the UI language. */
export function queryHint(): string {
  return t('hosts.query.hint');
}

const FIELD_ALIASES: Record<string, QueryField> = { tag: 'tag', tags: 'tag', user: 'user', env: 'env', environment: 'env', folder: 'folder', in: 'folder', port: 'port', is: 'is' };
const ENV_NAMES: Record<T.Environment, string[]> = { production: ['production', 'prod'], staging: ['staging', 'stage', 'stg'], dev: ['dev', 'development'], none: ['none'] };
const IS_FLAGS: Record<string, string[]> = { fav: ['fav', 'favorite', 'favourite'], prod: ['prod', 'production'], staging: ['staging'], dev: ['dev'], connected: ['connected', 'online'] };

/** Parses `prod tag:web -env:dev folder:"EU west"` into free text and field filters.
 *  A field with no value yet (`tag:` while typing) filters nothing. */
export function parseHostQuery(query: string): HostQuery {
  const out: HostQuery = { text: [], fields: [] };
  const field = (neg: string, key: string, raw: string): boolean => {
    const k = FIELD_ALIASES[key.toLowerCase()];
    if (!k) return false;
    const values = raw
      .split(',')
      .map((v) => v.trim().toLowerCase())
      .filter(Boolean);
    out.fields.push({ key: k, values, negate: neg === '-' });
    return true;
  };
  const re = /(-?)([a-z]+):"([^"]*)"?|"([^"]*)"?|(\S+)/gi;
  for (const m of query.matchAll(re)) {
    if (m[2] !== undefined) {
      if (!field(m[1], m[2], m[3] ?? '')) out.text.push(`${m[2]}:${m[3] ?? ''}`.toLowerCase());
    } else if (m[4] !== undefined) {
      if (m[4].trim()) out.text.push(m[4].trim().toLowerCase());
    } else if (m[5]) {
      const f = /^(-?)([a-z]+):(.*)$/i.exec(m[5]);
      if (!f || !field(f[1], f[2], f[3])) out.text.push(m[5].toLowerCase());
    }
  }
  return out;
}

export function isEmptyQuery(q: HostQuery): boolean {
  return !q.text.length && !q.fields.some((f) => f.values.length);
}

/** Context the pure matcher can't know by itself. */
export interface MatchContext {
  connected?: (h: T.Host) => boolean;
}

function fieldMatches(lib: T.Library, h: T.Host, key: QueryField, v: string, ctx: MatchContext): boolean {
  switch (key) {
    case 'tag':
      return h.tags.some((t) => t.toLowerCase().includes(v));
    case 'user':
      return effectiveUser(lib, h).user.toLowerCase().includes(v);
    case 'env':
      return ENV_NAMES[hostEnv(lib, h)].some((n) => n.startsWith(v));
    case 'folder':
      return folderChain(lib, h.folderId).some((f) => f.name.toLowerCase().includes(v));
    case 'port':
      return String(effectivePort(lib, h)) === v;
    case 'is': {
      const flag = Object.keys(IS_FLAGS).find((k) => IS_FLAGS[k].some((n) => n.startsWith(v)));
      if (flag === 'fav') return h.favorite;
      if (flag === 'prod') return hostEnv(lib, h) === 'production';
      if (flag === 'staging') return hostEnv(lib, h) === 'staging';
      if (flag === 'dev') return hostEnv(lib, h) === 'dev';
      if (flag === 'connected') return !!ctx.connected?.(h);
      return false;
    }
  }
}

function haystack(lib: T.Library, h: T.Host): string {
  const env = hostEnv(lib, h);
  return [h.label, h.address, effectiveUser(lib, h).user, h.tags.join(' '), h.notes, folderPath(lib, h.folderId), env === 'none' ? '' : env].join('\n').toLowerCase();
}

/** Does the host match a parsed query? */
export function matchesQuery(lib: T.Library, h: T.Host, q: HostQuery, ctx: MatchContext = {}): boolean {
  for (const f of q.fields) {
    if (!f.values.length) continue;
    const hit = f.values.some((v) => fieldMatches(lib, h, f.key, v, ctx));
    if (hit === f.negate) return false;
  }
  if (!q.text.length) return true;
  const hay = haystack(lib, h);
  const label = h.label.toLowerCase();
  return q.text.every((term) => hay.includes(term) || fuzzy(label, term));
}

/** How well the free text matches (higher is better); for ranking matches. */
export function hostScore(lib: T.Library, h: T.Host, q: HostQuery): number {
  if (!q.text.length) return 1;
  const label = h.label.toLowerCase();
  const addr = h.address.toLowerCase();
  let s = 0;
  for (const t of q.text) {
    if (label === t) s += 120;
    else if (label.startsWith(t)) s += 90;
    else if (label.includes(t)) s += 70 - Math.min(20, label.indexOf(t));
    else if (addr.startsWith(t)) s += 60;
    else if (addr.includes(t)) s += 45;
    else if (h.tags.some((x) => x.toLowerCase().startsWith(t))) s += 35;
    else if (effectiveUser(lib, h).user.toLowerCase().startsWith(t)) s += 30;
    else if (folderPath(lib, h.folderId).toLowerCase().includes(t)) s += 25;
    else if (fuzzy(label, t)) s += 20;
    else s += 10;
  }
  return s / q.text.length;
}

/** Search across label, address, user, tags, notes and folder, with field filters. */
export function hostMatches(lib: T.Library, h: T.Host, query: string, ctx: MatchContext = {}): boolean {
  return matchesQuery(lib, h, parseHostQuery(query), ctx);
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
    if (e < 0) throw new Error(t('hosts.snippet.unclosed'));
    const name = after.slice(0, e).trim();
    const v = vars[name];
    if (v === undefined || v === '') throw new Error(t('hosts.snippet.noValue', { placeholder: `{{${name}}}` }));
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
  {
    id: 'ed25519',
    label: 'Ed25519',
    get hint() {
      return t('hosts.keyAlgo.ed25519');
    },
  },
  {
    id: 'ecdsa-p256',
    label: 'ECDSA P-256',
    get hint() {
      return t('hosts.keyAlgo.ecdsaP256');
    },
  },
  {
    id: 'ecdsa-p384',
    label: 'ECDSA P-384',
    get hint() {
      return t('hosts.keyAlgo.ecdsaP384');
    },
  },
  {
    id: 'rsa-3072',
    label: 'RSA 3072',
    get hint() {
      return t('hosts.keyAlgo.rsa3072');
    },
  },
  {
    id: 'rsa-4096',
    label: 'RSA 4096',
    get hint() {
      return t('hosts.keyAlgo.rsa4096');
    },
  },
];

/** Chip text and class for a key warning code from the backend. */
export function keyWarning(w: string): { text: string; cls: string; title: string } {
  switch (w) {
    case 'weak':
      return { text: t('hosts.keyWarning.weak'), cls: 'warn', title: t('hosts.keyWarning.weakTitle') };
    case 'noPassphrase':
      return { text: t('hosts.keyWarning.noPassphrase'), cls: 'warn', title: t('hosts.keyWarning.noPassphraseTitle') };
    case 'sha1Only':
      return { text: t('hosts.keyWarning.sha1Only'), cls: 'warn', title: t('hosts.keyWarning.sha1OnlyTitle') };
    default:
      return { text: w, cls: 'warn', title: w };
  }
}

// ------------------------------------------------------------------ misc

/** Day-level date for a millisecond timestamp. */
export function fmtDay(ms: number | null | undefined): string {
  if (!ms) return '—';
  return fmtDayIntl(ms);
}

/** Toast text for an import or restore: what changed on the way in, then what was left out. */
export function importDetail(r: T.ImportReport): string {
  const parts = [...r.notes];
  if (r.skipped.length) parts.push(t('common.importDetail.skipped', { count: r.skipped.length, list: `${r.skipped.slice(0, 3).join('; ')}${r.skipped.length > 3 ? '…' : '.'}` }));
  return parts.join(' ');
}

export function isValidPort(n: unknown): boolean {
  return typeof n === 'number' && Number.isInteger(n) && n >= 1 && n <= 65535;
}

export function deepCopy<V>(v: V): V {
  return JSON.parse(JSON.stringify(v)) as V;
}
