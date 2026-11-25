<script lang="ts">
  import { untrack } from 'svelte';
  import Modal from '../../components/Modal.svelte';
  import { octal, symbolic, baseName } from './SftpFiles';

  let {
    paths,
    mode: initial,
    hasDir,
    production = false,
    onapply,
    onclose,
  }: {
    paths: string[];
    mode: number;
    hasDir: boolean;
    production?: boolean;
    onapply: (mode: number, recursive: boolean) => Promise<void>;
    onclose: () => void;
  } = $props();

  let mode = $state(untrack(() => initial & 0o7777));
  let text = $state(untrack(() => octal(initial)));
  let recursive = $state(false);
  let busy = $state(false);

  const WHO: [string, number][] = [['Owner', 6], ['Group', 3], ['Others', 0]];
  const BITS: [string, number][] = [['Read', 4], ['Write', 2], ['Execute', 1]];

  const valid = $derived(/^[0-7]{3,4}$/.test(text.trim()));

  function toggle(shift: number, bit: number) {
    mode ^= bit << shift;
    text = octal(mode);
  }

  function typed() {
    const t = text.trim();
    if (/^[0-7]{3,4}$/.test(t)) mode = parseInt(t, 8);
  }

  async function apply() {
    if (!valid || busy) return;
    busy = true;
    try {
      await onapply(mode, hasDir && recursive);
      onclose();
    } finally {
      busy = false;
    }
  }
</script>

<Modal title="Permissions" icon="perm" width={440} {onclose}>
  <p class="mut ellipsis">
    {paths.length === 1 ? baseName(paths[0]) : `${paths.length} items`}
    {#if production}<span class="badge production">prod</span>{/if}
  </p>
  <div class="row">
    <div class="field" style="width:110px">
      <label for="wm-chmod-octal">Octal</label>
      <input
        id="wm-chmod-octal"
        class="input mono"
        bind:value={text}
        oninput={typed}
        onkeydown={(e) => e.key === 'Enter' && apply()}
        maxlength="4"
        spellcheck="false"
      />
    </div>
    <div class="field grow">
      <span class="label">Result</span>
      <code class="sym">{symbolic(mode)}</code>
    </div>
  </div>
  <table class="tbl bits">
    <thead>
      <tr><th></th>{#each BITS as [b] (b)}<th>{b}</th>{/each}</tr>
    </thead>
    <tbody>
      {#each WHO as [who, shift] (who)}
        <tr>
          <td>{who}</td>
          {#each BITS as [b, bit] (b)}
            <td>
              <button
                class="check"
                class:on={(mode & (bit << shift)) !== 0}
                aria-label="{who} {b}"
                aria-pressed={(mode & (bit << shift)) !== 0}
                onclick={() => toggle(shift, bit)}
              ></button>
            </td>
          {/each}
        </tr>
      {/each}
    </tbody>
  </table>
  {#if hasDir}
    <div class="opt rec">
      <div class="t">
        <b>Apply to everything inside</b>
        <small>Files and folders below get the same mode, so files may become executable.</small>
      </div>
      <button class="toggle" class:on={recursive} aria-label="Recursive" aria-pressed={recursive} onclick={() => (recursive = !recursive)}></button>
    </div>
  {/if}
  {#snippet footer()}
    <span class="grow"></span>
    <button class="btn" onclick={onclose}>Cancel</button>
    <button class="btn pri" disabled={!valid || busy} onclick={apply}>
      {#if busy}<span class="spinner"></span>{/if}Apply {octal(mode)}
    </button>
  {/snippet}
</Modal>

<style>
  .sym { font: 13px var(--mono); padding: 6px 10px; border: 1px solid var(--line); border-radius: var(--rad-s); background: var(--inp); height: 32px; display: flex; align-items: center; }
  .bits td, .bits th { text-align: center; }
  .bits td:first-child, .bits th:first-child { text-align: left; }
  .bits .check { vertical-align: middle; }
  .rec { padding: 8px 0 0; border: none; }
  p .badge { margin-left: 6px; }
</style>
