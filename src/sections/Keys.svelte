<script lang="ts">
  // Keys & identities: key list + detail, identities, known hosts and the SSH agent.
  import Icon from '../components/Icon.svelte';
  import { api, copyText, pickFile } from '../lib/api';
  import { fmtList, t } from '../lib/i18n.svelte';
  import { store, type MenuItem } from '../lib/state.svelte';
  import type * as T from '../lib/types';
  import HostsConfirm from './parts/HostsConfirm.svelte';
  import KeysAgent from './parts/KeysAgent.svelte';
  import KeysExport from './parts/KeysExport.svelte';
  import KeysGenerate from './parts/KeysGenerate.svelte';
  import KeysIdentities from './parts/KeysIdentities.svelte';
  import KeysInstall from './parts/KeysInstall.svelte';
  import KeysKnownHosts from './parts/KeysKnownHosts.svelte';
  import KeysRotate from './parts/KeysRotate.svelte';
  import KeysScan from './parts/KeysScan.svelte';
  import { ENV_BADGE, fmtDay, keyWarning } from './parts/HostsUtil';

  type View = 'keys' | 'identities' | 'known' | 'agent';
  let view = $state<View>('keys');
  let selId = $state<string | null>(null);

  let generating = $state(false);
  let scanning = $state(false);
  let installing = $state<T.KeyInfo | null>(null);
  let rotating = $state<T.KeyInfo | null>(null);
  let exporting = $state<T.KeyInfo | null>(null);
  let deleting = $state<T.KeyInfo | null>(null);
  let busy = $state<string | null>(null);

  const keys = $derived([...store.keys].sort((a, b) => a.name.localeCompare(b.name)));
  const key = $derived(keys.find((k) => k.id === selId) ?? keys[0] ?? null);

  // the palette opens this page with { path: 'generate' }
  $effect(() => {
    const tab = store.tabs.find((t) => t.kind === 'section' && t.section === 'keys');
    if (tab?.path === 'generate') {
      tab.path = null;
      view = 'keys';
      generating = true;
    }
  });

  const VIEWS: { id: View; label: string }[] = [
    { id: 'keys', get label() { return t('keys.views.keys'); } },
    { id: 'identities', get label() { return t('keys.views.identities'); } },
    { id: 'known', get label() { return t('keys.views.known'); } },
    { id: 'agent', get label() { return t('keys.views.agent'); } },
  ];

  async function importFile() {
    const path = await pickFile({ title: t('keys.import.pickTitle') });
    if (!path) return;
    try {
      const k = await api.keyImport(path);
      if (k?.id) selId = k.id;
      store.toast('success', t('keys.import.done', { name: k?.name ?? path.split('/').pop() }), k?.hasPassphrase ? t('keys.import.keepsPassphrase') : undefined);
    } catch (e) {
      store.error(t('keys.import.failed'), e);
    }
  }

  async function copyPublic(k: T.KeyInfo) {
    try {
      const pub = await api.keyPublic(k.id);
      await copyText(pub.trim());
      store.toast('success', t('keys.copyPublic.done'), t('keys.copyPublic.hint'));
    } catch (e) {
      store.error(t('keys.copyPublic.failed'), e);
    }
  }

  async function changePassphrase(k: T.KeyInfo) {
    busy = 'passphrase';
    try {
      await api.keyChangePassphrase(k.id);
      store.toast('success', t('keys.passphrase.changed', { name: k.name }));
    } catch (e) {
      store.error(t('keys.passphrase.failed'), e);
    } finally {
      busy = null;
    }
  }

  async function rename(k: T.KeyInfo) {
    const name = await store.ask({ title: t('keys.rename.title', { name: k.name }), input: k.name, placeholder: t('keys.rename.placeholder'), confirm: t('common.actions.rename') });
    const n = name?.trim();
    if (!n || n === k.name) return;
    try {
      await api.keyRename(k.id, n);
      store.toast('success', t('keys.rename.done', { name: n }));
    } catch (e) {
      store.error(t('keys.rename.failed'), e);
    }
  }

  async function remove(k: T.KeyInfo) {
    try {
      await api.keyDelete(k.id);
      store.toast('success', t('keys.delete.done', { name: k.name }));
      deleting = null;
      selId = null;
    } catch (e) {
      store.error(t('keys.delete.failed'), e);
    }
  }

  async function copyFingerprint(k: T.KeyInfo) {
    try {
      await copyText(k.fingerprint);
      store.toast('success', t('keys.fingerprint.copied'));
    } catch (e) {
      store.error(t('keys.copyFailed'), e);
    }
  }

  function moreMenu(e: MouseEvent, k: T.KeyInfo) {
    const r = (e.currentTarget as HTMLElement).getBoundingClientRect();
    const items: MenuItem[] = [
      { label: t('keys.menu.rename'), icon: 'edit', run: () => rename(k) },
      { label: t('keys.menu.export'), icon: 'upload', run: () => (exporting = k) },
      { label: t('keys.fingerprint.copy'), icon: 'copy', run: () => copyFingerprint(k) },
      { separator: true },
      { label: t('keys.menu.delete'), icon: 'trash', danger: true, run: () => (deleting = k) },
    ];
    store.menu = { x: r.right - 210, y: r.bottom + 4, items };
  }

  function keyRowMenu(e: MouseEvent, k: T.KeyInfo) {
    store.openMenu(e, [
      { header: k.name },
      { label: t('keys.menu.copyPublic'), icon: 'copy', run: () => copyPublic(k) },
      { label: t('keys.menu.install'), icon: 'upload', run: () => (installing = k) },
      { label: t('keys.menu.rotate'), icon: 'sync', run: () => (rotating = k) },
      { label: t('keys.menu.rename'), icon: 'edit', run: () => rename(k) },
      { label: t('keys.menu.export'), icon: 'upload', run: () => (exporting = k) },
      { separator: true },
      { label: t('keys.menu.delete'), icon: 'trash', danger: true, run: () => (deleting = k) },
    ]);
  }

  function listKey(e: KeyboardEvent) {
    if (e.key !== 'ArrowDown' && e.key !== 'ArrowUp') return;
    e.preventDefault();
    const i = keys.findIndex((k) => k.id === key?.id);
    const next = keys[Math.max(0, Math.min(keys.length - 1, i + (e.key === 'ArrowDown' ? 1 : -1)))];
    if (next) {
      selId = next.id;
      (e.currentTarget as HTMLElement).querySelector<HTMLElement>(`[data-id="${CSS.escape(next.id)}"]`)?.focus();
    }
  }

  const delHosts = $derived(deleting ? deleting.usedByHosts.map((id) => store.hostById(id)).filter((h): h is T.Host => !!h) : []);
  const delProd = $derived(delHosts.filter((h) => store.envOf(h) === 'production'));
  const delIdentities = $derived(deleting ? store.library.identities.filter((i) => deleting!.usedByIdentities.includes(i.id)) : []);
  const delUsedBy = $derived(fmtList([t('common.count.hosts', { count: delHosts.length }), ...(delIdentities.length ? [t('keys.count.identities', { count: delIdentities.length })] : [])]));
</script>

<div class="page">
  <div class="page-h">
    <h1>{t('keys.title')}</h1>
    <span class="sub">{t('keys.count.keys', { count: store.keys.length })} · {t('keys.count.identities', { count: store.library.identities.length })}</span>
    <div class="acts">
      <button class="btn" onclick={importFile}><Icon name="import" size={15} />{t('keys.importFile')}</button>
      <button class="btn" onclick={() => (scanning = true)}><Icon name="search" size={15} />{t('keys.findOnDisk')}</button>
      <button class="btn pri" onclick={() => (generating = true)}><Icon name="plus" size={15} />{t('keys.generateKey')}</button>
    </div>
  </div>

  <div class="seg" role="tablist" aria-label={t('keys.views.label')}>
    {#each VIEWS as v (v.id)}
      <button class:on={view === v.id} role="tab" aria-selected={view === v.id} onclick={() => (view = v.id)}>{v.label}</button>
    {/each}
  </div>

  {#if view === 'keys'}
    {#if !keys.length}
      <div class="card grow">
        <div class="empty">
          <Icon name="key" size={30} class="acc" />
          <h3>{t('keys.empty.title')}</h3>
          <p>{t('keys.empty.body')}</p>
          <div class="row">
            <button class="btn pri" onclick={() => (generating = true)}><Icon name="plus" size={15} />{t('keys.generateKey')}</button>
            <button class="btn" onclick={() => (scanning = true)}><Icon name="search" size={15} />{t('keys.findOnDisk')}</button>
          </div>
        </div>
      </div>
    {:else}
      <div class="cols">
        <div class="card lc">
          <div class="list scroll" role="listbox" aria-label={t('keys.list.label')} tabindex="-1" onkeydown={listKey}>
            {#each keys as k (k.id)}
              {@const on = key?.id === k.id}
              <button class="lr" class:sel={on} data-id={k.id} role="option" aria-selected={on} onclick={() => (selId = k.id)} oncontextmenu={(e) => keyRowMenu(e, k)}>
                <Icon name="key" class={on ? 'acc' : ''} />
                <div class="grow"><b>{k.name}</b><small>{k.label}{k.comment ? ` · ${k.comment}` : ''}</small></div>
                {#each k.warnings as w (w)}
                  {@const kw = keyWarning(w)}
                  <span class="chip {kw.cls}" title={kw.title}>{kw.text}</span>
                {/each}
                {#if k.inAgent}<span class="chip ok">{t('keys.inAgent')}</span>{/if}
                <span class="mut used">{t('common.count.hosts', { count: k.usedByHosts.length })}</span>
              </button>
            {/each}
          </div>
        </div>

        {#if key}
          {@const k = key}
          <div class="card rc">
            <div class="bd det">
              <div class="row title">
                <b class="nm ellipsis selectable">{k.name}</b>
                {#if k.inAgent}<span class="chip ok">{t('keys.inAgent')}</span>{/if}
                {#each k.warnings as w (w)}
                  {@const kw = keyWarning(w)}
                  <span class="chip {kw.cls}" title={kw.title}>{kw.text}</span>
                {/each}
                <span class="grow"></span>
                <button class="iconbtn" onclick={(e) => moreMenu(e, k)} aria-label={t('keys.detail.moreActions')} title={t('keys.detail.more')}><Icon name="more" /></button>
              </div>
              <div class="kv">
                <span>{t('keys.detail.type')}</span><b>{k.hasPassphrase ? t('keys.detail.typeWithPassphrase', { label: k.label }) : t('keys.detail.typeNoPassphrase', { label: k.label })}</b>
                <span>{t('keys.detail.fingerprint')}</span><code class="selectable">{k.fingerprint}</code>
                {#if k.comment}<span>{t('keys.detail.comment')}</span><code class="selectable">{k.comment}</code>{/if}
                <span>{t('keys.detail.created')}</span><b>{fmtDay(k.createdAt)}</b>
                {#if k.sourcePath}<span>{t('keys.detail.importedFrom')}</span><code class="selectable">{k.sourcePath}</code>{/if}
              </div>
              <div class="artrow">
                {#if k.randomart}<div class="art" aria-label={t('keys.detail.randomart')}>{k.randomart}</div>{/if}
                <div class="col used-by">
                  <span class="label">{t('keys.detail.usedBy')}</span>
                  {#if k.usedByHosts.length || k.usedByIdentities.length}
                    <div class="chips">
                      {#each k.usedByHosts.slice(0, 12) as id (id)}
                        {@const h = store.hostById(id)}
                        {@const env = store.envOf(h)}
                        {#if h}<button onclick={() => store.editHost(id)} title={t('keys.detail.editHost', { name: h.label })}>{h.label}{#if env === 'production'} <span class="badge production">{ENV_BADGE[env]}</span>{/if}</button>{/if}
                      {/each}
                      {#if k.usedByHosts.length > 12}<button disabled>+{k.usedByHosts.length - 12}</button>{/if}
                      {#each store.library.identities.filter((i) => k.usedByIdentities.includes(i.id)) as i (i.id)}
                        <button onclick={() => (view = 'identities')} title={t('keys.detail.identity')}><Icon name="user" size={11} /> {i.name}</button>
                      {/each}
                    </div>
                  {:else}
                    <span class="mut">{t('keys.detail.unused')}</span>
                  {/if}
                </div>
              </div>
              <div class="grid2 actions">
                <button class="btn" onclick={() => copyPublic(k)}><Icon name="copy" size={15} />{t('keys.menu.copyPublic')}</button>
                <button class="btn" onclick={() => (installing = k)}><Icon name="upload" size={15} />{t('keys.menu.install')}</button>
                <button class="btn" onclick={() => changePassphrase(k)} disabled={busy === 'passphrase'}>
                  {#if busy === 'passphrase'}<span class="spinner"></span>{:else}<Icon name="lock" size={15} />{/if}{k.hasPassphrase ? t('keys.detail.changePassphrase') : t('keys.detail.addPassphrase')}
                </button>
                <button class="btn pri" onclick={() => (rotating = k)}><Icon name="sync" size={15} />{t('keys.menu.rotate')}</button>
                <button class="btn ghost" onclick={() => (exporting = k)}><Icon name="upload" size={15} />{t('keys.menu.export')}</button>
                <button class="btn ghost" onclick={() => rename(k)}><Icon name="edit" size={15} />{t('common.actions.rename')}</button>
              </div>
              <p class="faint small">{t('keys.detail.note')}</p>
            </div>
          </div>
        {/if}
      </div>
    {/if}
  {:else if view === 'identities'}
    <KeysIdentities />
  {:else if view === 'known'}
    <KeysKnownHosts />
  {:else}
    <KeysAgent />
  {/if}
</div>

{#if generating}
  <KeysGenerate onclose={() => (generating = false)} ondone={(k) => { generating = false; selId = k.id; view = 'keys'; }} />
{/if}
{#if scanning}<KeysScan onclose={() => (scanning = false)} />{/if}
{#if installing}<KeysInstall key={installing} onclose={() => (installing = null)} />{/if}
{#if rotating}<KeysRotate key={rotating} onclose={() => (rotating = null)} />{/if}
{#if exporting}<KeysExport key={exporting} onclose={() => (exporting = null)} />{/if}
{#if deleting}
  {@const k = deleting}
  <HostsConfirm title={t('keys.delete.title', { name: k.name })} confirmLabel={t('keys.delete.confirm')} typeToConfirm={delProd.length ? k.name : null} onconfirm={() => remove(k)} oncancel={() => (deleting = null)}>
    {#if delHosts.length || delIdentities.length}
      <div class="banner warn">
        <Icon name="alert" />
        <span>
          {delProd.length ? t('keys.delete.usedByProd', { count: delProd.length, list: delUsedBy }) : t('keys.delete.usedBy', { list: delUsedBy })}
        </span>
      </div>
      <p class="mut">{[...delHosts.map((h) => h.label), ...delIdentities.map((i) => i.name)].slice(0, 8).join(', ')}{delHosts.length + delIdentities.length > 8 ? '…' : ''}</p>
    {/if}
    <p>{t('keys.delete.body')}</p>
  </HostsConfirm>
{/if}

<style>
  .cols { display: flex; gap: 14px; flex: 1; min-height: 0; }
  .lc { flex: 1.15; }
  .rc { flex: 1; overflow: auto; }
  .lc .lr { width: 100%; background: none; border: none; border-bottom: 1px solid var(--line2); color: var(--fg); text-align: left; cursor: pointer; }
  .used { width: 60px; text-align: right; font-size: 12px; flex: none; }
  .det { gap: 14px; }
  .title { gap: 8px; }
  .nm { font-size: 15px; font-weight: 650; }
  .kv { grid-template-columns: 104px 1fr; }
  .artrow { display: flex; gap: 14px; align-items: flex-start; }
  .used-by { gap: 6px; flex: 1; }
  .used-by .label { font-size: 11px; letter-spacing: 0.05em; }
  .chips button { display: inline-flex; align-items: center; gap: 4px; }
  .chips button:disabled { cursor: default; }
  .actions .btn { justify-content: flex-start; }
  .small { font-size: 11.5px; }
</style>
