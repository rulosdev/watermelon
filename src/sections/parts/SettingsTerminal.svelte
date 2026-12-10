<script lang="ts">
  // Terminal font, cursor, scrollback, bell, renderer and highlight rules.
  import Icon from '../../components/Icon.svelte';
  import { store } from '../../lib/state.svelte';
  import type * as T from '../../lib/types';
  import { safeColor } from './HostsUtil';
  import { TERM_THEMES, termColors, termThemeById } from '../../lib/termThemes';
  import { t } from '../../lib/i18n.svelte';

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
        ruleErrors[i] = t('terminal.settings.rules.emptyPattern');
        return;
      }
      if (!compile(patch.pattern)) {
        ruleErrors[i] = t('terminal.settings.rules.invalidPattern');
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
  // the theme loop below names its item `t`: these are read outside it
  const autoTitle = $derived(t('terminal.settings.themeAutoTitle'));
  const autoTag = $derived(t('terminal.settings.themeAuto'));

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
  <div class="hd">{t('terminal.settings.text')}</div>
  <div class="opt">
    <div class="t"><b>{t('terminal.settings.fontFamily')}</b><small>{t('terminal.settings.fontFamilyHint')}</small></div>
    <input class="input mono wide" value={term.fontFamily} onchange={(e) => setTerm('fontFamily', e.currentTarget.value.trim() || 'monospace')} aria-label={t('terminal.settings.fontFamily')} />
  </div>
  <div class="opt">
    <div class="t"><b>{t('terminal.settings.fontSize')}</b><small>{t('terminal.settings.fontSizeHint')}</small></div>
    <input class="input mono num" type="number" min="8" max="32" value={term.fontSize} onchange={(e) => setTerm('fontSize', num(e, 8, 32, 13))} aria-label={t('terminal.settings.fontSize')} />
  </div>
  <div class="opt">
    <div class="t"><b>{t('terminal.settings.lineHeight')}</b></div>
    <input class="input mono num" type="number" min="1" max="2" step="0.05" value={term.lineHeight} onchange={(e) => setTerm('lineHeight', num(e, 1, 2, 1.2))} aria-label={t('terminal.settings.lineHeight')} />
  </div>
  <div class="opt">
    <div class="t"><b>{t('terminal.settings.ligatures')}</b><small>{t('terminal.settings.ligaturesHint')}</small></div>
    <button class="toggle" class:on={term.ligatures} role="switch" aria-checked={term.ligatures} aria-label={t('terminal.settings.ligatures')} onclick={() => setTerm('ligatures', !term.ligatures)}></button>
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
  <div class="hd">{t('terminal.settings.colors')}<span class="mut">{t('terminal.settings.colorsHint')}</span></div>
  <div class="themes" role="radiogroup" aria-label={t('terminal.settings.themeLabel')}>
    {#each swatches as t (t.id)}
      <button class="th" class:on={current === t.id} role="radio" aria-checked={current === t.id} title={t.id === 'watermelon' ? autoTitle : t.name} onclick={() => setTerm('theme', t.id)}>
        <span class="tpv mono" style:background={t.c.background} style:color={t.c.foreground}>
          <span><b style:color={t.c.green}>~</b> <b style:color={t.c.blue}>ls</b></span>
          <span class="dots">
            {#each [t.c.red, t.c.green, t.c.yellow, t.c.blue, t.c.magenta, t.c.cyan] as c, i (i)}<i style:background={c}></i>{/each}
          </span>
          <span class="tcur" style:background={t.c.cursor}></span>
        </span>
        <span class="tn">{t.name}{#if t.id === 'watermelon'}<small class="mut">&nbsp;{autoTag}</small>{/if}</span>
      </button>
    {/each}
  </div>
</div>

<div class="card">
  <div class="hd">{t('terminal.settings.behavior')}</div>
  <div class="opt">
    <div class="t"><b>{t('terminal.settings.cursor')}</b></div>
    <div class="seg" role="radiogroup" aria-label={t('terminal.settings.cursorStyle')}>
      {#each CURSORS as c (c)}
        <button class:on={term.cursorStyle === c} role="radio" aria-checked={term.cursorStyle === c} onclick={() => setTerm('cursorStyle', c)}>{t(`terminal.settings.cursorStyles.${c}`)}</button>
      {/each}
    </div>
  </div>
  <div class="opt">
    <div class="t"><b>{t('terminal.settings.cursorBlink')}</b></div>
    <button class="toggle" class:on={term.cursorBlink} role="switch" aria-checked={term.cursorBlink} aria-label={t('terminal.settings.cursorBlink')} onclick={() => setTerm('cursorBlink', !term.cursorBlink)}></button>
  </div>
  <div class="opt">
    <div class="t"><b>{t('terminal.settings.scrollback')}</b><small>{t('terminal.settings.scrollbackHint')}</small></div>
    <input class="input mono num" type="number" min="500" max="200000" step="500" value={term.scrollback} onchange={(e) => setTerm('scrollback', num(e, 500, 200000, 10000))} aria-label={t('terminal.settings.scrollbackLabel')} />
  </div>
  <div class="opt">
    <div class="t"><b>{t('terminal.settings.copyOnSelect')}</b><small>{t('terminal.settings.copyOnSelectHint')}</small></div>
    <button class="toggle" class:on={term.copyOnSelect} role="switch" aria-checked={term.copyOnSelect} aria-label={t('terminal.settings.copyOnSelect')} onclick={() => setTerm('copyOnSelect', !term.copyOnSelect)}></button>
  </div>
  <div class="opt">
    <div class="t"><b>{t('terminal.settings.bell')}</b></div>
    <select class="input" value={term.bell} onchange={(e) => setTerm('bell', e.currentTarget.value as T.TerminalSettings['bell'])} aria-label={t('terminal.settings.bell')}>
      <option value="visual">{t('terminal.settings.bellVisual')}</option>
      <option value="sound">{t('terminal.settings.bellSound')}</option>
      <option value="none">{t('terminal.settings.bellOff')}</option>
    </select>
  </div>
  <div class="opt">
    <div class="t"><b>{t('terminal.settings.renderer')}</b><small>{t('terminal.settings.rendererHint')}</small></div>
    <select class="input" value={term.renderer} onchange={(e) => setTerm('renderer', e.currentTarget.value as T.TerminalSettings['renderer'])} aria-label={t('terminal.settings.renderer')}>
      <option value="auto">{t('terminal.settings.rendererAuto')}</option>
      <option value="webgl">{t('terminal.settings.rendererWebgl')}</option>
      <option value="dom">{t('terminal.settings.rendererDom')}</option>
    </select>
  </div>
</div>

<div class="card">
  <div class="hd">{t('terminal.settings.rules.title')}<span class="mut">{t('terminal.settings.rules.hint')}</span><span class="grow"></span><button class="btn sm" onclick={addRule}><Icon name="plus" size={13} />{t('terminal.settings.rules.add')}</button></div>
  {#if rules.length}
    <div class="rules">
      {#each rules as r, i (i)}
        <div class="rule">
          <input class="input mono" value={r.pattern} onchange={(e) => setRule(i, { pattern: e.currentTarget.value })} aria-label={t('terminal.settings.rules.pattern')} aria-invalid={!!ruleErrors[i]} spellcheck="false" />
          <label class="cp" style="background:{safeColor(r.color) ?? 'transparent'}" title={t('terminal.settings.rules.color')}>
            <input type="color" value={r.color} onchange={(e) => setRule(i, { color: e.currentTarget.value })} aria-label={t('terminal.settings.rules.colorLabel')} />
          </label>
          <button class="toggle" class:on={r.enabled} role="switch" aria-checked={r.enabled} aria-label={t('terminal.settings.rules.enabled')} onclick={() => setRule(i, { enabled: !r.enabled })}></button>
          <button class="iconbtn" onclick={() => removeRule(i)} aria-label={t('terminal.settings.rules.remove')}><Icon name="trash" size={14} /></button>
          {#if ruleErrors[i]}<span class="err rerr">{ruleErrors[i]}</span>{/if}
        </div>
      {/each}
    </div>
  {:else}
    <div class="bd"><p class="mut">{t('terminal.settings.rules.empty')}</p></div>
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
