<script lang="ts">
  // Side-by-side view of the server's version (left) and the user's edits (right).
  import Icon from '../../components/Icon.svelte';
  import { diffLines, sideBySide, splitLines, countHunks, type DiffRow } from '../../lib/diff';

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
    onkeep: () => void;
    onsavemine: () => void;
  } = $props();

  const CTX = 3;

  type Item = { t: 'row'; r: DiffRow } | { t: 'skip'; key: number; count: number };

  const a = $derived(splitLines(server));
  const b = $derived(splitLines(mine));
  const rows = $derived(sideBySide(diffLines(a, b)));
  const hunks = $derived(countHunks(rows));
  let expanded = $state.raw<Set<number>>(new Set());

  const items = $derived.by(() => {
    const out: Item[] = [];
    let i = 0;
    while (i < rows.length) {
      if (rows[i].kind !== 'eq') {
        out.push({ t: 'row', r: rows[i] });
        i++;
        continue;
      }
      let j = i;
      while (j < rows.length && rows[j].kind === 'eq') j++;
      const head = i === 0 ? 0 : CTX;
      const tail = j === rows.length ? 0 : CTX;
      if (j - i > head + tail + 2 && !expanded.has(i)) {
        for (let k = i; k < i + head; k++) out.push({ t: 'row', r: rows[k] });
        out.push({ t: 'skip', key: i, count: j - i - head - tail });
        for (let k = j - tail; k < j; k++) out.push({ t: 'row', r: rows[k] });
      } else {
        for (let k = i; k < j; k++) out.push({ t: 'row', r: rows[k] });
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

  const changedAt = $derived(serverMtime ? new Date(serverMtime * 1000).toLocaleTimeString([], { hour: '2-digit', minute: '2-digit' }) : null);
</script>

<div class="wrap">
  <div class="banner warn">
    <Icon name="bell" size={15} />
    <span class="grow">
      This file changed on the server while you were editing it{changedAt ? ` (at ${changedAt})` : ''}. Review the differences before saving.
    </span>
    <span class="mut nowrap">{hunks ? `${hunks} change${hunks === 1 ? '' : 's'}` : 'Same content'}</span>
  </div>

  <div class="card diff">
    <div class="dh">
      <div>On the server{changedAt ? ` · changed ${changedAt}` : ''}</div>
      <div>Your version · unsaved</div>
    </div>
    <div class="body scroll selectable">
      {#if !hunks}
        <div class="same mut">The text is identical; only the file's modification time changed. Saving yours is safe.</div>
      {/if}
      {#each items as it, n (n)}
        {#if it.t === 'skip'}
          <button class="skip" onclick={() => expand(it.key)}>
            <Icon name="chevd" size={12} />{it.count} unchanged line{it.count === 1 ? '' : 's'}
          </button>
        {:else}
          {@const r = it.r}
          <div class="row">
            {#if r.a === null}
              <div class="ln gap"><i></i><span> </span></div>
            {:else}
              <div class="ln" class:th={r.kind !== 'eq'}><i>{r.a + 1}</i><span>{a[r.a] || ' '}</span></div>
            {/if}
            {#if r.b === null}
              <div class="ln gap"><i></i><span> </span></div>
            {:else}
              <div class="ln" class:me={r.kind !== 'eq'}><i>{r.b + 1}</i><span>{b[r.b] || ' '}</span></div>
            {/if}
          </div>
        {/if}
      {/each}
    </div>
  </div>

  <div class="acts">
    <span class="legend"><i class="sw th"></i>Only on the server <i class="sw me"></i>Only in yours</span>
    <span class="grow"></span>
    <button class="btn ghost" onclick={ontake} disabled={busy}><Icon name="download" size={14} />Take server version</button>
    <button class="btn" onclick={onkeep} disabled={busy}><Icon name="edit" size={14} />Keep editing</button>
    <button class="btn pri" onclick={onsavemine} disabled={busy}>
      {#if busy}<span class="spinner"></span>{:else}<Icon name={sudo ? 'lock' : 'check'} size={14} />{/if}Save mine{sudo ? ' with sudo' : ''}
    </button>
  </div>
</div>

<style>
  .wrap { flex: 1; min-height: 0; display: flex; flex-direction: column; gap: 12px; padding: 14px 18px; }
  .banner :global(svg) { color: var(--warn); flex: none; }
  .diff { flex: 1; min-height: 0; }
  .dh { display: grid; grid-template-columns: 1fr 1fr; flex: none; border-bottom: 1px solid var(--line); }
  .dh > div { font: 600 11px var(--ui); text-transform: uppercase; letter-spacing: 0.06em; color: var(--muted); padding: 8px 12px; }
  .dh > div + div { border-left: 1px solid var(--line); }
  .body { flex: 1; min-height: 0; font: 12px/1.7 var(--mono); }
  .row { display: grid; grid-template-columns: minmax(0, 1fr) minmax(0, 1fr); }
  .ln { display: flex; min-width: 0; padding-right: 10px; }
  .row > .ln + .ln { border-left: 1px solid var(--line); }
  .ln i { font-style: normal; width: 44px; flex: none; text-align: right; padding-right: 12px; color: var(--muted); opacity: 0.6; user-select: none; -webkit-user-select: none; }
  .ln span { white-space: pre-wrap; word-break: break-all; min-width: 0; color: var(--fg); }
  .ln.th { background: rgba(227, 179, 65, 0.12); }
  .ln.me { background: rgba(63, 185, 80, 0.13); }
  .ln.gap { background: repeating-linear-gradient(135deg, transparent 0 6px, var(--line2) 6px 7px); }
  .skip { display: flex; align-items: center; justify-content: center; gap: 6px; width: 100%; padding: 3px 0; background: var(--soft2); border: none; border-top: 1px solid var(--line2); border-bottom: 1px solid var(--line2); color: var(--muted); font: 11.5px var(--ui); cursor: pointer; }
  .skip:hover { color: var(--fg); background: var(--soft); }
  .same { padding: 10px 14px; font-family: var(--ui); font-size: 12.5px; border-bottom: 1px solid var(--line2); }
  .acts { display: flex; gap: 8px; align-items: center; flex: none; }
  .legend { display: flex; align-items: center; gap: 6px; font-size: 11.5px; color: var(--muted); }
  .sw { width: 10px; height: 10px; border-radius: 3px; display: inline-block; }
  .sw.th { background: rgba(227, 179, 65, 0.5); }
  .sw.me { background: rgba(63, 185, 80, 0.5); margin-left: 8px; }
</style>
