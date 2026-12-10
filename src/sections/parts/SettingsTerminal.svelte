<script lang="ts">
  // Terminal font, cursor, scrollback, bell, renderer and highlight rules.
  import Icon from '../../components/Icon.svelte';
  import { store } from '../../lib/state.svelte';
  import type * as T from '../../lib/types';
  import { safeColor } from './HostsUtil';
  import { TERM_THEMES, termColors, termThemeById } from '../../lib/termThemes';

  const term = $derived(store.settings!.terminal);
  /** Settings can come from another device: only a known shape becomes a class name. */
  const CURSORS = ['block', 'bar', 'underline'] as const;
  const cursorClass = $derived(CURSORS.find((c) => c === term.cursorStyle) ?? 'block');
  const rules = $derived(store.settings!.highlightRules);
  let ruleErrors = $state<Record<number, string>>({});

  function setTerm<K extends keyof T.TerminalSettings>(k: K, v: T.TerminalSettings[K]) {
    store.patchSettings((s) => (s.terminal[k] = v));
  }

  function num(e: Event, min: number, max: number, fallback: number): number {
    const v = Number((e.currentTarget as HTMLInputElement).value);
    const n = Number.isFinite(v) ? Math.min(max, Math.max(min, v)) : fallback;
    (e.currentTarget as HTMLInputElement).value = String(n);
    return n;
  }

  function compile(p: string): RegExp | null {
    try {
      return new RegExp(p.replace(/^\(\?i\)/, ''), /^\(\?i\)/.test(p) ? 'gi' : 'g');
    } catch {
      return null;
    }
  }

  function setRule(i: number, patch: Partial<T.HighlightRule>) {
    if (patch.pattern !== undefined) {
      if (!patch.pattern.trim()) {
        ruleErrors[i] = 'The pattern is empty.';
        return;
      }
      if (!compile(patch.pattern)) {
        ruleErrors[i] = 'Not a valid regular expression.';
        return;
      }
      delete ruleErrors[i];
    }
    store.patchSettings((s) => Object.assign(s.highlightRules[i], patch));
  }

  function addRule() {
    store.patchSettings((s) => s.highlightRules.push({ pattern: '\\bTODO\\b', color: '#5cc8f5', enabled: true }));
  }

  function removeRule(i: number) {
    ruleErrors = {};
    store.patchSettings((s) => s.highlightRules.splice(i, 1));
  }

  /** Every theme's colors as drawn now ("Watermelon" follows the app's look). */
  const swatches = $derived.by(() => {
    void store.themeVersion;
    const root = document.documentElement;
    const css = getComputedStyle(root);
    const app = { light: root.classList.contains('light'), accent: css.getPropertyValue('--accent').trim() || '#C41E3A', tbg: css.getPropertyValue('--tbg').trim() || undefined };
    return TERM_THEMES.map((t) => ({ ...t, c: termColors(t.id, app) }));
  });
  const current = $derived(termThemeById(term.theme).id);
  const preview = $derived(swatches.find((t) => t.id === current)?.c);

  const SAMPLE = [
    '$ journalctl -u api -n 4',
    'Nov 25 04:12:01 api[2841]: INFO listening on 10.0.4.11:8080',
    'Nov 25 04:12:09 api[2841]: WARN slow query (812 ms)',
    'Nov 25 04:12:12 api[2841]: ERROR upstream timed out',
  ];

  function highlight(line: string): { text: string; color: string | null }[] {
    let segs: { text: string; color: string | null }[] = [{ text: line, color: null }];
    for (const r of rules) {
      if (!r.enabled) continue;
      const re = compile(r.pattern);
      if (!re) continue;
      const next: { text: string; color: string | null }[] = [];
      for (const s of segs) {
        if (s.color) {
          next.push(s);
          continue;
        }
        let last = 0;
        for (const m of s.text.matchAll(re)) {
          if (!m[0]) break;
          const at = m.index ?? 0;
          if (at > last) next.push({ text: s.text.slice(last, at), color: null });
          next.push({ text: m[0], color: safeColor(r.color) });
          last = at + m[0].length;
        }
        if (last < s.text.length) next.push({ text: s.text.slice(last), color: null });
      }
      segs = next;
    }
    return segs;
  }
</script>

<div class="card">
  <div class="hd">Text</div>
  <div class="opt">
    <div class="t"><b>Font family</b><small>Comma-separated fallbacks; Nerd Font icons work when installed</small></div>
    <input class="input mono wide" value={term.fontFamily} onchange={(e) => setTerm('fontFamily', e.currentTarget.value.trim() || 'monospace')} aria-label="Font family" />
  </div>
  <div class="opt">
    <div class="t"><b>Font size</b><small>Ctrl + and Ctrl − change it in the terminal</small></div>
    <input class="input mono num" type="number" min="8" max="32" value={term.fontSize} onchange={(e) => setTerm('fontSize', num(e, 8, 32, 13))} aria-label="Font size" />
  </div>
  <div class="opt">
    <div class="t"><b>Line height</b></div>
    <input class="input mono num" type="number" min="1" max="2" step="0.05" value={term.lineHeight} onchange={(e) => setTerm('lineHeight', num(e, 1, 2, 1.2))} aria-label="Line height" />
  </div>
  <div class="opt">
    <div class="t"><b>Ligatures</b><small>Join characters like -> and != in fonts that support it</small></div>
    <button class="toggle" class:on={term.ligatures} role="switch" aria-checked={term.ligatures} aria-label="Ligatures" onclick={() => setTerm('ligatures', !term.ligatures)}></button>
  </div>
  <div class="pvw" style:background={preview?.background} style:color={preview?.foreground}>
    {#each SAMPLE as line, i (i)}
      <div class="ln" style:font-family={term.fontFamily} style:font-size="{term.fontSize}px" style:line-height={term.lineHeight}>
        {#each highlight(line) as s, j (j)}{#if s.color}<span style="color:{s.color}">{s.text}</span>{:else}{s.text}{/if}{/each}{#if i === SAMPLE.length - 1}<span class="cur {cursorClass}" class:blink={term.cursorBlink}></span>{/if}
      </div>
    {/each}
  </div>
</div>

<div class="card">
  <div class="hd">Colors<span class="mut">· a host can use its own (Host → Terminal)</span></div>
  <div class="themes" role="radiogroup" aria-label="Terminal theme">
    {#each swatches as t (t.id)}
      <button class="th" class:on={current === t.id} role="radio" aria-checked={current === t.id} title={t.id === 'watermelon' ? 'Follows the app: dark or light, with your accent' : t.name} onclick={() => setTerm('theme', t.id)}>
        <span class="tpv mono" style:background={t.c.background} style:color={t.c.foreground}>
          <span><b style:color={t.c.green}>~</b> <b style:color={t.c.blue}>ls</b></span>
          <span class="dots">
            {#each [t.c.red, t.c.green, t.c.yellow, t.c.blue, t.c.magenta, t.c.cyan] as c, i (i)}<i style:background={c}></i>{/each}
          </span>
          <span class="tcur" style:background={t.c.cursor}></span>
        </span>
        <span class="tn">{t.name}{#if t.id === 'watermelon'}<small class="mut">&nbsp;· auto</small>{/if}</span>
      </button>
    {/each}
  </div>
</div>

<div class="card">
  <div class="hd">Behavior</div>
  <div class="opt">
    <div class="t"><b>Cursor</b></div>
    <div class="seg" role="radiogroup" aria-label="Cursor style">
      {#each CURSORS as c (c)}
        <button class:on={term.cursorStyle === c} role="radio" aria-checked={term.cursorStyle === c} onclick={() => setTerm('cursorStyle', c)}>{c[0].toUpperCase() + c.slice(1)}</button>
      {/each}
    </div>
  </div>
  <div class="opt">
    <div class="t"><b>Blinking cursor</b></div>
    <button class="toggle" class:on={term.cursorBlink} role="switch" aria-checked={term.cursorBlink} aria-label="Blinking cursor" onclick={() => setTerm('cursorBlink', !term.cursorBlink)}></button>
  </div>
  <div class="opt">
    <div class="t"><b>Scrollback</b><small>Lines kept per terminal</small></div>
    <input class="input mono num" type="number" min="500" max="200000" step="500" value={term.scrollback} onchange={(e) => setTerm('scrollback', num(e, 500, 200000, 10000))} aria-label="Scrollback lines" />
  </div>
  <div class="opt">
    <div class="t"><b>Copy on select</b><small>Selected text goes to the clipboard right away</small></div>
    <button class="toggle" class:on={term.copyOnSelect} role="switch" aria-checked={term.copyOnSelect} aria-label="Copy on select" onclick={() => setTerm('copyOnSelect', !term.copyOnSelect)}></button>
  </div>
  <div class="opt">
    <div class="t"><b>Bell</b></div>
    <select class="input" value={term.bell} onchange={(e) => setTerm('bell', e.currentTarget.value as T.TerminalSettings['bell'])} aria-label="Bell">
      <option value="visual">Flash the tab</option>
      <option value="sound">Play a sound</option>
      <option value="none">Off</option>
    </select>
  </div>
  <div class="opt">
    <div class="t"><b>Renderer</b><small>Use DOM if text looks garbled; WebGL is fragile on some Linux drivers</small></div>
    <select class="input" value={term.renderer} onchange={(e) => setTerm('renderer', e.currentTarget.value as T.TerminalSettings['renderer'])} aria-label="Renderer">
      <option value="auto">Automatic</option>
      <option value="webgl">WebGL (fastest)</option>
      <option value="dom">DOM (most compatible)</option>
    </select>
  </div>
</div>

<div class="card">
  <div class="hd">Highlight rules<span class="mut">· regular expressions colored in the output</span><span class="grow"></span><button class="btn sm" onclick={addRule}><Icon name="plus" size={13} />Add rule</button></div>
  {#if rules.length}
    <div class="rules">
      {#each rules as r, i (i)}
        <div class="rule">
          <input class="input mono" value={r.pattern} onchange={(e) => setRule(i, { pattern: e.currentTarget.value })} aria-label="Pattern" aria-invalid={!!ruleErrors[i]} spellcheck="false" />
          <label class="cp" style="background:{safeColor(r.color) ?? 'transparent'}" title="Color">
            <input type="color" value={r.color} onchange={(e) => setRule(i, { color: e.currentTarget.value })} aria-label="Highlight color" />
          </label>
          <button class="toggle" class:on={r.enabled} role="switch" aria-checked={r.enabled} aria-label="Rule enabled" onclick={() => setRule(i, { enabled: !r.enabled })}></button>
          <button class="iconbtn" onclick={() => removeRule(i)} aria-label="Remove rule"><Icon name="trash" size={14} /></button>
          {#if ruleErrors[i]}<span class="err rerr">{ruleErrors[i]}</span>{/if}
        </div>
      {/each}
    </div>
  {:else}
    <div class="bd"><p class="mut">No rules. Add one to color words like ERROR or WARN in every terminal.</p></div>
  {/if}
</div>

<style>
  .opt .input.wide { width: 300px; }
  .opt .input.num { width: 96px; }
  .pvw { margin: 4px 14px 14px; padding: 10px 12px; border-radius: var(--rad-s); background: var(--tbg); color: var(--tfg); border: 1px solid var(--line); overflow: hidden; }
  .ln { white-space: pre; overflow: hidden; text-overflow: ellipsis; }
  .cur { display: inline-block; vertical-align: text-bottom; background: var(--accent); }
  .cur.block { width: 0.6em; height: 1.1em; }
  .cur.bar { width: 2px; height: 1.1em; }
  .cur.underline { width: 0.6em; height: 2px; }
  .cur.blink { animation: blink 1s step-end infinite; }
  .themes { display: grid; grid-template-columns: repeat(auto-fill, minmax(132px, 1fr)); gap: 10px; padding: 12px 14px 14px; }
  .th { display: flex; flex-direction: column; gap: 6px; padding: 0; background: none; border: none; cursor: pointer; color: var(--fg); text-align: left; }
  .tpv { position: relative; display: flex; flex-direction: column; gap: 6px; height: 62px; padding: 8px 10px; border-radius: var(--rad-s); border: 1px solid var(--line); font-size: 11px; overflow: hidden; transition: box-shadow var(--t-fast) var(--ease-out), transform var(--t-fast) var(--ease-out); }
  .th:hover .tpv { transform: translateY(-1px); box-shadow: var(--elev-2); }
  .th.on .tpv { border-color: var(--accent); box-shadow: 0 0 0 2px var(--soft), 0 0 0 1px var(--accent); }
  .tpv b { font-weight: 600; }
  .dots { display: flex; gap: 4px; margin-top: auto; }
  .dots i { width: 10px; height: 10px; border-radius: 3px; }
  .tcur { position: absolute; top: 9px; left: 44px; width: 6px; height: 12px; border-radius: 1px; }
  .tn { font-size: 12px; padding-left: 2px; }
  .th.on .tn { color: var(--accent); font-weight: 600; }
  .rules { display: flex; flex-direction: column; gap: 8px; padding: 12px 14px; }
  .rule { display: grid; grid-template-columns: minmax(0, 1fr) 30px auto auto; gap: 8px; align-items: center; }
  .rerr { grid-column: 1 / -1; color: var(--danger); font-size: 11.5px; }
  .cp { width: 30px; height: 30px; border-radius: 7px; border: 1px solid var(--line); position: relative; overflow: hidden; cursor: pointer; }
  .cp input { position: absolute; inset: 0; opacity: 0; width: 100%; height: 100%; cursor: pointer; border: none; padding: 0; }
</style>
