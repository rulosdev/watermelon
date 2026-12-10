<script lang="ts">
  // Side-by-side view of the server's version (left) and the user's edits (right). Each
  // change can be taken from either side; the result is saved or edited further.
  import Icon from '../../components/Icon.svelte';
  import { fmtTime, t } from '../../lib/i18n.svelte';
  import { diffLines, sideBySide, splitLines, countHunks, hunkIndex, mergeHunks, type DiffRow } from '../../lib/diff';

  let {
    server,
    mine,
    serverMtime = null,
    sudo = false,
    busy = false,
    ontake,
    onkeep,
    onsavemine,
  }: {
    server: string;
    mine: string;
    serverMtime?: number | null;
    sudo?: boolean;
    busy?: boolean;
    ontake: () => void;
    /** back to the editor; `merged` is set when some changes were taken from the server */
    onkeep: (merged: string | null) => void;
    /** save; `merged` is set when some changes were taken from the server */
    onsavemine: (merged: string | null) => void;
  } = $props();

  const CTX = 3;

  type Item = { t: 'row'; r: DiffRow; i: number } | { t: 'skip'; key: number; count: number };

  const a = $derived(splitLines(server));
  const b = $derived(splitLines(mine));
  const rows = $derived(sideBySide(diffLines(a, b)));
  const hunks = $derived(countHunks(rows));
  const hunkOf = $derived(hunkIndex(rows));
  let expanded = $state.raw<Set<number>>(new Set());
  /** hunks taken from the server; every other one keeps the user's lines */
  let fromServer = $state.raw<Set<number>>(new Set());
  const mixed = $derived(fromServer.size > 0);

  const items = $derived.by(() => {
    const out: Item[] = [];
    let i = 0;
    while (i < rows.length) {
      if (rows[i].kind !== 'eq') {
        out.push({ t: 'row', r: rows[i], i });
        i++;
        continue;
      }
      let j = i;
      while (j < rows.length && rows[j].kind === 'eq') j++;
      const head = i === 0 ? 0 : CTX;
      const tail = j === rows.length ? 0 : CTX;
      if (j - i > head + tail + 2 && !expanded.has(i)) {
        for (let k = i; k < i + head; k++) out.push({ t: 'row', r: rows[k], i: k });
        out.push({ t: 'skip', key: i, count: j - i - head - tail });
        for (let k = j - tail; k < j; k++) out.push({ t: 'row', r: rows[k], i: k });
      } else {
        for (let k = i; k < j; k++) out.push({ t: 'row', r: rows[k], i: k });
      }
      i = j;
    }
    return out;
  });

  function expand(key: number) {
    const next = new Set(expanded);
    next.add(key);
    expanded = next;
  }

  function choose(h: number, server: boolean) {
    const next = new Set(fromServer);
    if (server) next.add(h);
    else next.delete(h);
    fromServer = next;
  }

  function chooseAll(server: boolean) {
    fromServer = server ? new Set(Array.from({ length: hunks }, (_, i) => i)) : new Set();
  }

  function merged(): string | null {
    if (!mixed) return null;
    const chosen = fromServer;
    return mergeHunks(a, b, rows, (h) => chosen.has(h), mine);
  }

  const changedAt = $derived(serverMtime ? fmtTime(serverMtime * 1000) : null);
</script>

<div class="wrap">
  <div class="banner warn">
    <Icon name="bell" size={15} />
    <span class="grow">
      {changedAt ? t('editor.diff.bannerAt', { time: changedAt }) : t('editor.diff.banner')}
    </span>
    <span class="mut nowrap">
      {hunks ? (mixed ? t('editor.diff.changesMixed', { count: hunks, server: fromServer.size }) : t('editor.diff.changes', { count: hunks })) : t('editor.diff.same')}
    </span>
  </div>

  <div class="card diff">
    <div class="dh">
      <div>
        <span class="grow">{changedAt ? t('editor.diff.serverSideAt', { time: changedAt }) : t('editor.diff.serverSide')}</span>
        {#if hunks > 1}<button class="all" onclick={() => chooseAll(true)} disabled={fromServer.size === hunks}>{t('editor.diff.useAll')}</button>{/if}
      </div>
      <div>
        <span class="grow">{t('editor.diff.mineSide')}</span>
        {#if hunks > 1}<button class="all" onclick={() => chooseAll(false)} disabled={!mixed}>{t('editor.diff.useAll')}</button>{/if}
      </div>
    </div>
    <div class="body scroll selectable">
      {#if !hunks}
        <div class="same mut">{t('editor.diff.identical')}</div>
      {/if}
      {#each items as it, n (n)}
        {#if it.t === 'skip'}
          <button class="skip" onclick={() => expand(it.key)}>
            <Icon name="chevd" size={12} />{t('editor.diff.unchanged', { count: it.count })}
          </button>
        {:else}
          {@const r = it.r}
          {@const h = hunkOf[it.i]}
          {@const srv = h >= 0 && fromServer.has(h)}
          {#if h >= 0 && (it.i === 0 || hunkOf[it.i - 1] !== h)}
            <div class="hh">
              <div>
                <button class="pick" class:on={srv} aria-pressed={srv} onclick={() => choose(h, true)}><Icon name={srv ? 'check' : 'left'} size={11} />{t('editor.diff.useServer')}</button>
              </div>
              <div>
                <button class="pick" class:on={!srv} aria-pressed={!srv} onclick={() => choose(h, false)}><Icon name={!srv ? 'check' : 'right'} size={11} />{t('editor.diff.keepMine')}</button>
              </div>
            </div>
          {/if}
          <div class="row">
            {#if r.a === null}
              <div class="ln gap"><i></i><span> </span></div>
            {:else}
              <div class="ln" class:th={r.kind !== 'eq'} class:off={h >= 0 && !srv}><i>{r.a + 1}</i><span>{a[r.a] || ' '}</span></div>
            {/if}
            {#if r.b === null}
              <div class="ln gap"><i></i><span> </span></div>
            {:else}
              <div class="ln" class:me={r.kind !== 'eq'} class:off={srv}><i>{r.b + 1}</i><span>{b[r.b] || ' '}</span></div>
            {/if}
          </div>
        {/if}
      {/each}
    </div>
  </div>

  <div class="acts">
    <span class="legend"><i class="sw th"></i>{t('editor.diff.onlyServer')} <i class="sw me"></i>{t('editor.diff.onlyMine')}</span>
    <span class="grow"></span>
    <button class="btn ghost" onclick={ontake} disabled={busy}><Icon name="download" size={14} />{t('editor.diff.takeServer')}</button>
    <button class="btn" onclick={() => onkeep(merged())} disabled={busy}><Icon name="edit" size={14} />{mixed ? t('editor.diff.editMerge') : t('editor.diff.keepEditing')}</button>
    <button class="btn pri" onclick={() => onsavemine(merged())} disabled={busy}>
      {#if busy}<span class="spinner"></span>{:else}<Icon name={sudo ? 'lock' : 'check'} size={14} />{/if}{mixed ? (sudo ? t('editor.diff.saveMergedSudo') : t('editor.diff.saveMerged')) : sudo ? t('editor.diff.saveMineSudo') : t('editor.diff.saveMine')}
    </button>
  </div>
</div>

<style>
  .wrap { flex: 1; min-height: 0; display: flex; flex-direction: column; gap: 12px; padding: 14px 18px; }
  .banner :global(svg) { color: var(--warn); flex: none; }
  .diff { flex: 1; min-height: 0; }
  .dh { display: grid; grid-template-columns: 1fr 1fr; flex: none; border-bottom: 1px solid var(--line); }
  .dh > div { display: flex; align-items: center; gap: 8px; font: 600 11px var(--ui); text-transform: uppercase; letter-spacing: 0.06em; color: var(--muted); padding: 6px 8px 6px 12px; min-height: 31px; }
  .dh > div + div { border-left: 1px solid var(--line); }
  .all { background: none; border: 1px solid var(--line); border-radius: 5px; padding: 2px 7px; font: 600 10.5px var(--ui); letter-spacing: 0.02em; text-transform: none; color: var(--muted); cursor: pointer; transition: color var(--t-fast) var(--ease-out), border-color var(--t-fast) var(--ease-out); }
  .all:hover:not(:disabled) { color: var(--fg); border-color: color-mix(in srgb, var(--muted) 50%, var(--line)); }
  .all:disabled { opacity: 0.4; cursor: default; }
  .body { flex: 1; min-height: 0; font: 12px/1.7 var(--mono); }
  .row { display: grid; grid-template-columns: minmax(0, 1fr) minmax(0, 1fr); }
  .ln { display: flex; min-width: 0; padding-right: 10px; transition: opacity var(--t-base) var(--ease-out); }
  .row > .ln + .ln { border-left: 1px solid var(--line); }
  .ln i { font-style: normal; width: 44px; flex: none; text-align: right; padding-right: 12px; color: var(--muted); opacity: 0.6; user-select: none; -webkit-user-select: none; }
  .ln span { white-space: pre-wrap; word-break: break-all; min-width: 0; color: var(--fg); }
  .ln.th { background: rgba(227, 179, 65, 0.12); }
  .ln.me { background: rgba(63, 185, 80, 0.13); }
  /* the side that won't be kept for this change */
  .ln.off { opacity: 0.42; }
  .ln.off span { text-decoration: line-through; text-decoration-color: color-mix(in srgb, var(--muted) 60%, transparent); }
  .ln.gap { background: repeating-linear-gradient(135deg, transparent 0 6px, var(--line2) 6px 7px); }
  .hh { display: grid; grid-template-columns: minmax(0, 1fr) minmax(0, 1fr); border-top: 1px solid var(--line2); background: var(--soft2); }
  .hh > div { padding: 3px 8px 3px 44px; }
  .hh > div + div { border-left: 1px solid var(--line); }
  .pick { display: inline-flex; align-items: center; gap: 5px; background: none; border: 1px solid transparent; border-radius: 5px; padding: 1px 8px; font: 600 11px var(--ui); color: var(--muted); cursor: pointer; transition: color var(--t-fast) var(--ease-out), background-color var(--t-fast) var(--ease-out), border-color var(--t-fast) var(--ease-out); }
  .pick:hover { color: var(--fg); border-color: var(--line); }
  .pick.on { color: var(--fg); background: var(--card); border-color: var(--line); }
  .skip { display: flex; align-items: center; justify-content: center; gap: 6px; width: 100%; padding: 3px 0; background: var(--soft2); border: none; border-top: 1px solid var(--line2); border-bottom: 1px solid var(--line2); color: var(--muted); font: 11.5px var(--ui); cursor: pointer; }
  .skip:hover { color: var(--fg); background: var(--soft); }
  .same { padding: 10px 14px; font-family: var(--ui); font-size: 12.5px; border-bottom: 1px solid var(--line2); }
  .acts { display: flex; gap: 8px; align-items: center; flex: none; }
  .legend { display: flex; align-items: center; gap: 6px; font-size: 11.5px; color: var(--muted); }
  .sw { width: 10px; height: 10px; border-radius: 3px; display: inline-block; }
  .sw.th { background: rgba(227, 179, 65, 0.5); }
  .sw.me { background: rgba(63, 185, 80, 0.5); margin-left: 8px; }
</style>
