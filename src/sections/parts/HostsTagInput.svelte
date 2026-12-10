<script lang="ts">
  // Chips input for tags: Enter or comma adds, Backspace on an empty field removes the last.
  import Icon from '../../components/Icon.svelte';
  import { t } from '../../lib/i18n.svelte';

  let {
    tags = $bindable([]),
    placeholder,
    suggestions = [],
    id = undefined,
    label,
  }: { tags?: string[]; placeholder?: string; suggestions?: string[]; id?: string; label?: string } = $props();

  let text = $state('');
  const listId = `tags-${Math.random().toString(36).slice(2, 8)}`;
  const options = $derived(suggestions.filter((s) => !tags.includes(s)));

  function add(raw: string) {
    const parts = raw
      .split(',')
      .map((t) => t.trim())
      .filter((t) => t && !tags.includes(t));
    if (parts.length) tags = [...tags, ...parts];
    text = '';
  }

  function remove(t: string) {
    tags = tags.filter((x) => x !== t);
  }

  function key(e: KeyboardEvent) {
    if ((e.key === 'Enter' || e.key === ',') && text.trim()) {
      e.preventDefault();
      add(text);
    } else if (e.key === 'Backspace' && !text && tags.length) {
      tags = tags.slice(0, -1);
    }
  }
</script>

<div class="tagin">
  {#each tags as tag (tag)}
    <span class="tagc">{tag}<button class="x" onclick={() => remove(tag)} aria-label={t('hosts.tagInput.remove', { tag })}><Icon name="x" size={10} stroke={2.4} /></button></span>
  {/each}
  <input
    {id}
    aria-label={label ?? t('hosts.tagInput.label')}
    list={options.length ? listId : undefined}
    placeholder={placeholder ?? t('hosts.tagInput.placeholder')}
    bind:value={text}
    onkeydown={key}
    onblur={() => text.trim() && add(text)}
  />
  {#if options.length}
    <datalist id={listId}>
      {#each options as o (o)}<option value={o}></option>{/each}
    </datalist>
  {/if}
</div>

<style>
  .tagin { display: flex; flex-wrap: wrap; align-items: center; gap: 5px; min-height: 32px; padding: 4px 6px; border-radius: var(--rad-s); background: var(--inp); border: 1px solid var(--line); }
  .tagin:focus-within { border-color: var(--accent); box-shadow: 0 0 0 3px var(--soft); }
  .tagin input { flex: 1; min-width: 90px; border: none; background: none; outline: none; font-size: 12.5px; height: 22px; padding: 0 4px; user-select: text; -webkit-user-select: text; }
  .tagin input::placeholder { color: var(--faint); }
  .tagc { display: inline-flex; align-items: center; gap: 3px; padding-right: 4px; }
  .x { display: inline-grid; place-items: center; width: 14px; height: 14px; border-radius: 50%; border: none; background: none; color: var(--muted); cursor: pointer; }
  .x:hover { color: var(--fg); background: color-mix(in srgb, var(--fg) 10%, transparent); }
</style>
