<script lang="ts">
  // A translated message with inline tags (<b>, <code>, <kbd>…) from the translation file.
  // Params are inserted as text, never as markup.
  import { tParts, type Params } from '../lib/i18n.svelte';

  let { k, p }: { k: string; p?: Params } = $props();
  const parts = $derived(tParts(k, p));
</script>

{#each parts as part, i (i)}{#if part.tag}<svelte:element this={part.tag}>{part.text}</svelte:element>{:else}{part.text}{/if}{/each}
