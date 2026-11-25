<script lang="ts">
  // Accent color (10 presets + custom) and light/dark/system, with a live preview.
  import Icon from '../../components/Icon.svelte';
  import Logo from '../../components/Logo.svelte';
  import { ACCENTS, contrastFg, store } from '../../lib/state.svelte';
  import type * as T from '../../lib/types';

  let { compact = false }: { compact?: boolean } = $props();

  const accent = $derived(store.settings?.accent ?? '#C41E3A');
  const appearance = $derived(store.settings?.appearance ?? 'dark');
  const motion = $derived(store.settings?.motion ?? 'system');
  const preset = $derived(ACCENTS.find((a) => a.hex.toLowerCase() === accent.toLowerCase()) ?? null);

  let hexText = $state('');
  let hexError = $state(false);
  let timer: ReturnType<typeof setTimeout> | null = null;

  $effect(() => {
    hexText = accent.toUpperCase();
    hexError = false;
  });

  function setAccent(hex: string) {
    if (timer) clearTimeout(timer);
    store.patchSettings((s) => (s.accent = hex));
  }

  /** Live preview while dragging the native color picker; saves once it settles. */
  function previewAccent(hex: string) {
    const root = document.documentElement;
    root.style.setProperty('--accent', hex);
    root.style.setProperty('--accent-fg', contrastFg(hex));
    hexText = hex.toUpperCase();
    if (timer) clearTimeout(timer);
    timer = setTimeout(() => setAccent(hex), 300);
  }

  function hexCommit() {
    const v = hexText.trim().replace(/^([^#])/, '#$1');
    if (/^#[0-9a-f]{6}$/i.test(v)) {
      hexError = false;
      setAccent(v.toUpperCase());
    } else {
      hexError = true;
    }
  }

  const MOTIONS: { id: T.Settings['motion']; label: string }[] = [
    { id: 'system', label: 'Follow system' },
    { id: 'full', label: 'Full' },
    { id: 'reduced', label: 'Reduced' },
  ];

  const MODES: { id: T.Settings['appearance']; label: string; icon: string }[] = [
    { id: 'dark', label: 'Dark', icon: 'monitor' },
    { id: 'light', label: 'Light', icon: 'monitor' },
    { id: 'system', label: 'Follow system', icon: 'gear' },
  ];
</script>

<div class="field">
  <span class="label">Accent color{#if preset} · {preset.name}{:else} · custom{/if}</span>
  <div class="sws" role="radiogroup" aria-label="Accent color">
    {#each ACCENTS as a (a.hex)}
      <button
        class="sw"
        class:on={a.hex.toLowerCase() === accent.toLowerCase()}
        style="background:{a.hex}"
        role="radio"
        aria-checked={a.hex.toLowerCase() === accent.toLowerCase()}
        aria-label={a.name}
        title="{a.name} {a.hex}"
        onclick={() => setAccent(a.hex)}
      >{#if a.hex.toLowerCase() === accent.toLowerCase()}<Icon name="check" size={14} stroke={2.6} />{/if}</button>
    {/each}
  </div>
  {#if !compact}
    <div class="custom">
      <label class="picker" title="Pick any color">
        <input type="color" value={accent.length === 7 ? accent : '#c41e3a'} oninput={(e) => previewAccent(e.currentTarget.value)} aria-label="Custom accent color" />
      </label>
      <input class="input mono hex" bind:value={hexText} onchange={hexCommit} onkeydown={(e) => e.key === 'Enter' && hexCommit()} aria-label="Accent color as hex" aria-invalid={hexError} maxlength="7" />
      {#if hexError}<span class="err">Use a hex color like #C41E3A</span>{:else}<span class="hint">Any color works; text on it switches between white and dark for contrast.</span>{/if}
    </div>
  {/if}
</div>

<div class="field">
  <span class="label">Appearance</span>
  <div class="seg" role="radiogroup" aria-label="Appearance">
    {#each MODES as m (m.id)}
      <button class:on={appearance === m.id} role="radio" aria-checked={appearance === m.id} onclick={() => store.patchSettings((s) => (s.appearance = m.id))}>{m.label}</button>
    {/each}
  </div>
</div>

{#if !compact}
  <div class="field">
    <span class="label">Motion</span>
    <div class="seg" role="radiogroup" aria-label="Motion">
      {#each MOTIONS as m (m.id)}
        <button class:on={motion === m.id} role="radio" aria-checked={motion === m.id} onclick={() => store.patchSettings((s) => (s.motion = m.id))}>{m.label}</button>
      {/each}
    </div>
    <span class="hint">Reduced turns off slides and fades. Follow system uses your desktop's reduce-motion setting.</span>
  </div>
{/if}

{#if !compact}
  <div class="field">
    <span class="label">Preview</span>
    <div class="pv" aria-hidden="true">
      <div class="pvbar"><Logo size={16} /><span>Watermelon</span><span class="grow"></span><span class="kbd">Ctrl K</span></div>
      <div class="pvbody">
        <div class="pvtabs"><span class="t on">prod-api-01 <span class="badge production">prod</span></span><span class="t">staging-web</span></div>
        <div class="pvterm"><span class="pu">deploy@prod-api-01</span>:<span class="pb">~</span>$ systemctl is-active api<br />active<br /><span class="pu">deploy@prod-api-01</span>:<span class="pb">~</span>$ <span class="cur"></span></div>
        <div class="row pvrow">
          <span class="btn pri sm">Connect</span><span class="btn sm">Open SFTP</span><span class="chip">in agent</span><span class="chip ok">running</span><span class="toggle on"></span>
        </div>
      </div>
    </div>
  </div>
{/if}

<style>
  .sws { display: flex; gap: 8px; flex-wrap: wrap; }
  .sw { width: 30px; height: 30px; border-radius: 8px; border: none; cursor: pointer; display: grid; place-items: center; color: #fff; transition: transform var(--t-fast) var(--ease-out), box-shadow var(--t-base) var(--ease-out); }
  .sw:hover { transform: scale(1.08); }
  .sw:active { transform: scale(0.94); }
  .sw.on { box-shadow: 0 0 0 2px var(--card), 0 0 0 4px var(--fg); }
  .custom { display: flex; align-items: center; gap: 10px; margin-top: 4px; flex-wrap: wrap; }
  .picker { width: 30px; height: 30px; border-radius: 8px; overflow: hidden; border: 1px solid var(--line); cursor: pointer; flex: none; position: relative; background: conic-gradient(#ff2a3a, #e3b341, #3fb950, #5cc8f5, #6e8bff, #ff6bb5, #ff2a3a); }
  .picker input { position: absolute; inset: 0; opacity: 0; width: 100%; height: 100%; cursor: pointer; border: none; padding: 0; }
  .hex { width: 110px; }
  .custom .err { color: var(--danger); font-size: 11.5px; }
  .custom .hint { color: var(--faint); font-size: 11.5px; }
  .pv { border: 1px solid var(--line); border-radius: var(--rad); overflow: hidden; background: var(--bg); max-width: 520px; }
  .pvbar { display: flex; align-items: center; gap: 8px; padding: 7px 10px; background: var(--chrome); border-bottom: 1px solid var(--line); font-size: 12px; font-weight: 650; }
  .pvbody { padding: 10px; display: flex; flex-direction: column; gap: 10px; }
  .pvtabs { display: flex; gap: 4px; }
  .pvtabs .t { font-size: 11.5px; padding: 4px 9px; border-radius: 6px 6px 0 0; color: var(--muted); display: inline-flex; gap: 6px; align-items: center; }
  .pvtabs .t.on { color: var(--fg); background: var(--card); box-shadow: inset 0 2px 0 var(--accent); }
  .pvterm { font: 11.5px/1.5 var(--mono); padding: 8px 10px; border-radius: var(--rad-s); background: var(--tbg); color: var(--tfg); border: 1px solid var(--accent); }
  .pu { color: var(--ok); }
  .pb { color: var(--info); }
  .cur { display: inline-block; width: 7px; height: 13px; background: var(--accent); vertical-align: -2px; }
  .pvrow { flex-wrap: wrap; }
</style>
