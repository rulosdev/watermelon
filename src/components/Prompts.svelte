<script lang="ts">
  // Host key verification and generic choice prompts coming from the core.
  import Icon from './Icon.svelte';
  import { api } from '../lib/api';
  import { store, fmtAgo } from '../lib/state.svelte';
  import { fadeOut, popOut } from '../lib/motion';

  const hk = $derived(store.hostKeyPrompts[0] ?? null);
  const choice = $derived(store.choicePrompts[0] ?? null);
  let replacing = $state(false);
  let typed = $state('');

  function respond(decision: 'trust' | 'reject' | 'replace') {
    const p = hk;
    if (!p) return;
    store.hostKeyPrompts = store.hostKeyPrompts.filter((x) => x.promptId !== p.promptId);
    replacing = false;
    typed = '';
    api.hostKeyRespond(p.promptId, decision).catch(() => {});
  }

  function choose(id: string) {
    const p = choice;
    if (!p) return;
    store.choicePrompts = store.choicePrompts.filter((x) => x.promptId !== p.promptId);
    api.choiceRespond(p.promptId, id).catch(() => {});
  }

  const label = $derived(hk ? (store.hostById(hk.hostId)?.label ?? hk.host) : '');
</script>

{#if hk}
  <div class="overlay" role="presentation" out:fadeOut>
    {#if hk.kind === 'new'}
      <div class="dlg" style="width: min(460px, 96vw)" role="alertdialog" aria-label="First connection" out:popOut|global>
        <div class="dh"><Icon name="shield" class="acc" />First connection<span class="mut" style="font-weight:400">{label}</span></div>
        <div class="db">
          <p class="mut">Watermelon has never seen this server. Compare its fingerprint with the one your admin gave you before you trust it.</p>
          <div class="kv">
            <span>Server</span><code>{hk.host}{hk.port !== 22 ? `:${hk.port}` : ''}</code>
            <span>Key type</span><b>{hk.algorithm}</b>
            <span>Fingerprint</span><code class="selectable">{hk.fingerprint}</code>
          </div>
          {#if hk.randomart}<div class="art">{hk.randomart}</div>{/if}
        </div>
        <div class="df"><span class="grow"></span>
          <button class="btn" onclick={() => respond('reject')}>Cancel</button>
          <button class="btn pri" onclick={() => respond('trust')}><Icon name="check" size={14} />Trust and connect</button>
        </div>
      </div>
    {:else}
      <div class="dlg danger" out:popOut|global style="width: min(500px, 96vw)" role="alertdialog" aria-label="Host key changed">
        <div class="dh"><Icon name="shieldAlert" />Host key changed · connection blocked</div>
        <div class="db">
          <p><b>{label}</b> sent a different key from the one saved{hk.savedAt ? ` ${fmtAgo(hk.savedAt)}` : ''}. The server may have been reinstalled, or someone may be intercepting the connection.</p>
          <div class="kv">
            <span>Saved</span><code class="selectable">{hk.savedAlgorithm} {hk.savedFingerprint}</code>
            <span>Received</span><code class="selectable bad">{hk.algorithm} {hk.fingerprint}</code>
          </div>
          <div class="banner warn"><Icon name="bell" size={15} />Ask the server's admin for the new fingerprint before replacing the saved key.</div>
          {#if replacing}
            <div class="field">
              <label for="hk-confirm">Type <b class="mono">{hk.host}</b> to replace the saved key</label>
              <input id="hk-confirm" class="input mono" bind:value={typed} autocomplete="off" spellcheck="false" />
            </div>
          {/if}
        </div>
        <div class="df">
          {#if !replacing}
            <button class="btn ghost" onclick={() => (replacing = true)}>Replace saved key…</button>
          {:else}
            <button class="btn danger" disabled={typed.trim() !== hk.host} onclick={() => respond('replace')}>Replace and connect</button>
          {/if}
          <span class="grow"></span>
          <button class="btn pri" onclick={() => respond('reject')}><Icon name="lock" size={14} />Keep blocked</button>
        </div>
      </div>
    {/if}
  </div>
{:else if choice}
  <div class="overlay" role="presentation" out:fadeOut>
    <div class="dlg" style="width: min(520px, 96vw)" role="alertdialog" aria-label={choice.title} out:popOut>
      <div class="dh"><Icon name="info" class="acc" />{choice.title}</div>
      <div class="db"><p class="selectable" style="white-space: pre-wrap">{choice.message}</p></div>
      <div class="df" style="flex-wrap: wrap">
        {#each choice.choices as c, i}
          {#if i === 1}<span class="grow"></span>{/if}
          <button class="btn {c.primary ? 'pri' : ''} {c.danger && !c.primary ? 'danger' : ''}" onclick={() => choose(c.id)}>{c.label}</button>
        {/each}
      </div>
    </div>
  </div>
{/if}

{#if store.authPending.length && !hk}
  <div class="waiting" out:fadeOut>
    <Icon name="lock" size={14} />
    <span><b>{store.authPending[0].title}</b> — answer in the secure prompt window.</span>
  </div>
{/if}

<style>
  .bad { color: var(--accent); }
  .waiting { position: fixed; left: 50%; bottom: 40px; transform: translateX(-50%); z-index: 90; display: flex; align-items: center; gap: 9px; padding: 8px 14px; border-radius: 999px; background: var(--card); border: 1px solid color-mix(in srgb, var(--accent) 45%, transparent); box-shadow: var(--elev-2), var(--edge); font-size: 12.5px; animation: waitin var(--t-slow) var(--ease-out); }
  @keyframes waitin { from { opacity: 0; transform: translate(-50%, 10px); } }
</style>
