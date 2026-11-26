<script lang="ts">
  // Host key verification and generic choice prompts coming from the core.
  import Icon from './Icon.svelte';
  import { api } from '../lib/api';
  import { store, fmtAgo } from '../lib/state.svelte';
  import { fadeOut, popOut } from '../lib/motion';
  import { trapFocus } from '../lib/focus';
  import { isTopModal, popModal, pushModal } from '../lib/modalStack';

  // Prompts raised while the vault is locked (a reconnect running underneath) wait for the
  // unlock: drawn behind the lock screen they would steal the password field's focus.
  const ready = $derived(store.unlocked || !store.app?.vaultExists);
  const hk = $derived(ready ? (store.hostKeyPrompts[0] ?? null) : null);
  const choice = $derived(ready ? (store.choicePrompts[0] ?? null) : null);
  let replacing = $state(false);
  let typed = $state('');
  let verified = $state(false);

  function respond(decision: 'trust' | 'reject' | 'replace') {
    const p = hk;
    if (!p) return;
    store.hostKeyPrompts = store.hostKeyPrompts.filter((x) => x.promptId !== p.promptId);
    replacing = false;
    typed = '';
    verified = false;
    api.hostKeyRespond(p.promptId, decision).catch(() => {});
  }

  function choose(id: string) {
    const p = choice;
    if (!p) return;
    store.choicePrompts = store.choicePrompts.filter((x) => x.promptId !== p.promptId);
    api.choiceRespond(p.promptId, id).catch(() => {});
  }

  const label = $derived(hk ? (store.hostById(hk.hostId)?.label ?? hk.host) : '');

  // On the dialog stack, so Escape here doesn't also close a dialog underneath (the
  // host editor's "Test connection" opens these).
  let modalId = 0;
  const open = $derived(!!hk || !!choice);
  $effect(() => {
    if (!open) return;
    modalId = pushModal();
    return () => popModal(modalId);
  });

  /** Brings the secure prompt window forward (it can end up behind the main window,
   *  and always-on-top is ignored on Wayland). Its label mirrors prompt_label in lib.rs. */
  async function showPrompt(promptId: string) {
    try {
      const { Window } = await import('@tauri-apps/api/window');
      const w = await Window.getByLabel(`prompt-${promptId.replace(/[^a-zA-Z0-9]/g, '').slice(0, 12)}`);
      await w?.setFocus();
    } catch {
      /* not in the desktop app */
    }
  }

  function key(e: KeyboardEvent) {
    // Escape never trusts anything: it answers "no" to a host key
    if (e.key === 'Escape' && hk && isTopModal(modalId)) {
      e.stopPropagation();
      respond('reject');
    }
  }
</script>

<svelte:window onkeydown={key} />

{#if hk}
  <div class="overlay" role="presentation" out:fadeOut>
    {#if hk.kind === 'new'}
      <div class="dlg" style="width: min(460px, 96vw)" role="alertdialog" aria-label="First connection" out:popOut|global use:trapFocus={{ initial: '.df .btn:not(.pri)' }}>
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
    {:else if hk.kind === 'newType'}
      <!-- Not a first connection: the server is known under other key types. An attacker
           could offer a type we haven't saved, so this asks for a deliberate check. -->
      <div class="dlg" style="width: min(520px, 96vw)" role="alertdialog" aria-label="New key type" out:popOut|global use:trapFocus={{ initial: '.df .btn:not(.pri)' }}>
        <div class="dh"><Icon name="shieldAlert" class="acc" />New key type for a known server<span class="mut" style="font-weight:400">{label}</span></div>
        <div class="db">
          <p><b>{label}</b> is known with other keys, and now offers a {hk.algorithm} key that isn't saved. That's normal after a server upgrade, but it's also what someone intercepting the connection could try.</p>
          <div class="kv">
            {#each hk.known ?? [] as k (k.algorithm + k.fingerprint)}
              <span>Saved</span><code class="selectable">{k.algorithm} {k.fingerprint}</code>
            {/each}
            <span>New</span><code class="selectable bad">{hk.algorithm} {hk.fingerprint}</code>
          </div>
          {#if hk.randomart}<div class="art">{hk.randomart}</div>{/if}
          <button class="confirm" type="button" aria-pressed={verified} onclick={() => (verified = !verified)}>
            <span class="check" class:on={verified}></span>
            I compared the new fingerprint with one from the server's admin
          </button>
        </div>
        <div class="df"><span class="grow"></span>
          <button class="btn" onclick={() => respond('reject')}>Cancel</button>
          <button class="btn pri" disabled={!verified} onclick={() => respond('trust')}><Icon name="check" size={14} />Trust this key too</button>
        </div>
      </div>
    {:else}
      <div class="dlg danger" out:popOut|global use:trapFocus={{ initial: '.df .btn.pri' }} style="width: min(500px, 96vw)" role="alertdialog" aria-label="Host key changed">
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
    <div class="dlg" style="width: min(520px, 96vw)" role="alertdialog" aria-label={choice.title} out:popOut use:trapFocus>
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

{#if store.authPending.length && !hk && ready}
  <div class="waiting" out:fadeOut>
    <Icon name="lock" size={14} />
    <span><b>{store.authPending[0].title}</b> — answer in the secure prompt window.</span>
    {#if store.authPending.length > 1}<span class="more">+{store.authPending.length - 1}</span>{/if}
    <button class="btn sm" onclick={() => showPrompt(store.authPending[0].promptId)}>Show</button>
  </div>
{/if}

<style>
  .bad { color: var(--accent); }
  .more { color: var(--muted); font-size: 11.5px; }
  .confirm { display: flex; align-items: center; gap: 10px; padding: 9px 12px; border-radius: var(--rad-s); border: 1px solid var(--line); background: none; color: var(--fg); font-size: 12.5px; text-align: left; cursor: pointer; }
  .confirm[aria-pressed='true'] { border-color: color-mix(in srgb, var(--accent) 45%, transparent); background: var(--soft2); }
  .confirm .check { pointer-events: none; }
  .waiting { position: fixed; left: 50%; bottom: 40px; transform: translateX(-50%); z-index: 90; display: flex; align-items: center; gap: 9px; padding: 8px 14px; border-radius: 999px; background: var(--card); border: 1px solid color-mix(in srgb, var(--accent) 45%, transparent); box-shadow: var(--elev-2), var(--edge); font-size: 12.5px; animation: waitin var(--t-slow) var(--ease-out); }
  @keyframes waitin { from { opacity: 0; transform: translate(-50%, 10px); } }
</style>
