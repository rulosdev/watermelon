// Line diff (Myers O(ND) with common prefix/suffix trimming) and a side-by-side
// layout for the editor's conflict view. Pure functions, no dependencies.

export type DiffOp =
  | { t: 'eq'; a: number; b: number }
  | { t: 'del'; a: number }
  | { t: 'ins'; b: number };

/** One visual row of a side-by-side diff. `null` on a side means a gap. */
export interface DiffRow {
  kind: 'eq' | 'chg' | 'del' | 'ins';
  a: number | null;
  b: number | null;
}

export function splitLines(text: string): string[] {
  if (text === '') return [];
  const lines = text.split(/\r\n|\n|\r/);
  // a trailing newline does not start another line
  if (lines.length && lines[lines.length - 1] === '') lines.pop();
  return lines;
}

/**
 * Diffs two line arrays. When the edit distance exceeds `maxD` the middle part
 * is reported as one replaced block, which keeps time and memory bounded.
 */
export function diffLines(a: string[], b: string[], maxD = 1500): DiffOp[] {
  let pre = 0;
  while (pre < a.length && pre < b.length && a[pre] === b[pre]) pre++;
  let suf = 0;
  while (suf < a.length - pre && suf < b.length - pre && a[a.length - 1 - suf] === b[b.length - 1 - suf]) suf++;

  // intern lines so the inner loop compares integers
  const ids = new Map<string, number>();
  const intern = (s: string) => {
    let v = ids.get(s);
    if (v === undefined) {
      v = ids.size;
      ids.set(s, v);
    }
    return v;
  };
  const A = Int32Array.from(a.slice(pre, a.length - suf), intern);
  const B = Int32Array.from(b.slice(pre, b.length - suf), intern);

  const out: DiffOp[] = [];
  for (let i = 0; i < pre; i++) out.push({ t: 'eq', a: i, b: i });
  const mid = myers(A, B, maxD);
  if (mid) {
    for (const op of mid) {
      if (op.t === 'eq') out.push({ t: 'eq', a: op.a + pre, b: op.b + pre });
      else if (op.t === 'del') out.push({ t: 'del', a: op.a + pre });
      else out.push({ t: 'ins', b: op.b + pre });
    }
  } else {
    for (let i = 0; i < A.length; i++) out.push({ t: 'del', a: i + pre });
    for (let j = 0; j < B.length; j++) out.push({ t: 'ins', b: j + pre });
  }
  const ea = a.length - suf;
  const eb = b.length - suf;
  for (let i = 0; i < suf; i++) out.push({ t: 'eq', a: ea + i, b: eb + i });
  return out;
}

function myers(A: Int32Array, B: Int32Array, maxD: number): DiffOp[] | null {
  const n = A.length;
  const m = B.length;
  if (n === 0 && m === 0) return [];
  if (n === 0) return Array.from({ length: m }, (_, j) => ({ t: 'ins' as const, b: j }));
  if (m === 0) return Array.from({ length: n }, (_, i) => ({ t: 'del' as const, a: i }));

  const max = n + m;
  const off = max + 1;
  const v = new Int32Array(2 * max + 3);
  // trace[d] holds v[-(d+1) .. d+1] as it was before step d
  const trace: Int32Array[] = [];
  let found = -1;

  outer: for (let d = 0; d <= max; d++) {
    if (d > maxD) return null;
    trace.push(v.slice(off - d - 1, off + d + 2));
    for (let k = -d; k <= d; k += 2) {
      let x: number;
      if (k === -d || (k !== d && v[off + k - 1] < v[off + k + 1])) x = v[off + k + 1];
      else x = v[off + k - 1] + 1;
      let y = x - k;
      while (x < n && y < m && A[x] === B[y]) {
        x++;
        y++;
      }
      v[off + k] = x;
      if (x >= n && y >= m) {
        found = d;
        break outer;
      }
    }
  }
  if (found < 0) return null;

  const rev: DiffOp[] = [];
  let x = n;
  let y = m;
  for (let d = found; d >= 0; d--) {
    const t = trace[d];
    const at = (k: number) => t[k + d + 1];
    const k = x - y;
    let prevK: number;
    if (k === -d || (k !== d && at(k - 1) < at(k + 1))) prevK = k + 1;
    else prevK = k - 1;
    const prevX = at(prevK);
    const prevY = prevX - prevK;
    while (x > prevX && y > prevY) {
      x--;
      y--;
      rev.push({ t: 'eq', a: x, b: y });
    }
    if (d > 0) {
      if (x === prevX) rev.push({ t: 'ins', b: prevY });
      else rev.push({ t: 'del', a: prevX });
    }
    x = prevX;
    y = prevY;
  }
  return rev.reverse();
}

/**
 * Aligns a diff into rows: unchanged lines side by side, and each changed block
 * paired line by line with gaps on the shorter side.
 */
export function sideBySide(ops: DiffOp[]): DiffRow[] {
  const rows: DiffRow[] = [];
  let dels: number[] = [];
  let ins: number[] = [];
  const flush = () => {
    const n = Math.max(dels.length, ins.length);
    for (let i = 0; i < n; i++) {
      const a = i < dels.length ? dels[i] : null;
      const b = i < ins.length ? ins[i] : null;
      rows.push({ kind: a !== null && b !== null ? 'chg' : a !== null ? 'del' : 'ins', a, b });
    }
    dels = [];
    ins = [];
  };
  for (const op of ops) {
    if (op.t === 'eq') {
      if (dels.length || ins.length) flush();
      rows.push({ kind: 'eq', a: op.a, b: op.b });
    } else if (op.t === 'del') dels.push(op.a);
    else ins.push(op.b);
  }
  flush();
  return rows;
}

/** Number of changed blocks (hunks) in a row list. */
export function countHunks(rows: DiffRow[]): number {
  let n = 0;
  let inHunk = false;
  for (const r of rows) {
    if (r.kind !== 'eq' && !inHunk) n++;
    inHunk = r.kind !== 'eq';
  }
  return n;
}

/** For each row, the index of the hunk it belongs to, or -1 for unchanged rows. */
export function hunkIndex(rows: DiffRow[]): Int32Array {
  const out = new Int32Array(rows.length).fill(-1);
  let h = -1;
  let inHunk = false;
  for (let i = 0; i < rows.length; i++) {
    if (rows[i].kind === 'eq') {
      inHunk = false;
      continue;
    }
    if (!inHunk) h++;
    inHunk = true;
    out[i] = h;
  }
  return out;
}

/** The line ending a text mostly uses ("\n" when it has none). */
export function eolOf(text: string): '\n' | '\r\n' | '\r' {
  let crlf = 0;
  let lf = 0;
  let cr = 0;
  const n = Math.min(text.length, 2_000_000);
  for (let i = 0; i < n; i++) {
    const c = text.charCodeAt(i);
    if (c === 13) {
      if (text.charCodeAt(i + 1) === 10) {
        crlf++;
        i++;
      } else cr++;
    } else if (c === 10) lf++;
  }
  if (crlf && crlf >= lf && crlf >= cr) return '\r\n';
  if (cr > lf) return '\r';
  return '\n';
}

/**
 * Builds a merged text from a side-by-side diff: unchanged lines as they are, and for
 * every hunk either the server's lines (`a`) or the user's (`b`). Line endings and the
 * final newline follow the user's version.
 */
export function mergeHunks(a: string[], b: string[], rows: DiffRow[], useServer: (hunk: number) => boolean, mine: string): string {
  const hunks = hunkIndex(rows);
  const out: string[] = [];
  for (let i = 0; i < rows.length; i++) {
    const r = rows[i];
    const h = hunks[i];
    if (h < 0) {
      if (r.b !== null) out.push(b[r.b]);
    } else if (useServer(h)) {
      if (r.a !== null) out.push(a[r.a]);
    } else if (r.b !== null) out.push(b[r.b]);
  }
  const eol = eolOf(mine);
  const trailing = /(\r\n|\n|\r)$/.test(mine);
  return out.join(eol) + (out.length && trailing ? eol : '');
}
