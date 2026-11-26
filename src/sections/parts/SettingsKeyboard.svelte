<script lang="ts">
  // Every action with its shortcut: click to record a new combo, conflicts are shown and can be swapped.
  import Icon from '../../components/Icon.svelte';
  import { ACTIONS, binding, comboFromEvent, pretty } from '../../lib/keys';
  import { store } from '../../lib/state.svelte';

  let query = $state('');
  let recording = $state<string | null>(null);
  let pending = $state<{ id: string; combo: string; other: string } | null>(null);
  let hint = $state<string | null>(null);

  const MODS = new Set(['Ctrl', 'Alt', 'Shift', 'Meta']);
  const bindingOf = (id: string) => binding(store.settings, id);
  const labelOf = (id: string) => ACTIONS.find((a) => a.id === id)?.label ?? id;

  const groups = $derived.by(() => {
    const q = query.trim().toLowerCase();
    const out = new Map<string, typeof ACTIONS>();
    for (const a of ACTIONS) {
      if (q && !`${a.label} ${a.group} ${bindingOf(a.id)}`.toLowerCase().includes(q)) continue;
      out.set(a.group, [...(out.get(a.group) ?? []), a]);
    }
    return [...out.entries()];
  });

  /** action id -> ids of other actions with the same shortcut */
  const conflicts = $derived.by(() => {
    const byCombo = new Map<string, string[]>();
    for (const a of ACTIONS) {
      const c = bindingOf(a.id).toLowerCase();
      if (!c) continue;
      byCombo.set(c, [...(byCombo.get(c) ?? []), a.id]);
    }
    const out: Record<string, string[]> = {};
    for (const ids of byCombo.values()) if (ids.length > 1) for (const id of ids) out[id] = ids.filter((x) => x !== id);
    return out;
  });

  const customized = $derived(Object.keys(store.settings?.keybindings ?? {}).filter((k) => store.settings!.keybindings[k]).length);

  function startRecording(id: string) {
    pending = null;
    hint = null;
    recording = id;
  }

  // Capture phase on window, so the app's own shortcuts don't fire while recording.
  $effect(() => {
    if (!recording) return;
    const id = recording;
    const onKey = (e: KeyboardEvent) => {
      e.preventDefault();
      e.stopPropagation();
      if (e.key === 'Escape' && !e.ctrlKey && !e.altKey && !e.shiftKey && !e.metaKey) {
        recording = null;
        return;
      }
      const combo = comboFromEvent(e);
      const parts = combo.split('+');
      const key = parts[parts.length - 1];
      if (!key || MODS.has(key)) return; // wait for a real key
      // Shift alone only types a capital letter or symbol; F1–F12 are fine by themselves
      const strong = parts.includes('Ctrl') || parts.includes('Alt');
      if (!strong && !/^F([1-9]|1[0-2])$/.test(key)) {
        hint = 'Include Ctrl or Alt (Shift alone would type a capital letter). F1–F12 work on their own.';
        return;
      }
      recording = null;
      assign(id, combo);
    };
    const onDown = (e: MouseEvent) => {
      if (!(e.target as HTMLElement | null)?.closest?.('[data-keyrecorder]')) recording = null;
    };
    window.addEventListener('keydown', onKey, true);
    window.addEventListener('mousedown', onDown, true);
    return () => {
      window.removeEventListener('keydown', onKey, true);
      window.removeEventListener('mousedown', onDown, true);
    };
  });

  function assign(id: string, combo: string) {
    const other = ACTIONS.find((a) => a.id !== id && bindingOf(a.id).toLowerCase() === combo.toLowerCase());
    if (other) {
      pending = { id, combo, other: other.id };
      return;
    }
    save(id, combo);
  }

  function save(id: string, combo: string) {
    const def = ACTIONS.find((a) => a.id === id)?.default ?? '';
    store.patchSettings((s) => {
      if (combo.toLowerCase() === def.toLowerCase()) delete s.keybindings[id];
      else s.keybindings[id] = combo;
    });
  }

  function swap() {
    if (!pending) return;
    const { id, combo, other } = pending;
    const mine = bindingOf(id);
    const defs = Object.fromEntries(ACTIONS.map((a) => [a.id, a.default]));
    store.patchSettings((s) => {
      for (const [k, v] of [
        [id, combo],
        [other, mine],
      ] as const) {
        if (v.toLowerCase() === (defs[k] ?? '').toLowerCase()) delete s.keybindings[k];
        else s.keybindings[k] = v;
      }
    });
    pending = null;
  }

  function reset(id: string) {
    store.patchSettings((s) => delete s.keybindings[id]);
  }

  function resetAll() {
    store.patchSettings((s) => (s.keybindings = {}));
    pending = null;
  }
</script>

<div class="row top">
  <input class="input flt" placeholder="Search shortcuts" aria-label="Search shortcuts" bind:value={query} />
  <span class="grow"></span>
  {#if customized}<span class="mut">{customized} changed</span>{/if}
  <button class="btn sm" onclick={resetAll} disabled={!customized}><Icon name="refresh" size={13} />Reset all</button>
</div>

{#if pending}
  <div class="banner warn">
    <Icon name="alert" />
    <span class="grow"><b class="mono">{pretty(pending.combo)}</b> is already used by <b>{labelOf(pending.other)}</b>.</span>
    <button class="btn sm pri" onclick={swap}>Swap shortcuts</button>
    <button class="btn sm" onclick={() => (pending = null)}>Cancel</button>
  </div>
{/if}

{#each groups as [group, actions] (group)}
  <div class="card">
    <div class="hd">{group}</div>
    {#each actions as a (a.id)}
      {@const b = bindingOf(a.id)}
      {@const custom = !!store.settings?.keybindings[a.id]}
      <div class="opt">
        <div class="t">
          <b>{a.label}</b>
          {#if conflicts[a.id]}<small class="warnc">Same shortcut as {conflicts[a.id].map(labelOf).join(', ')}</small>{:else if custom}<small>Default: {pretty(a.default)}</small>{/if}
        </div>
        {#if recording === a.id}
          <button class="rec" data-keyrecorder onclick={() => (recording = null)} aria-label="Recording a shortcut; press keys or Escape to cancel">
            <span class="pulse"></span>Press keys… <span class="mut">Esc cancels</span>
          </button>
        {:else}
          <button class="combo" class:conf={!!conflicts[a.id]} onclick={() => startRecording(a.id)} title="Click to change" aria-label="Change shortcut for {a.label}, currently {b}">
            {#each b.split('+') as k, i (i)}<span class="kbd">{k}</span>{/each}
          </button>
        {/if}
        <button class="iconbtn" onclick={() => reset(a.id)} disabled={!custom} title="Reset to default" aria-label="Reset {a.label}"><Icon name="refresh" size={13} /></button>
      </div>
    {/each}
  </div>
{:else}
  <p class="mut">No shortcut matches “{query}”.</p>
{/each}

{#if recording && hint}<div class="banner warn"><Icon name="info" />{hint}</div>{/if}

<style>
  .top { flex: none; }
  .flt { width: 240px; }
  .combo { display: inline-flex; gap: 4px; align-items: center; background: none; border: 1px solid transparent; border-radius: var(--rad-s); padding: 3px 6px; cursor: pointer; }
  .combo:hover { border-color: var(--line); background: var(--inp); }
  .combo.conf .kbd { border-color: var(--warn); color: var(--warn); }
  .rec { display: inline-flex; gap: 8px; align-items: center; padding: 4px 10px; border-radius: var(--rad-s); border: 1px solid var(--accent); background: var(--soft2); color: var(--fg); cursor: pointer; font-size: 12px; }
  .warnc { color: var(--warn) !important; }
  .iconbtn:disabled { opacity: 0.3; cursor: default; }
</style>
