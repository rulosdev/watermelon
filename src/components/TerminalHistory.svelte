<script lang="ts" module>
  /** Subsequence match, case-insensitive. Higher scores are better; null when `q` isn't in `text`.
   *  A plain substring wins over a scattered match; word starts and runs score extra. */
  export function fuzzyScore(text: string, q: string): { score: number; hits: number[] } | null {
    const t = text.toLowerCase();
    const s = q.toLowerCase();
    if (!s) return { score: 0, hits: [] };
    const at = t.indexOf(s);
    if (at >= 0) {
      const boundary = at === 0 || /[\s/._-]/.test(t[at - 1]);
      return { score: 1000 + (boundary ? 200 : 0) - at - t.length * 0.1, hits: Array.from({ length: s.length }, (_, i) => at + i) };
    }
    const hits: number[] = [];
    let score = 0;
    let from = 0;
    for (const ch of s) {
      const i = t.indexOf(ch, from);
      if (i < 0) return null;
      const prev = hits.length ? hits[hits.length - 1] : -2;
      if (i === prev + 1) score += 6;
      else score -= Math.min(8, i - from);
      if (i === 0 || /[\s/._-]/.test(t[i - 1])) score += 8;
      hits.push(i);
      from = i + 1;
    }
    return { score: score - t.length * 0.1, hits };
  }

  /** Splits a line into marked and plain runs, for highlighting the matched letters. */
  function runs(text: string, hits: number[]): { s: string; on: boolean }[] {
    if (!hits.length) return [{ s: text, on: false }];
    const set = new Set(hits);
    const out: { s: string; on: boolean }[] = [];
    for (let i = 0; i < text.length; i++) {
      const on = set.has(i);
      const last = out[out.length - 1];
      if (last && last.on === on) last.s += text[i];
      else out.push({ s: text[i], on });
    }
    return out;
  }
</script>

<script lang="ts">
  // unique per overlay: split panes can each have one open
  const uid = `wm-hist-${Math.random().toString(36).slice(2, 9)}`;
  // Command history search for a server terminal: newest first, fuzzy filter, Enter inserts.
  import { onMount, tick, untrack } from 'svelte';
  import Icon from './Icon.svelte';
  import { api, errorMessage } from '../lib/api';
  import { store } from '../lib/state.svelte';
  import { dropIn, liftOut } from '../lib/motion';
  import { fmtNumber, t } from '../lib/i18n.svelte';

  let {
    hostId,
    query = '',
    onpick,
    onclose,
  }: {
    hostId: string;
    /** what was already typed at the prompt */
    query?: string;
    onpick: (command: string) => void;
    onclose: () => void;
  } = $props();

  const LIMIT = 300;

  let items = $state.raw<string[]>([]);
  let loading = $state(true);
  let error = $state<string | null>(null);
  let q = $state(untrack(() => query));
  let cur = $state(0);
  let box = $state<HTMLDivElement>();
  let input = $state<HTMLInputElement>();
  let listEl = $state<HTMLDivElement>();

  const results = $derived.by(() => {
    const s = q.trim();
    if (!s) return items.slice(0, LIMIT).map((text) => ({ text, hits: [] as number[] }));
    const out: { text: string; hits: number[]; score: number }[] = [];
    items.forEach((text, i) => {
      const m = fuzzyScore(text, s);
      // recency breaks ties and nudges close scores
      if (m) out.push({ text, hits: m.hits, score: m.score - i * 0.05 });
    });
    out.sort((a, b) => b.score - a.score);
    return out.slice(0, LIMIT);
  });

  $effect(() => {
    void q;
    cur = 0;
  });

  $effect(() => {
    const i = cur;
    const el = listEl?.querySelector<HTMLElement>(`[data-i="${i}"]`);
    el?.scrollIntoView({ block: 'nearest' });
  });

  onMount(() => {
    api
      .historyGet(hostId)
      .then((list) => {
        // stored oldest first; show the newest first, each command once
        const seen = new Set<string>();
        const out: string[] = [];
        for (let i = list.length - 1; i >= 0; i--) {
          const l = list[i];
          if (l && !seen.has(l)) {
            seen.add(l);
            out.push(l);
          }
        }
        items = out;
      })
      .catch((e) => (error = errorMessage(e)))
      .finally(() => (loading = false));
    tick().then(() => {
      input?.focus();
      input?.select();
    });
  });

  async function remove(text: string) {
    try {
      await api.historyRemove(hostId, text);
      items = items.filter((x) => x !== text);
      if (cur >= results.length) cur = Math.max(0, results.length - 1);
    } catch (e) {
      store.error(t('terminal.history.removeFailed'), e);
    }
    input?.focus();
  }

  async function clearAll() {
    const label = store.hostById(hostId)?.label ?? t('terminal.history.thisServer');
    const ok = await store.confirm(t('terminal.history.clearTitle'), t('terminal.history.clearBody', { host: label }), t('terminal.history.clear'), true);
    if (ok) {
      try {
        await api.historyClear(hostId);
        items = [];
      } catch (e) {
        store.error(t('terminal.history.clearFailed'), e);
      }
    }
    input?.focus();
  }

  function key(e: KeyboardEvent) {
    const n = results.length;
    const done = () => {
      e.preventDefault();
      e.stopPropagation();
    };
    if (e.key === 'Escape') {
      done();
      onclose();
    } else if (e.key === 'ArrowDown' || (e.ctrlKey && e.key.toLowerCase() === 'n')) {
      done();
      if (n) cur = (cur + 1) % n;
    } else if (e.key === 'ArrowUp' || (e.ctrlKey && e.key.toLowerCase() === 'p')) {
      done();
      if (n) cur = (cur - 1 + n) % n;
    } else if (e.key === 'PageDown') {
      done();
      if (n) cur = Math.min(n - 1, cur + 8);
    } else if (e.key === 'PageUp') {
      done();
      if (n) cur = Math.max(0, cur - 8);
    } else if (e.key === 'Enter') {
      done();
      const r = results[cur];
      if (r) onpick(r.text);
    } else if (e.key === 'Delete' && e.shiftKey) {
      done();
      const r = results[cur];
      if (r) remove(r.text);
    }
  }

  function outside(e: MouseEvent) {
    if (box && e.target instanceof Node && !box.contains(e.target) && !store.askDialog) onclose();
  }
</script>

<svelte:window onmousedown={outside} />

<div class="hist" bind:this={box} role="dialog" aria-label={t('terminal.history.label')} in:dropIn out:liftOut>
  <div class="hq">
    <Icon name="history" size={14} />
    <input
      class="hin"
      bind:this={input}
      bind:value={q}
      onkeydown={key}
      placeholder={t('terminal.history.placeholder')}
      spellcheck="false"
      autocomplete="off"
      aria-label={t('terminal.history.searchLabel')}
      aria-controls="{uid}-list"
      aria-activedescendant={results.length ? `${uid}-${cur}` : undefined}
    />
    {#if loading}<span class="spinner"></span>{:else if items.length}<span class="mut cnt">{q.trim() ? t('terminal.history.countOf', { shown: results.length, total: items.length }) : fmtNumber(items.length)}</span>{/if}
  </div>
  <div class="hl" id="{uid}-list" role="listbox" bind:this={listEl}>
    {#if error}
      <div class="he err"><Icon name="alert" size={14} />{error}</div>
    {:else if !loading && !items.length}
      <div class="he mut">{t('terminal.history.empty')}</div>
    {:else if !loading && !results.length}
      <div class="he mut">{t('terminal.history.noMatch', { query: q.trim() })}</div>
    {/if}
    {#each results as r, i (r.text)}
      <div
        class="hr"
        class:cur={i === cur}
        id="{uid}-{i}"
        data-i={i}
        role="option"
        aria-selected={i === cur}
        tabindex="-1"
        onmousemove={() => (cur = i)}
        onmousedown={(e) => e.preventDefault()}
        onclick={() => onpick(r.text)}
        onkeydown={() => {}}
      >
        <span class="cmd">{#each runs(r.text, r.hits) as run, k (k)}{#if run.on}<b>{run.s}</b>{:else}{run.s}{/if}{/each}</span>
        <button class="iconbtn rm" title={t('terminal.history.forgetTitle')} aria-label={t('terminal.history.forget')} onmousedown={(e) => e.preventDefault()} onclick={(e) => { e.stopPropagation(); remove(r.text); }}><Icon name="x" size={12} /></button>
      </div>
    {/each}
  </div>
  <div class="hf">
    <span><span class="kbd">↑↓</span> {t('terminal.history.keys.move')}</span>
    <span><span class="kbd">Enter</span> {t('terminal.history.keys.insert')}</span>
    <span><span class="kbd">Shift Del</span> {t('terminal.history.keys.forget')}</span>
    <span><span class="kbd">Esc</span> {t('terminal.history.keys.close')}</span>
    <span class="grow"></span>
    {#if items.length}<button class="link" onmousedown={(e) => e.preventDefault()} onclick={clearAll}>{t('terminal.history.clear')}</button>{/if}
  </div>
</div>

<style>
  .hist { position: absolute; top: 10px; left: 0; right: 0; margin: 0 auto; width: min(580px, calc(100% - 28px)); z-index: 7; display: flex; flex-direction: column; max-height: min(420px, calc(100% - 20px)); background: var(--card); border: 1px solid var(--line); border-radius: 10px; box-shadow: var(--elev-3), var(--edge); overflow: hidden; }
  .hq { display: flex; align-items: center; gap: 8px; height: 38px; flex: none; padding: 0 12px; border-bottom: 1px solid var(--line); color: var(--muted); }
  .hin { flex: 1; min-width: 0; background: none; border: none; outline: none; color: var(--fg); font: 12.5px var(--mono); user-select: text; -webkit-user-select: text; }
  .hin::placeholder { color: var(--faint); font-family: var(--ui); }
  .cnt { font-size: 11px; font-variant-numeric: tabular-nums; }
  .hl { flex: 1; min-height: 0; overflow: auto; padding: 4px; }
  .hr { display: flex; align-items: center; gap: 8px; height: 28px; padding: 0 4px 0 10px; border-radius: 6px; cursor: pointer; color: var(--fg); transition: background-color var(--t-fast) var(--ease-out); }
  .hr.cur { background: var(--soft); }
  .cmd { flex: 1; min-width: 0; font: 12px var(--mono); white-space: pre; overflow: hidden; text-overflow: ellipsis; }
  .cmd b { color: var(--accent); font-weight: 700; }
  .rm { width: 22px; height: 22px; opacity: 0; flex: none; }
  .hr:hover .rm, .hr.cur .rm { opacity: 0.7; }
  .rm:hover { opacity: 1 !important; }
  .he { display: flex; align-items: center; gap: 8px; padding: 14px 10px; font-size: 12px; }
  .he.err { color: var(--danger); }
  .hf { display: flex; align-items: center; gap: 12px; height: 30px; flex: none; padding: 0 12px; border-top: 1px solid var(--line2); font-size: 11px; color: var(--muted); white-space: nowrap; overflow: hidden; }
  .hf .kbd { margin-right: 3px; }
  .link { background: none; border: none; padding: 0; color: var(--muted); font: inherit; cursor: pointer; text-decoration: underline; text-underline-offset: 2px; }
  .link:hover { color: var(--danger); }
</style>
