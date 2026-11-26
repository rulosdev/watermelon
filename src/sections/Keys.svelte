<script lang="ts">
  // Keys & identities: key list + detail, identities, known hosts and the SSH agent.
  import Icon from '../components/Icon.svelte';
  import { api, copyText, pickFile } from '../lib/api';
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
  import { ENV_BADGE, fmtDay, keyWarning, plural } from './parts/HostsUtil';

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
    { id: 'keys', label: 'Keys' },
    { id: 'identities', label: 'Identities' },
    { id: 'known', label: 'Known hosts' },
    { id: 'agent', label: 'Agent' },
  ];

  async function importFile() {
    const path = await pickFile({ title: 'Import a private key (OpenSSH, PEM or PuTTY .ppk)' });
    if (!path) return;
    try {
      const k = await api.keyImport(path);
      if (k?.id) selId = k.id;
      store.toast('success', `Imported ${k?.name ?? path.split('/').pop()}`, k?.hasPassphrase ? 'Its passphrase is kept' : undefined);
    } catch (e) {
      store.error('Key not imported', e);
    }
  }

  async function copyPublic(k: T.KeyInfo) {
    try {
      const pub = await api.keyPublic(k.id);
      await copyText(pub.trim());
      store.toast('success', 'Public key copied', 'Paste it into ~/.ssh/authorized_keys or your Git host.');
    } catch (e) {
      store.error('Could not copy the public key', e);
    }
  }

  async function changePassphrase(k: T.KeyInfo) {
    busy = 'passphrase';
    try {
      await api.keyChangePassphrase(k.id);
      store.toast('success', `Passphrase of ${k.name} updated`);
    } catch (e) {
      store.error('Passphrase not changed', e);
    } finally {
      busy = null;
    }
  }

  async function rename(k: T.KeyInfo) {
    const name = await store.ask({ title: `Rename ${k.name}`, input: k.name, placeholder: 'Key name', confirm: 'Rename' });
    const n = name?.trim();
    if (!n || n === k.name) return;
    try {
      await api.keyRename(k.id, n);
      store.toast('success', `Renamed to ${n}`);
    } catch (e) {
      store.error('Key not renamed', e);
    }
  }

  async function remove(k: T.KeyInfo) {
    try {
      await api.keyDelete(k.id);
      store.toast('success', `Deleted ${k.name}`);
      deleting = null;
      selId = null;
    } catch (e) {
      store.error('Key not deleted', e);
    }
  }

  async function copyFingerprint(k: T.KeyInfo) {
    try {
      await copyText(k.fingerprint);
      store.toast('success', 'Fingerprint copied');
    } catch (e) {
      store.error('Could not copy', e);
    }
  }

  function moreMenu(e: MouseEvent, k: T.KeyInfo) {
    const r = (e.currentTarget as HTMLElement).getBoundingClientRect();
    const items: MenuItem[] = [
      { label: 'Rename…', icon: 'edit', run: () => rename(k) },
      { label: 'Export…', icon: 'upload', run: () => (exporting = k) },
      { label: 'Copy fingerprint', icon: 'copy', run: () => copyFingerprint(k) },
      { separator: true },
      { label: 'Delete…', icon: 'trash', danger: true, run: () => (deleting = k) },
    ];
    store.menu = { x: r.right - 210, y: r.bottom + 4, items };
  }

  function keyRowMenu(e: MouseEvent, k: T.KeyInfo) {
    store.openMenu(e, [
      { header: k.name },
      { label: 'Copy public key', icon: 'copy', run: () => copyPublic(k) },
      { label: 'Install on server…', icon: 'upload', run: () => (installing = k) },
      { label: 'Rotate key…', icon: 'sync', run: () => (rotating = k) },
      { label: 'Rename…', icon: 'edit', run: () => rename(k) },
      { label: 'Export…', icon: 'upload', run: () => (exporting = k) },
      { separator: true },
      { label: 'Delete…', icon: 'trash', danger: true, run: () => (deleting = k) },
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
</script>

<div class="page">
  <div class="page-h">
    <h1>Keys &amp; identities</h1>
    <span class="sub">{plural(store.keys.length, 'key')} · {plural(store.library.identities.length, 'identity', 'identities')}</span>
    <div class="acts">
      <button class="btn" onclick={importFile}><Icon name="import" size={15} />Import file</button>
      <button class="btn" onclick={() => (scanning = true)}><Icon name="search" size={15} />Find keys on disk</button>
      <button class="btn pri" onclick={() => (generating = true)}><Icon name="plus" size={15} />Generate key</button>
    </div>
  </div>

  <div class="seg" role="tablist" aria-label="Keys views">
    {#each VIEWS as v (v.id)}
      <button class:on={view === v.id} role="tab" aria-selected={view === v.id} onclick={() => (view = v.id)}>{v.label}</button>
    {/each}
  </div>

  {#if view === 'keys'}
    {#if !keys.length}
      <div class="card grow">
        <div class="empty">
          <Icon name="key" size={30} class="acc" />
          <h3>No keys yet</h3>
          <p>Generate an Ed25519 key, import a key file, or let Watermelon look for keys you already have.</p>
          <div class="row">
            <button class="btn pri" onclick={() => (generating = true)}><Icon name="plus" size={15} />Generate key</button>
            <button class="btn" onclick={() => (scanning = true)}><Icon name="search" size={15} />Find keys on disk</button>
          </div>
        </div>
      </div>
    {:else}
      <div class="cols">
        <div class="card lc">
          <div class="list scroll" role="listbox" aria-label="Keys" tabindex="-1" onkeydown={listKey}>
            {#each keys as k (k.id)}
              {@const on = key?.id === k.id}
              <button class="lr" class:sel={on} data-id={k.id} role="option" aria-selected={on} onclick={() => (selId = k.id)} oncontextmenu={(e) => keyRowMenu(e, k)}>
                <Icon name="key" class={on ? 'acc' : ''} />
                <div class="grow"><b>{k.name}</b><small>{k.label}{k.comment ? ` · ${k.comment}` : ''}</small></div>
                {#each k.warnings as w (w)}
                  {@const kw = keyWarning(w)}
                  <span class="chip {kw.cls}" title={kw.title}>{kw.text}</span>
                {/each}
                {#if k.inAgent}<span class="chip ok">in agent</span>{/if}
                <span class="mut used">{plural(k.usedByHosts.length, 'host')}</span>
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
                {#if k.inAgent}<span class="chip ok">in agent</span>{/if}
                {#each k.warnings as w (w)}
                  {@const kw = keyWarning(w)}
                  <span class="chip {kw.cls}" title={kw.title}>{kw.text}</span>
                {/each}
                <span class="grow"></span>
                <button class="iconbtn" onclick={(e) => moreMenu(e, k)} aria-label="More actions" title="More"><Icon name="more" /></button>
              </div>
              <div class="kv">
                <span>Type</span><b>{k.label} · {k.hasPassphrase ? 'passphrase set' : 'no passphrase'}</b>
                <span>Fingerprint</span><code class="selectable">{k.fingerprint}</code>
                {#if k.comment}<span>Comment</span><code class="selectable">{k.comment}</code>{/if}
                <span>Created</span><b>{fmtDay(k.createdAt)}</b>
                {#if k.sourcePath}<span>Imported from</span><code class="selectable">{k.sourcePath}</code>{/if}
              </div>
              <div class="artrow">
                {#if k.randomart}<div class="art" aria-label="Randomart of the key">{k.randomart}</div>{/if}
                <div class="col used-by">
                  <span class="label">USED BY</span>
                  {#if k.usedByHosts.length || k.usedByIdentities.length}
                    <div class="chips">
                      {#each k.usedByHosts.slice(0, 12) as id (id)}
                        {@const h = store.hostById(id)}
                        {@const env = store.envOf(h)}
                        {#if h}<button onclick={() => store.editHost(id)} title="Edit {h.label}">{h.label}{#if env === 'production'} <span class="badge production">{ENV_BADGE[env]}</span>{/if}</button>{/if}
                      {/each}
                      {#if k.usedByHosts.length > 12}<button disabled>+{k.usedByHosts.length - 12}</button>{/if}
                      {#each store.library.identities.filter((i) => k.usedByIdentities.includes(i.id)) as i (i.id)}
                        <button onclick={() => (view = 'identities')} title="Identity"><Icon name="user" size={11} /> {i.name}</button>
                      {/each}
                    </div>
                  {:else}
                    <span class="mut">No host or identity uses this key yet.</span>
                  {/if}
                </div>
              </div>
              <div class="grid2 actions">
                <button class="btn" onclick={() => copyPublic(k)}><Icon name="copy" size={15} />Copy public key</button>
                <button class="btn" onclick={() => (installing = k)}><Icon name="upload" size={15} />Install on server…</button>
                <button class="btn" onclick={() => changePassphrase(k)} disabled={busy === 'passphrase'}>
                  {#if busy === 'passphrase'}<span class="spinner"></span>{:else}<Icon name="lock" size={15} />{/if}{k.hasPassphrase ? 'Change passphrase' : 'Add a passphrase'}
                </button>
                <button class="btn pri" onclick={() => (rotating = k)}><Icon name="sync" size={15} />Rotate key…</button>
                <button class="btn ghost" onclick={() => (exporting = k)}><Icon name="upload" size={15} />Export…</button>
                <button class="btn ghost" onclick={() => rename(k)}><Icon name="edit" size={15} />Rename</button>
              </div>
              <p class="faint small">Passphrases are typed in the secure window that opens when needed. Private keys never reach this page.</p>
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
  <HostsConfirm title="Delete {k.name}?" confirmLabel="Delete key" typeToConfirm={delProd.length ? k.name : null} onconfirm={() => remove(k)} oncancel={() => (deleting = null)}>
    {#if delHosts.length || delIdentities.length}
      <div class="banner warn">
        <Icon name="alert" />
        <span>
          Used by {plural(delHosts.length, 'host')}{delIdentities.length ? ` and ${plural(delIdentities.length, 'identity', 'identities')}` : ''}{delProd.length ? `, including ${plural(delProd.length, 'production host')}` : ''}. They can't sign in with it any more.
        </span>
      </div>
      <p class="mut">{[...delHosts.map((h) => h.label), ...delIdentities.map((i) => i.name)].slice(0, 8).join(', ')}{delHosts.length + delIdentities.length > 8 ? '…' : ''}</p>
    {/if}
    <p>The private key is removed from the vault for good. Export it first if you may need it. Servers keep the public key in authorized_keys until you remove it there.</p>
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
