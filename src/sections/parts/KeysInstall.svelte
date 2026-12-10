<script lang="ts">
  // Install a public key on one or more servers (authorized_keys, no duplicates).
  import Modal from '../../components/Modal.svelte';
  import Icon from '../../components/Icon.svelte';
  import { api, errorMessage } from '../../lib/api';
  import { t } from '../../lib/i18n.svelte';
  import { store } from '../../lib/state.svelte';
  import type * as T from '../../lib/types';
  import HostsPicker from './HostsPicker.svelte';
  import { ENV_BADGE } from './HostsUtil';

  let { key, onclose }: { key: T.KeyInfo; onclose: () => void } = $props();

  type Row = { id: string; state: 'waiting' | 'running' | 'added' | 'present' | 'error'; message: string };
  let rows = $state<Row[] | null>(null);
  let running = $state(false);

  async function start(ids: string[]) {
    rows = ids.map((id) => ({ id, state: 'waiting', message: '' }));
    running = true;
    for (const r of rows) {
      r.state = 'running';
      try {
        const res = await api.keyInstall(key.id, r.id);
        r.state = res === 'present' ? 'present' : 'added';
      } catch (e) {
        r.state = 'error';
        r.message = errorMessage(e);
      }
    }
    running = false;
  }
</script>

{#if !rows}
  <HostsPicker
    title={t('keys.install.title', { name: key.name })}
    note={t('keys.install.note')}
    confirmLabel={t('keys.install.confirm')}
    onpick={start}
    oncancel={onclose}
  />
{:else}
  <Modal title={t('keys.install.installing', { name: key.name })} icon="upload" width={520} onclose={running ? null : onclose}>
    <div class="list ir">
      {#each rows as r (r.id)}
        {@const h = store.hostById(r.id)}
        {@const env = store.envOf(h)}
        <div class="lr">
          {#if r.state === 'running'}<span class="spinner"></span>
          {:else if r.state === 'added' || r.state === 'present'}<Icon name="check" class="okc" />
          {:else if r.state === 'error'}<Icon name="x" class="bad" />
          {:else}<Icon name="dot" class="faint" />{/if}
          <div class="grow">
            <b class="row">{h?.label ?? r.id}{#if env !== 'none'}<span class="badge {env}">{ENV_BADGE[env]}</span>{/if}</b>
            <small class="selectable">
              {#if r.state === 'added'}{t('keys.install.added')}{:else if r.state === 'present'}{t('keys.install.present')}{:else if r.state === 'error'}{r.message}{:else if r.state === 'running'}{t('keys.install.connecting')}{:else}{t('keys.install.waiting')}{/if}
            </small>
          </div>
        </div>
      {/each}
    </div>
    {#snippet footer()}
      <span class="grow"></span>
      <button class="btn pri" onclick={onclose} disabled={running}>{t('common.actions.done')}</button>
    {/snippet}
  </Modal>
{/if}

<style>
  .ir { border: 1px solid var(--line); border-radius: var(--rad-s); max-height: 360px; overflow: auto; }
  .ir :global(.okc) { color: var(--ok); }
  .ir :global(.bad) { color: var(--danger); }
  .ir small { white-space: normal; }
</style>
