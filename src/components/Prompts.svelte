<script lang="ts">
  // Questions from the core. Ordinary choices (transfer conflicts, "run on production?")
  // are asked here. Secrets and trust decisions (passwords, the vault's questions, host
  // keys, agent use…) are answered in the secure prompt window, which this window can't
  // read or answer; here there is only a note saying where to answer, with a Show button.
  import Icon from './Icon.svelte';
  import Trans from './Trans.svelte';
  import { api } from '../lib/api';
  import { store } from '../lib/state.svelte';
  import { fadeOut, popOut } from '../lib/motion';
  import { trapFocus } from '../lib/focus';
  import { popModal, pushModal } from '../lib/modalStack';
  import { coreText, t } from '../lib/i18n.svelte';
  import type * as T from '../lib/types';

  // Prompts raised while the vault is locked (a reconnect running underneath) wait for the
  // unlock: drawn behind the lock screen they would steal its focus. Setup and the lock
  // screen say themselves where to answer the vault's questions.
  const ready = $derived(store.unlocked || !store.app?.vaultExists);
  const quiet = $derived(store.setupRunning || !store.app?.vaultExists);
  const choice = $derived(ready ? (store.choicePrompts[0] ?? null) : null);
  const waiting = $derived(ready && !quiet ? store.securePending : []);

  function choose(id: string) {
    const p = choice;
    if (!p) return;
    store.choicePrompts = store.choicePrompts.filter((x) => x.promptId !== p.promptId);
    api.choiceRespond(p.promptId, id).catch(() => {});
  }

  // On the dialog stack, so Escape here doesn't also close a dialog underneath.
  let modalId = 0;
  $effect(() => {
    if (!choice) return;
    modalId = pushModal();
    return () => popModal(modalId);
  });

  // The core's English, or its translation when it sent a key (crates/wm-core/src/texts.rs).
  const said = (p: { tr?: T.CoreTexts }, field: string, english: string) => coreText(english, p.tr?.[field]);
  const titleOf = (p: T.PendingPrompt) => (p.titleKey ? t(p.titleKey.key, p.titleKey.args) : coreText(p.title, p.tr));
  const choiceTitle = $derived(choice ? said(choice, 'title', choice.title) : '');

  const ICON: Record<string, string> = { hostKey: 'shieldAlert', choice: 'shieldAlert', secret: 'key', recover: 'key' };
</script>

{#if choice}
  <div class="overlay" role="presentation" out:fadeOut>
    <div class="dlg" style="width: min(520px, 96vw)" role="alertdialog" aria-label={choiceTitle} out:popOut use:trapFocus>
      <div class="dh"><Icon name="info" class="acc" />{choiceTitle}</div>
      <div class="db"><p class="selectable" style="white-space: pre-wrap">{said(choice, 'message', choice.message)}</p></div>
      <div class="df" style="flex-wrap: wrap">
        {#each choice.choices as c, i (c.id)}
          {#if i === 1}<span class="grow"></span>{/if}
          <button class="btn {c.primary ? 'pri' : ''} {c.danger && !c.primary ? 'danger' : ''}" onclick={() => choose(c.id)}>{said(choice, `choice.${c.id}`, c.label)}</button>
        {/each}
      </div>
    </div>
  </div>
{/if}

{#if waiting.length}
  {@const p = waiting[0]}
  <div class="waiting" role="status" out:fadeOut>
    <span class="pulse"></span>
    <Icon name={ICON[p.kind] ?? 'lock'} size={14} />
    <span class="ellipsis"><Trans k="app.prompts.answerThere" p={{ title: titleOf(p) }} /></span>
    {#if waiting.length > 1}<span class="more">+{waiting.length - 1}</span>{/if}
    <button class="btn sm" onclick={() => api.promptFocus(p.promptId).catch(() => {})}>{t('common.actions.show')}</button>
  </div>
{/if}

<style>
  .more { color: var(--muted); font-size: 11.5px; }
  /* above dialogs (.overlay is 100): a dialog may be waiting on this very prompt */
  .waiting { position: fixed; left: 50%; bottom: 40px; transform: translateX(-50%); z-index: 110; display: flex; align-items: center; gap: 9px; max-width: min(620px, 92vw); padding: 7px 8px 7px 14px; border-radius: 999px; background: var(--card); border: 1px solid color-mix(in srgb, var(--accent) 45%, transparent); box-shadow: var(--elev-2), var(--edge); font-size: 12.5px; animation: waitin var(--t-slow) var(--ease-out); }
  .waiting :global(svg) { color: var(--accent); flex: none; }
  .waiting .btn { flex: none; }
  @keyframes waitin { from { opacity: 0; transform: translate(-50%, 10px); } }
</style>
