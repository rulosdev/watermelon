// Helpers shared by FilePane and the SFTP section: paths, icons, name display.

import type { FileEntry } from '../../lib/types';
import { t } from '../../lib/i18n.svelte';
// The core's list of characters that disguise names, so both sides escape the same ones.
import unsafeCharsJson from '../../../crates/wm-core/src/unsafe_chars.json?raw';

/** Custom drag type carrying `{ hostId, paths }` between file panes. */
export const WM_MIME = 'application/x-wm-files';

export interface DragPayload {
  hostId: string | null;
  paths: string[];
}

/** The drag in progress inside this window. `dragover` cannot read the payload, so panes look here. */
export const drag: { current: (DragPayload & { pane: number; dir: string }) | null } = { current: null };

let paneSeq = 0;
export const nextPaneId = () => ++paneSeq;

export function parsePayload(raw: string): DragPayload | null {
  try {
    const v = JSON.parse(raw) as unknown;
    if (!v || typeof v !== 'object') return null;
    const o = v as Record<string, unknown>;
    const hostId = o.hostId === null ? null : typeof o.hostId === 'string' ? o.hostId : undefined;
    if (hostId === undefined || !Array.isArray(o.paths)) return null;
    const paths = o.paths.filter((p): p is string => typeof p === 'string' && p.length > 0);
    return paths.length ? { hostId, paths } : null;
  } catch {
    return null;
  }
}

// ------------------------------------------------------------------ paths

/** Windows-style local paths use backslashes; everything else uses '/'. */
export function sepOf(p: string): '/' | '\\' {
  return p.includes('\\') && !p.includes('/') ? '\\' : '/';
}

export function joinPath(dir: string, name: string): string {
  const s = sepOf(dir);
  return dir.endsWith(s) ? dir + name : dir + s + name;
}

export function parentPath(p: string): string {
  const s = sepOf(p);
  if (s === '/') {
    const t = p.replace(/\/+$/, '');
    if (!t) return '/';
    const i = t.lastIndexOf('/');
    return i <= 0 ? '/' : t.slice(0, i);
  }
  const t = p.replace(/\\+$/, '');
  const i = t.lastIndexOf('\\');
  if (i < 0) return /^[A-Za-z]:$/.test(t) ? t + '\\' : p;
  const head = t.slice(0, i);
  return /^[A-Za-z]:$/.test(head) ? head + '\\' : head || '\\';
}

export function baseName(p: string): string {
  const s = sepOf(p);
  const t = p.length > 1 ? p.replace(s === '/' ? /\/+$/ : /\\+$/, '') : p;
  return t.slice(t.lastIndexOf(s) + 1) || t;
}

export function isRoot(p: string): boolean {
  return parentPath(p) === p || p === '/';
}

export function crumbs(p: string): { label: string; path: string }[] {
  if (!p) return [];
  const s = sepOf(p);
  const out: { label: string; path: string }[] = [];
  if (s === '/') {
    out.push({ label: '/', path: '/' });
    let acc = '';
    for (const part of p.split('/').filter(Boolean)) {
      acc += '/' + part;
      out.push({ label: part, path: acc });
    }
    return out;
  }
  const parts = p.split('\\').filter(Boolean);
  let acc = '';
  parts.forEach((part, i) => {
    acc = i === 0 ? part + '\\' : joinPath(acc, part);
    out.push({ label: part, path: acc });
  });
  return out;
}

// ------------------------------------------------------------------ entries

export function isDirLike(e: FileEntry): boolean {
  return e.kind === 'dir' || (e.kind === 'symlink' && e.targetIsDir);
}

export function extOf(name: string): string {
  const n = name.toLowerCase();
  const i = n.lastIndexOf('.');
  return i > 0 ? n.slice(i + 1) : '';
}

const IMAGE = new Set(['png', 'jpg', 'jpeg', 'gif', 'webp', 'bmp', 'ico', 'svg', 'tif', 'tiff', 'avif', 'heic']);
const ARCHIVE = new Set(['zip', 'tar', 'gz', 'tgz', 'bz2', 'tbz2', 'xz', 'txz', 'zst', '7z', 'rar', 'deb', 'rpm', 'apk', 'jar', 'war', 'iso']);
const CODE = new Set([
  'js', 'mjs', 'cjs', 'jsx', 'ts', 'tsx', 'json', 'yaml', 'yml', 'toml', 'py', 'rb', 'rs', 'go', 'java', 'kt', 'c', 'h', 'cc', 'cpp', 'hpp',
  'cs', 'php', 'html', 'htm', 'css', 'scss', 'less', 'xml', 'sql', 'sh', 'bash', 'zsh', 'fish', 'ps1', 'lua', 'pl', 'swift', 'vue', 'svelte',
  'conf', 'ini', 'cfg', 'env', 'tf', 'hcl', 'nginx', 'service', 'dockerfile', 'md', 'markdown',
]);
const TEXT = new Set([
  ...CODE, 'txt', 'log', 'csv', 'tsv', 'properties', 'cnf', 'timer', 'socket', 'mount', 'target', 'path', 'rules', 'list', 'lock', 'gradle',
  'j2', 'tpl', 'tmpl', 'patch', 'diff', 'rst', 'adoc', 'pem', 'crt', 'pub', 'csr', 'gitignore', 'gitattributes', 'editorconfig', 'htaccess',
  'desktop', 'repo', 'sample', 'example', 'dist', 'bak', 'old', 'orig', 'cron', 'r', 'ex', 'exs', 'erl', 'hs', 'ml', 'scala', 'clj', 'dart',
]);
const BINARY = new Set([
  ...ARCHIVE, ...IMAGE, 'pdf', 'so', 'a', 'o', 'bin', 'exe', 'dll', 'dylib', 'img', 'qcow2', 'vmdk', 'mp3', 'mp4', 'mkv', 'mov', 'avi', 'wav',
  'flac', 'ogg', 'webm', 'woff', 'woff2', 'ttf', 'otf', 'db', 'sqlite', 'sqlite3', 'pyc', 'class', 'wasm', 'dat', 'pack', 'idx', 'gpg', 'kdbx',
  'doc', 'docx', 'xls', 'xlsx', 'ppt', 'pptx', 'odt', 'ods',
]);

export function fileIcon(e: FileEntry): string {
  if (isDirLike(e)) return e.kind === 'symlink' ? 'folderOpen' : 'folder';
  if (e.kind === 'symlink') return 'link';
  const x = extOf(e.name);
  if (IMAGE.has(x)) return 'image';
  if (ARCHIVE.has(x)) return 'archive';
  if (CODE.has(x) || /^(dockerfile|makefile|containerfile|vagrantfile|jenkinsfile)$/i.test(e.name)) return 'fileCode';
  return 'file';
}

/** Files the built-in editor should open on double-click (it still refuses binaries). */
export function isTextLike(e: FileEntry, maxBytes = 5 * 1024 * 1024): boolean {
  if (isDirLike(e) || e.size > maxBytes) return false;
  const x = extOf(e.name);
  if (BINARY.has(x)) return false;
  if (TEXT.has(x) || !x) return true; // most config files have no extension
  return e.size < 1024 * 1024;
}

export function isArchive(name: string): boolean {
  return /\.(tar|tar\.gz|tgz|tar\.bz2|tbz2?|tar\.xz|txz|zip)$/i.test(name);
}

// ------------------------------------------------------------------ names

// UNSAFE: C0/C1 controls, bidi overrides/isolates and invisible characters (Trojan
// Source), the list the core refuses in names and strips from text (is_unsafe_char),
// from the same file. Global: use it with replace(), or reset lastIndex around test().
const UNSAFE_LISTS = JSON.parse(unsafeCharsJson) as { ranges: [string, string, string][]; display_only?: [string, string, string][] };
const charClass = (ranges: [string, string, string][]) => new RegExp('[' + ranges.map(([a, b]) => `\\u{${a}}-\\u{${b}}`).join('') + ']', 'gu');
export const UNSAFE = charClass(UNSAFE_LISTS.ranges);
/** UNSAFE plus the display-only joiners (ZWNJ, ZWJ): fine in Persian and emoji names,
 *  and never stripped, but shown escaped like the core's display_name does. */
const SHOWN_ESCAPED = charClass([...UNSAFE_LISTS.ranges, ...(UNSAFE_LISTS.display_only ?? [])]);

/** A file name as shown to the user: invisible and direction-changing characters are escaped. */
export function shownName(name: string): string {
  return name.replace(SHOWN_ESCAPED, (c) => `\\u{${c.codePointAt(0)!.toString(16).toUpperCase().padStart(4, '0')}}`);
}

/** True when shownName would escape something (the name gets a warning). */
export function hasUnsafeChars(name: string): boolean {
  SHOWN_ESCAPED.lastIndex = 0;
  const r = SHOWN_ESCAPED.test(name);
  SHOWN_ESCAPED.lastIndex = 0;
  return r;
}

/** Returns an error message, or null when the name can be used as a single path component. */
export function nameError(name: string, windows = false): string | null {
  if (!name.trim()) return t('files.name.empty');
  if (name === '.' || name === '..') return t('files.name.reserved');
  if (name.includes('/') || (windows && name.includes('\\'))) return t('files.name.slash');
  if (name.includes('\u0000')) return t('files.name.invalid');
  if (name.length > 255) return t('files.name.tooLong');
  return null;
}

export function octal(mode: number): string {
  return (mode & 0o7777).toString(8).padStart(3, '0');
}

export function symbolic(mode: number): string {
  const r = (b: number, c: string) => (mode & b ? c : '-');
  return (
    r(0o400, 'r') + r(0o200, 'w') + (mode & 0o4000 ? (mode & 0o100 ? 's' : 'S') : r(0o100, 'x')) +
    r(0o040, 'r') + r(0o020, 'w') + (mode & 0o2000 ? (mode & 0o010 ? 's' : 'S') : r(0o010, 'x')) +
    r(0o004, 'r') + r(0o002, 'w') + (mode & 0o1000 ? (mode & 0o001 ? 't' : 'T') : r(0o001, 'x'))
  );
}

export function kindLabel(e: FileEntry): string {
  if (e.kind === 'dir') return t('files.kind.folder');
  if (e.kind === 'symlink') return e.targetIsDir ? t('files.kind.folderLink') : t('files.kind.symlink');
  if (e.kind === 'other') return t('files.kind.special');
  const x = extOf(e.name);
  return x ? t('files.kind.ext', { ext: x.toUpperCase() }) : t('files.kind.file');
}

/**
 * Quotes a word for a shell prompt exactly like the core's `shell_quote`, so it works in
 * POSIX sh, bash, zsh *and* fish: single quotes, with `'` and `\` written as `"'"` and
 * `"\\"` between them. fish treats `\'` and `\\` inside single quotes as escapes, so a
 * backslash never appears inside the single quotes. Plain words stay bare, except ones
 * a shell would expand or read as an option (`~…`, `=…`, `-…`, `%self` in fish, `.`, `..`).
 */
export function shellQuote(p: string): string {
  if (p !== '.' && p !== '..' && /^[\w@+:,./][\w@%+=:,./~-]*$/.test(p)) return p;
  let out = "'";
  for (const c of p) out += c === "'" ? `'"'"'` : c === '\\' ? `'"\\\\"'` : c;
  return out + "'";
}

/** What a file list shows for an entry: the server's escaped form when it sent one. */
export function entryName(e: FileEntry): string {
  return e.displayName || shownName(e.name);
}

// ------------------------------------------------------------------ change notices

type DirListener = (hostId: string | null, dir: string, from: number) => void;
const dirListeners = new Set<DirListener>();

/** Tells the other file panes that `dir` (on that host, or this computer for null) changed,
 *  so a pane showing it refreshes. `from` is the pane that made the change. */
export function dirChanged(hostId: string | null, dir: string, from = 0): void {
  for (const l of dirListeners) l(hostId, dir, from);
}

export function onDirChanged(fn: DirListener): () => void {
  dirListeners.add(fn);
  return () => dirListeners.delete(fn);
}

export function sameDir(a: string, b: string): boolean {
  const t = (p: string) => (p.length > 1 ? p.replace(/[\\/]+$/, '') : p);
  return !!a && !!b && t(a) === t(b);
}
