<script lang="ts">
  // Host editor modal. Renders nothing until `store.hostEditor` is set (store.newHost / store.editHost).
  import { store } from '../lib/state.svelte';
  import HostEditorDialog from './parts/HostEditorDialog.svelte';
</script>

{#if store.hostEditor}
  {#key store.hostEditor}
    <HostEditorDialog host={store.hostEditor.host} isNew={store.hostEditor.isNew} onclose={() => (store.hostEditor = null)} />
  {/key}
{/if}
