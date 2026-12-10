<script lang="ts">
  // Every action with its shortcut: click to record a new combo, conflicts are shown and can be swapped.
  import Icon from '../../components/Icon.svelte';
  import { fmtList, t, tParts } from '../../lib/i18n.svelte';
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

  /** Keys that work everywhere they apply and can't be rebound, for reference. Built when
   *  shown, in the UI language; key combos stay as they are. */
  function fixedKeys(): { group: string; keys: [string, string][] }[] {
    const k = (key: string) => t(`settings.keyboard.fixed.${key}`);
    return [
      { group: t('shortcuts.groups.tabs'), keys: [['Ctrl+1 … Ctrl+8', k('goToTab')], ['Ctrl+9', k('goToLastTab')], [k('middleClickTab'), k('closeIt')], [k('wheelTabs'), k('scrollTabs')]] },
      { group: t('shortcuts.groups.palette'), keys: [['↑ ↓', k('move')], ['Enter', k('openOrConnect')], ['Ctrl+Enter', k('connectWithFiles')], [k('rightOrTab'), k('moreActions')], ['Esc', k('closeOrBack')]] },
      { group: t('shortcuts.groups.hosts'), keys: [['/', k('searchHosts')], [k('doubleClick'), t('common.actions.connect')], [k('ctrlOrMiddleClick'), k('anotherSession')], ['Delete', k('deleteHosts')]] },
      { group: t('shortcuts.groups.files'), keys: [['Enter', k('openFile')], [k('backspaceOrAltUp'), k('upFolder')], ['Alt+← / Alt+→', k('backForward')], ['F2', t('common.actions.rename')], ['Delete', k('deleteAsks')], ['F5', t('common.actions.refresh')], [k('typeName'), k('jumpToFile')]] },
      { group: t('shortcuts.groups.terminal'), keys: [['Shift+Enter', k('newLineAgent')], ['Enter', k('reconnectEnded')], [k('dropFile'), k('uploadHere')]] },
      { group: t('shortcuts.groups.editor'), keys: [['Ctrl+S', k('saveToServer')], ['Ctrl+F', k('findReplace')]] },
    ];
  }

  const fixed = $derived.by(() => {
    const q = query.trim().toLowerCase();
    return fixedKeys().map((g) => ({ group: g.group, keys: g.keys.filter(([k, what]) => !q || `${g.group} ${k} ${what}`.toLowerCase().includes(q)) })).filter((g) => g.keys.length);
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
        hint = t('settings.keyboard.needModifier');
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
  <input class="input flt" placeholder={t('settings.keyboard.search')} aria-label={t('settings.keyboard.search')} bind:value={query} />
  <span class="grow"></span>
  {#if customized}<span class="mut">{t('settings.keyboard.changed', { count: customized })}</span>{/if}
  <button class="btn sm" onclick={resetAll} disabled={!customized}><Icon name="refresh" size={13} />{t('settings.keyboard.resetAll')}</button>
</div>

{#if pending}
  <div class="banner warn">
    <Icon name="alert" />
    <!-- <code> in the message is the combo, shown as before (bold, monospace) -->
    <span class="grow">{#each tParts('settings.keyboard.inUse', { combo: pretty(pending.combo), action: labelOf(pending.other) }) as part, i (i)}{#if part.tag === 'code'}<b class="mono">{part.text}</b>{:else if part.tag}<b>{part.text}</b>{:else}{part.text}{/if}{/each}</span>
    <button class="btn sm pri" onclick={swap}>{t('settings.keyboard.swap')}</button>
    <button class="btn sm" onclick={() => (pending = null)}>{t('common.actions.cancel')}</button>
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
          {#if conflicts[a.id]}<small class="warnc">{t('settings.keyboard.sameAs', { actions: fmtList(conflicts[a.id].map(labelOf)) })}</small>{:else if custom}<small>{t('settings.keyboard.default', { combo: pretty(a.default) })}</small>{/if}
        </div>
        {#if recording === a.id}
          <button class="rec" data-keyrecorder onclick={() => (recording = null)} aria-label={t('settings.keyboard.recordingLabel')}>
            <span class="pulse"></span>{t('settings.keyboard.pressKeys')} <span class="mut">{t('settings.keyboard.escCancels')}</span>
          </button>
        {:else}
          <button class="combo" class:conf={!!conflicts[a.id]} onclick={() => startRecording(a.id)} title={t('settings.keyboard.clickToChange')} aria-label={t('settings.keyboard.changeLabel', { action: a.label, combo: b })}>
            {#each b.split('+') as k, i (i)}<span class="kbd">{k}</span>{/each}
          </button>
        {/if}
        <button class="iconbtn" onclick={() => reset(a.id)} disabled={!custom} title={t('settings.keyboard.resetDefault')} aria-label={t('settings.keyboard.resetLabel', { action: a.label })}><Icon name="refresh" size={13} /></button>
      </div>
    {/each}
  </div>
{:else}
  {#if !fixed.length}<p class="mut">{t('settings.keyboard.noMatch', { query })}</p>{/if}
{/each}

{#if fixed.length}
  <div class="card">
    <div class="hd">{t('settings.keyboard.otherKeys')}<span class="mut">{t('settings.keyboard.otherKeysHint')}</span></div>
    <div class="fixed">
      {#each fixed as g (g.group)}
        <div class="fg">
          <div class="label">{g.group}</div>
          {#each g.keys as [k, what] (k)}
            <div class="fk"><span class="kbd">{k}</span><span class="mut">{what}</span></div>
          {/each}
        </div>
      {/each}
    </div>
  </div>
{/if}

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
  .fixed { display: grid; grid-template-columns: repeat(auto-fill, minmax(280px, 1fr)); gap: 14px 24px; padding: 12px 14px 14px; }
  .fg { display: flex; flex-direction: column; gap: 6px; }
  .fk { display: grid; grid-template-columns: auto 1fr; gap: 10px; align-items: baseline; font-size: 12.5px; }
  .fk .kbd { justify-self: start; white-space: nowrap; }
</style>
