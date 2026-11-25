<script lang="ts">
  // Shows a freshly made recovery key, once. The user copies or writes it down and
  // confirms before moving on; nothing keeps it after this view closes.
  import Icon from './Icon.svelte';
  import { copySecret } from '../lib/api';
  import { store } from '../lib/state.svelte';

  let { value, saved = $bindable(false) }: { value: string; saved?: boolean } = $props();

  const groups = $derived(value.split('-'));
  let copied = $state(false);
  const clearAfter = $derived(store.settings?.security.clearClipboardSeconds ?? 30);

  async function copy() {
    try {
      await copySecret(value, clearAfter);
      copied = true;
      setTimeout(() => (copied = false), 2200);
    } catch (e) {
      store.error('Could not copy', e);
    }
  }
</script>

<div class="rk">
  <div class="code selectable" aria-label="Recovery key">
    {#each groups as g, i (i)}<span>{g}</span>{/each}
  </div>
  <div class="row acts">
    <button class="btn sm" type="button" onclick={copy}><Icon name={copied ? 'check' : 'copy'} size={13} />{copied ? 'Copied' : 'Copy'}</button>
    <span class="hint">{copied && clearAfter ? `The clipboard clears in ${clearAfter} s.` : 'Paste it into your password manager, or write it on paper.'}</span>
  </div>
  <button class="confirm" type="button" onclick={() => (saved = !saved)} aria-pressed={saved}>
    <span class="check" class:on={saved}></span>
    I saved my recovery key somewhere safe, away from this computer
  </button>
</div>

<style>
  .rk { display: flex; flex-direction: column; gap: 12px; }
  .code { display: grid; grid-template-columns: repeat(4, minmax(0, 1fr)); gap: 8px; padding: 14px; border-radius: var(--rad); background: var(--inp); border: 1px solid var(--line); font: 600 17px/1 var(--mono); letter-spacing: 0.08em; text-align: center; }
  .code span { padding: 8px 0; border-radius: 6px; background: var(--soft2); animation: wm-rise var(--t-slow) var(--ease-out) backwards; }
  .code span:nth-child(n + 2) { animation-delay: calc(var(--stagger) * 0.5); }
  .code span:nth-child(n + 3) { animation-delay: var(--stagger); }
  .code span:nth-child(n + 4) { animation-delay: calc(var(--stagger) * 1.5); }
  .code span:nth-child(n + 5) { animation-delay: calc(var(--stagger) * 2); }
  .code span:nth-child(n + 6) { animation-delay: calc(var(--stagger) * 2.5); }
  .code span:nth-child(n + 7) { animation-delay: calc(var(--stagger) * 3); }
  .code span:nth-child(n + 8) { animation-delay: calc(var(--stagger) * 3.5); }
  .acts { gap: 10px; }
  .hint { color: var(--muted); font-size: 11.5px; }
  .confirm { display: flex; align-items: center; gap: 10px; padding: 10px 12px; border-radius: var(--rad-s); border: 1px solid var(--line); background: none; color: var(--fg); font-size: 12.5px; text-align: left; cursor: pointer; transition: border-color var(--t-base) var(--ease-out), background-color var(--t-base) var(--ease-out); }
  .confirm:hover { background: color-mix(in srgb, var(--fg) 3%, transparent); }
  .confirm[aria-pressed='true'] { border-color: color-mix(in srgb, var(--accent) 45%, transparent); background: var(--soft2); }
  .confirm .check { pointer-events: none; }
</style>
