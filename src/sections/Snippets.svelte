<script lang="ts">
  // Snippet library with {{placeholders}}: edit, then run in the active terminal,
  // on selected hosts or on every host in a folder (results in a grid).
  import Icon from '../components/Icon.svelte';
  import Trans from '../components/Trans.svelte';
  import { untrack } from 'svelte';
  import { api, copyText, errorKind, errorMessage, pickFile } from '../lib/api';
  import { fmtNumber, fmtTime, t } from '../lib/i18n.svelte';
  import { store, tabTitle, type MenuItem } from '../lib/state.svelte';
  import { isLiveTerminal, runInTerminal, stripControls } from '../lib/run';
  import type * as T from '../lib/types';
  import HostsConfirm from './parts/HostsConfirm.svelte';
  import HostsPicker from './parts/HostsPicker.svelte';
  import HostsTagInput from './parts/HostsTagInput.svelte';
  import { ENV_BADGE, commandParts, deepCopy, folderPath, folderTree, hostsInFolder, placeholders, renderCommand } from './parts/HostsUtil';

  type Mode = 'terminal' | 'hosts' | 'folder';

  let query = $state('');
  let tagFilter = $state<string | null>(null);
  let selId = $state<string | null>(null);
  let draft = $state<T.Snippet | null>(null);
  let original = $state('');
  let saving = $state(false);
  let error = $state<string | null>(null);
  let confirmDelete = $state(false);

  let vars = $state<Record<string, string>>({});
  let mode = $state<Mode>('terminal');
  let hostIds = $state<string[]>([]);
  let folderId = $state<string | null>(null);
  let picking = $state(false);
  let running = $state(false);
  /** Which run the results on screen belong to. */
  let runSeq = 0;
  let runError = $state<string | null>(null);
  let results = $state<T.RunResult[] | null>(null);
  let lastRunAt = $state<number | null>(null);
  let confirmRun = $state<{ hosts: T.Host[]; command: string; go: () => Promise<void> } | null>(null);
  let lastTermTab = $state<string | null>(null);

  const snippets = $derived([...store.snippets].sort((a, b) => a.name.localeCompare(b.name)));
  const allTags = $derived([...new Set(store.snippets.flatMap((s) => s.tags))].sort());
  const visible = $derived(
    snippets.filter((s) => {
      if (tagFilter && !s.tags.includes(tagFilter)) return false;
      const q = query.trim().toLowerCase();
      if (!q) return true;
      return `${s.name}\n${s.command}\n${s.description}\n${s.tags.join(' ')}`.toLowerCase().includes(q);
    }),
  );
  const dirty = $derived(!!draft && JSON.stringify(draft) !== original);
  const names = $derived(draft ? placeholders(draft.command) : []);
  const parts = $derived(draft ? commandParts(draft.command) : []);
  const folders = $derived(folderTree(store.library));

  // ------------------------------------------------------------ targets

  const isTerm = isLiveTerminal;

  $effect(() => {
    const t = store.activeTab;
    if (isTerm(t)) lastTermTab = t.id;
  });

  const termTab = $derived.by(() => {
    const a = store.activeTab;
    if (isTerm(a)) return a;
    const last = store.tabs.find((t) => t.id === lastTermTab);
    if (isTerm(last)) return last;
    return [...store.tabs].reverse().find(isTerm) ?? null;
  });

  const targetHosts = $derived.by((): T.Host[] => {
    if (mode === 'hosts') return hostIds.map((id) => store.hostById(id)).filter((h): h is T.Host => !!h);
    if (mode === 'folder') return folderId ? hostsInFolder(store.library, folderId) : [];
    const h = store.hostById(termTab?.hostId);
    return h ? [h] : [];
  });
  const prodTargets = $derived(targetHosts.filter((h) => store.envOf(h) === 'production'));
  const canRun = $derived(!!draft && !!draft.command.trim() && !running && (mode === 'terminal' ? !!termTab : targetHosts.length > 0));

  // "Run snippet" from the Hosts bulk bar passes the selection through the section tab
  $effect(() => {
    const tab = store.tabs.find((t) => t.kind === 'section' && t.section === 'snippets');
    if (tab?.members?.length) {
      hostIds = [...tab.members];
      mode = 'hosts';
      tab.members = undefined;
    }
  });

  // the palette and other pages open this one on a snippet ({ path: id }) or a new one ({ path: 'new' })
  $effect(() => {
    const tab = store.tabs.find((t) => t.kind === 'section' && t.section === 'snippets');
    const want = tab?.path;
    if (!tab || !want) return;
    const target = want === 'new' ? null : store.snippets.find((x) => x.id === want);
    // the list may still be loading; try again once it arrives
    if (want !== 'new' && !target) {
      if (store.snippets.length) tab.path = null;
      return;
    }
    tab.path = null;
    untrack(() => {
      if (!target) newSnippet();
      else if (target.id !== selId) select(target);
    });
  });

  // select the first snippet when nothing is open
  $effect(() => {
    const pending = store.tabs.find((t) => t.kind === 'section' && t.section === 'snippets')?.path;
    if (!draft && !selId && !pending && snippets.length) open(snippets[0]);
  });

  // ------------------------------------------------------------ editing

  async function confirmLeave(): Promise<boolean> {
    if (!dirty) return true;
    return store.confirm(t('snippets.discard.title'), draft?.name ? t('snippets.discard.named', { name: draft.name }) : t('snippets.discard.this'), t('snippets.discard.confirm'), true);
  }

  async function select(s: T.Snippet) {
    if (s.id === selId) return;
    if (!dirty) return open(s);
    if (!(await confirmLeave())) return;
    open(s);
  }

  function open(s: T.Snippet) {
    selId = s.id;
    draft = deepCopy(s);
    original = JSON.stringify(draft);
    error = null;
    results = null;
    runError = null;
    // a run still going belongs to the snippet it started from
    runSeq++;
    running = false;
  }

  async function newSnippet() {
    if (!(await confirmLeave())) return;
    selId = null;
    draft = { id: '', name: t('snippets.newName'), command: '', description: '', tags: [], updatedAt: 0 };
    original = '';
    error = null;
    results = null;
    setTimeout(() => document.getElementById('sn-name')?.focus(), 30);
  }

  async function duplicate() {
    if (!draft?.id || !(await confirmLeave())) return;
    const src = store.snippets.find((x) => x.id === draft!.id) ?? (deepCopy($state.snapshot(draft)) as T.Snippet);
    const names = new Set(store.snippets.map((x) => x.name));
    let name = t('snippets.copyName', { name: src.name });
    for (let i = 2; names.has(name); i++) name = t('snippets.copyNameN', { name: src.name, n: i });
    try {
      const saved = await api.snippetSave({ ...deepCopy(src), id: '', name, updatedAt: 0 });
      store.toast('success', t('snippets.duplicated', { name: saved.name }));
      open(saved);
    } catch (e) {
      store.error(t('snippets.duplicateFailed'), e);
    }
  }

  // ------------------------------------------------------------ import & export

  async function exportSnippets(ids: string[] | null) {
    const one = ids?.length === 1 ? store.snippets.find((x) => x.id === ids[0]) : null;
    const file = one ? `${one.name.replace(/[^\w.-]+/g, '-').replace(/^-|-$/g, '') || 'snippet'}.json` : 'watermelon-snippets.json';
    const path = await pickFile({ save: true, title: one ? t('snippets.export.one', { name: one.name }) : t('snippets.export.all'), defaultPath: file, filters: [{ name: 'JSON', extensions: ['json'] }] });
    if (!path) return;
    try {
      const n = await api.snippetsExportFile(path, ids);
      store.toast('success', t('snippets.export.done', { count: n }), path);
    } catch (e) {
      store.error(t('snippets.export.failed'), e);
    }
  }

  async function importSnippets() {
    const path = await pickFile({ title: t('snippets.import.title'), filters: [{ name: t('snippets.import.filter'), extensions: ['json'] }] });
    if (!path) return;
    try {
      const n = await api.snippetsImportFile(path);
      store.snippets = await api.snippetsList();
      store.toast('success', n ? t('snippets.import.done', { count: n }) : t('snippets.import.none'), n ? undefined : t('snippets.import.skipped'));
    } catch (e) {
      store.error(t('snippets.import.failed'), e);
    }
  }

  function fileMenu(e: MouseEvent) {
    const items: MenuItem[] = [
      { label: t('snippets.menu.import'), icon: 'download', run: importSnippets },
      { separator: true },
      { label: t('snippets.menu.exportAll'), icon: 'upload', disabled: !store.snippets.length, run: () => exportSnippets(null) },
      ...(draft?.id ? [{ label: t('snippets.menu.exportOne', { name: draft.name }), icon: 'upload', run: () => exportSnippets([draft!.id]) }] : []),
      ...(tagFilter ? [{ label: t('snippets.menu.exportTag', { tag: tagFilter }), icon: 'upload', run: () => exportSnippets(store.snippets.filter((x) => x.tags.includes(tagFilter!)).map((x) => x.id)) }] : []),
    ];
    store.openMenuBelow(e, items);
  }

  async function save() {
    if (!draft || saving) return;
    error = null;
    if (!draft.name.trim()) {
      error = t('snippets.validate.name');
      return;
    }
    if (!draft.command.trim()) {
      error = t('snippets.validate.command');
      return;
    }
    const opens = draft.command.split('{{').length - 1;
    const close = draft.command.split('}}').length - 1;
    if (opens !== close) {
      error = t('snippets.validate.placeholder');
      return;
    }
    saving = true;
    try {
      const copy = deepCopy($state.snapshot(draft) as T.Snippet);
      copy.name = copy.name.trim();
      const saved = await api.snippetSave(copy);
      store.toast('success', t('snippets.saved', { name: saved.name }));
      selId = saved.id;
      draft = deepCopy(saved);
      original = JSON.stringify(draft);
    } catch (e) {
      error = errorMessage(e);
    } finally {
      saving = false;
    }
  }

  async function remove() {
    if (!draft) return;
    const snap = deepCopy($state.snapshot(draft) as T.Snippet);
    try {
      await api.snippetDelete(snap.id);
      confirmDelete = false;
      // gone from the list now, not when the store reloads: "select the first one" must not
      // reopen it in the meantime
      store.snippets = store.snippets.filter((x) => x.id !== snap.id);
      selId = null;
      draft = null;
      store.toast('success', t('snippets.delete.done', { name: snap.name }), undefined, {
        label: t('common.actions.undo'),
        undoesDelete: true,
        run: () => {
          api.snippetSave(snap).catch((e) => store.error(t('snippets.delete.restoreFailed'), e));
        },
      });
    } catch (e) {
      store.error(t('snippets.delete.failed'), e);
    }
  }

  // ------------------------------------------------------------ running

  function usedVars(): Record<string, string> {
    const out: Record<string, string> = {};
    for (const n of names) out[n] = vars[n] ?? '';
    return out;
  }

  async function run() {
    if (!draft || !canRun) return;
    runError = null;
    let rendered: string;
    try {
      rendered = renderCommand(draft.command, usedVars());
    } catch (e) {
      runError = errorMessage(e);
      return;
    }
    if (mode === 'terminal') {
      // one path for every "type into a terminal": production confirmation and newlines
      if (termTab) await runInTerminal(termTab, rendered, { title: draft.name });
      return;
    }
    const ids = targetHosts.map((h) => h.id);
    const command = draft.command;
    const v = usedVars();
    // the core drops the same characters before it runs the command
    if (prodTargets.length) confirmRun = { hosts: prodTargets, command: stripControls(rendered), go: () => runOn(command, v, ids, true) };
    else await runOn(command, v, ids, false);
  }

  async function runOn(command: string, v: Record<string, string>, ids: string[], confirmed: boolean) {
    const seq = ++runSeq;
    const name = draft?.name ?? t('snippets.fallbackName');
    running = true;
    results = null;
    try {
      const got = await api.snippetRun(command, v, ids, confirmed);
      if (seq !== runSeq) {
        // another snippet is open now: say how it went instead of showing it there
        const failed = got.filter((r) => outcome(r) !== 'ok').length;
        store.toast(failed ? 'warning' : 'success', t('snippets.run.finished', { name }), [t('snippets.results.succeeded', { count: got.length - failed }), ...(failed ? [t('snippets.results.failed', { count: failed })] : [])].join(' · '));
        return;
      }
      results = got;
      lastRunAt = Date.now();
    } catch (e) {
      if (seq !== runSeq) return;
      runError = errorMessage(e);
      if (errorKind(e) !== 'cancelled' && !/^cancelled$/i.test(runError)) store.error(t('snippets.run.failed'), e);
      else runError = null;
    } finally {
      if (seq === runSeq) running = false;
    }
  }

  function outcome(r: T.RunResult): 'ok' | 'fail' | 'error' {
    if (r.error) return 'error';
    return r.exitCode === 0 ? 'ok' : 'fail';
  }

  const counts = $derived(results ? { ok: results.filter((r) => outcome(r) === 'ok').length, fail: results.filter((r) => outcome(r) === 'fail').length, error: results.filter((r) => outcome(r) === 'error').length } : null);

  async function copyOut(r: T.RunResult) {
    try {
      await copyText([r.stdout, r.stderr].filter(Boolean).join('\n'));
      store.toast('success', t('snippets.results.copied', { name: r.label }));
    } catch (e) {
      store.error(t('snippets.copyFailed'), e);
    }
  }

  function editorKey(e: KeyboardEvent) {
    if ((e.ctrlKey || e.metaKey) && e.key === 'Enter') {
      e.preventDefault();
      run();
    } else if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === 's') {
      e.preventDefault();
      save();
    }
  }

  const runLabel = $derived(mode === 'terminal' ? t('snippets.run.toTerminal') : targetHosts.length ? t('snippets.run.onHosts', { count: targetHosts.length }) : t('common.actions.run'));
</script>

<div class="page">
  <div class="page-h">
    <h1>{t('snippets.title')}</h1>
    <span class="sub">{t('snippets.sub', { count: store.snippets.length })}</span>
    <div class="acts">
      <button class="btn" onclick={fileMenu}><Icon name="swap" size={15} />{t('snippets.importExport')}<Icon name="chevd" size={12} /></button>
      <button class="btn pri" onclick={newSnippet}><Icon name="plus" size={15} />{t('snippets.new')}</button>
    </div>
  </div>

  <div class="cols">
    <div class="card lc">
      <div class="lh">
        <div class="search">
          <Icon name="search" size={14} />
          <input bind:value={query} placeholder={t('snippets.search')} aria-label={t('snippets.search')} />
        </div>
        {#if allTags.length}
          <div class="chips tags">
            <button class:on={!tagFilter} onclick={() => (tagFilter = null)}>{t('snippets.allTags')}</button>
            {#each allTags as t (t)}<button class:on={tagFilter === t} onclick={() => (tagFilter = tagFilter === t ? null : t)}>{t}</button>{/each}
          </div>
        {/if}
      </div>
      <div class="list scroll">
        {#each visible as s (s.id)}
          {@const ph = placeholders(s.command)}
          <button class="lr" class:sel={selId === s.id} onclick={() => select(s)}>
            <Icon name="bolt" class={selId === s.id ? 'acc' : ''} />
            <div class="grow">
              <b>{s.name}</b>
              <small>{ph.length ? `${ph.map((p) => `{{${p}}}`).join(' ')}${ph.length > 1 ? ` · ${t('snippets.list.vars', { count: ph.length })}` : ''}` : s.tags.length ? s.tags.join(' · ') : s.command}</small>
            </div>
          </button>
        {:else}
          <div class="empty">
            {#if store.snippets.length}<p>{t('snippets.list.noMatch')}</p>{:else}
              <Icon name="bolt" size={22} class="acc" />
              <h3>{t('snippets.empty.title')}</h3>
              <p>{t('snippets.empty.body', { example: '{{name}}' })}</p>
              <div class="row">
                <button class="btn sm pri" onclick={newSnippet}><Icon name="plus" size={13} />{t('snippets.new')}</button>
                <button class="btn sm" onclick={importSnippets}><Icon name="download" size={13} />{t('snippets.empty.import')}</button>
              </div>
            {/if}
          </div>
        {/each}
      </div>
    </div>

    <div class="col rcol">
      {#if draft}
        <div class="card">
          <div class="hd">
            {draft.id ? t('snippets.editor.edit') : t('snippets.new')}{#if dirty && draft.id}<span class="chip off">{t('snippets.editor.unsaved')}</span>{/if}
            <span class="grow"></span>
            {#if draft.id}
              <button class="btn sm ghost" onclick={duplicate} title={t('snippets.editor.duplicateHint')}><Icon name="copy" size={13} />{t('common.actions.duplicate')}</button>
              <button class="btn sm ghost danger" onclick={() => (confirmDelete = true)}><Icon name="trash" size={13} />{t('common.actions.delete')}</button>
            {/if}
            <button class="btn sm" onclick={save} disabled={saving || (!dirty && !!draft.id)}>{#if saving}<span class="spinner"></span>{:else}<Icon name="check" size={13} />{/if}{t('common.actions.save')}</button>
          </div>
          <div class="bd">
            <div class="grid2">
              <div class="field">
                <label for="sn-name">{t('snippets.editor.name')}</label>
                <input id="sn-name" class="input" bind:value={draft.name} onkeydown={editorKey} />
              </div>
              <div class="field">
                <label for="sn-tags">{t('snippets.editor.tags')}</label>
                <HostsTagInput id="sn-tags" bind:tags={draft.tags} suggestions={allTags} />
              </div>
            </div>
            <div class="field">
              <label for="sn-desc">{t('snippets.editor.description')}</label>
              <input id="sn-desc" class="input" bind:value={draft.description} placeholder={t('snippets.editor.descriptionPlaceholder')} onkeydown={editorKey} />
            </div>
            <div class="field">
              <label for="sn-cmd">{t('snippets.editor.command')}</label>
              <textarea id="sn-cmd" class="input mono cmd" bind:value={draft.command} spellcheck="false" placeholder={'sudo systemctl restart {{service}}'} onkeydown={editorKey}></textarea>
              {#if draft.command.trim()}
                <div class="code selectable" aria-label={t('snippets.editor.preview')}>{#each parts as p, i (i)}{#if p.v}<span class="var">{p.text}</span>{:else}{p.text}{/if}{/each}</div>
              {/if}
              {#if error}<span class="err">{error}</span>{:else}<span class="hint">{t('snippets.editor.hint', { example: '{{service}}' })}</span>{/if}
            </div>
          </div>
        </div>

        <div class="card">
          <div class="hd">{t('snippets.run.title')}</div>
          <div class="bd">
            {#if names.length}
              <div class="vars">
                {#each names as n (n)}
                  <div class="field">
                    <label for="sn-var-{n}" class="mono">{n}</label>
                    <input id="sn-var-{n}" class="input mono" value={vars[n] ?? ''} oninput={(e) => (vars[n] = e.currentTarget.value)} onkeydown={(e) => e.key === 'Enter' && run()} />
                  </div>
                {/each}
              </div>
            {/if}
            <div class="field">
              <span class="label">{t('snippets.run.on')}</span>
              <div class="seg" role="radiogroup" aria-label={t('snippets.run.on')}>
                <button class:on={mode === 'terminal'} role="radio" aria-checked={mode === 'terminal'} onclick={() => (mode = 'terminal')}><Icon name="term" size={13} />{t('snippets.run.modeTerminal')}</button>
                <button class:on={mode === 'hosts'} role="radio" aria-checked={mode === 'hosts'} onclick={() => (mode = 'hosts')}><Icon name="server" size={13} />{t('snippets.run.modeHosts')}</button>
                <button class:on={mode === 'folder'} role="radio" aria-checked={mode === 'folder'} onclick={() => (mode = 'folder')}><Icon name="folder" size={13} />{t('snippets.run.modeFolder')}</button>
              </div>
            </div>

            {#if mode === 'terminal'}
              {#if termTab}
                {@const th = store.hostById(termTab.hostId)}
                {@const env = store.envOf(th)}
                <div class="target"><Icon name="term" size={14} /><Trans k="snippets.target.typesInto" p={{ title: tabTitle(termTab) }} />{#if env !== 'none'}<span class="badge {env}">{ENV_BADGE[env]}</span>{/if}<span class="mut">{t('snippets.target.switches')}</span></div>
              {:else}
                <div class="target mut"><Icon name="info" size={14} />{t('snippets.target.noTerminal')}</div>
              {/if}
            {:else if mode === 'hosts'}
              <div class="target wrap">
                {#each targetHosts as h (h.id)}
                  {@const env = store.envOf(h)}
                  <span class="tagc hostchip">{h.label}{#if env !== 'none'}<span class="badge {env}">{ENV_BADGE[env]}</span>{/if}<button class="x" aria-label={t('snippets.target.remove', { name: h.label })} onclick={() => (hostIds = hostIds.filter((x) => x !== h.id))}><Icon name="x" size={10} stroke={2.4} /></button></span>
                {:else}<span class="mut">{t('snippets.target.noHosts')}</span>{/each}
                <button class="btn sm" onclick={() => (picking = true)}><Icon name="plus" size={13} />{t('snippets.target.chooseHosts')}</button>
              </div>
            {:else}
              <div class="target wrap">
                <select class="input fsel" bind:value={folderId} aria-label={t('snippets.run.modeFolder')}>
                  <option value={null}>{t('snippets.target.chooseFolder')}</option>
                  {#each folders as f (f.folder.id)}<option value={f.folder.id}>{'   '.repeat(f.depth)}{f.folder.name} ({hostsInFolder(store.library, f.folder.id).length})</option>{/each}
                </select>
                {#if folderId}<span class="mut">{t('snippets.target.inFolder', { count: targetHosts.length, path: folderPath(store.library, folderId) })}</span>{/if}
              </div>
            {/if}

            {#if runError}<div class="banner err"><Icon name="alert" /><span class="selectable">{runError}</span></div>{/if}
            <div class="runrow">
              {#if prodTargets.length}<span class="mut">{t('snippets.run.includesProd', { count: prodTargets.length })}</span>{/if}
              <span class="grow"></span>
              <button class="btn pri" onclick={run} disabled={!canRun}>{#if running}<span class="spinner"></span>{:else}<Icon name="bolt" size={14} />{/if}{runLabel}</button>
            </div>
          </div>
        </div>

        {#if running || results}
          <div class="card resc">
            <div class="hd">
              {running ? t('snippets.results.running') : t('snippets.results.last')}
              {#if counts}<span class="mut">· {t('snippets.results.succeeded', { count: counts.ok })} · {t('snippets.results.failed', { count: counts.fail })}{counts.error ? ` · ${t('snippets.results.notReached', { count: counts.error })}` : ''}{lastRunAt ? ` · ${fmtTime(lastRunAt, { hour: '2-digit', minute: '2-digit', second: '2-digit' })}` : ''}</span>{/if}
              <span class="grow"></span>
              {#if results && !running}<button class="iconbtn" onclick={() => (results = null)} aria-label={t('snippets.results.clear')}><Icon name="x" size={13} /></button>{/if}
            </div>
            {#if running}
              <div class="bd"><div class="row mut"><span class="spinner"></span>{t('snippets.results.runningOn', { count: targetHosts.length })}</div></div>
            {:else if results}
              <div class="res scroll">
                {#each results as r (r.hostId)}
                  {@const o = outcome(r)}
                  <div class="rb {o}">
                    <div class="rh">
                      <span class="ic"><Icon name={o === 'ok' ? 'check' : o === 'fail' ? 'x' : 'alert'} size={14} /></span>
                      <span class="ellipsis">{r.label}</span>
                      <span class="mut meta">{o === 'error' ? t('snippets.results.notReachedOne') : t('snippets.results.exit', { code: String(r.exitCode ?? '?') })} · {t('common.duration.s', { s: fmtNumber(r.durationMs / 1000, { minimumFractionDigits: 1, maximumFractionDigits: 1 }) })}</span>
                      {#if r.stdout || r.stderr}<button class="iconbtn sm" onclick={() => copyOut(r)} aria-label={t('snippets.results.copyOf', { name: r.label })} title={t('snippets.results.copy')}><Icon name="copy" size={12} /></button>{/if}
                    </div>
                    {#if r.error}<pre class="e selectable">{r.error}</pre>{/if}
                    {#if r.stdout}<pre class="selectable">{r.stdout}</pre>{/if}
                    {#if r.stderr}<pre class="e selectable">{r.stderr}</pre>{/if}
                    {#if !r.error && !r.stdout && !r.stderr}<pre class="faint">{t('snippets.results.noOutput')}</pre>{/if}
                  </div>
                {/each}
              </div>
            {/if}
          </div>
        {/if}
      {:else}
        <div class="card grow">
          <div class="empty">
            <Icon name="bolt" size={28} class="acc" />
            <h3>{t('snippets.pick.title')}</h3>
            <p>{t('snippets.pick.body', { example: `{{${t('snippets.pick.placeholders')}}}` })}</p>
            <button class="btn pri" onclick={newSnippet}><Icon name="plus" size={15} />{t('snippets.new')}</button>
          </div>
        </div>
      {/if}
    </div>
  </div>
</div>

{#if picking}
  <HostsPicker
    title={t('snippets.picker.title')}
    initial={hostIds}
    confirmLabel={t('snippets.picker.confirm')}
    onpick={(ids) => {
      hostIds = ids;
      picking = false;
    }}
    oncancel={() => (picking = false)}
  />
{/if}

{#if confirmRun}
  {@const cr = confirmRun}
  <HostsConfirm
    title={t('snippets.confirmRun.title')}
    confirmLabel={t('snippets.confirmRun.confirm')}
    width={540}
    onconfirm={async () => {
      const go = cr.go;
      confirmRun = null;
      await go();
    }}
    oncancel={() => (confirmRun = null)}
  >
    <p><Trans k="snippets.confirmRun.body" p={{ count: cr.hosts.length, names: cr.hosts.map((h) => h.label).join(', ') }} /></p>
    <pre class="cmdprev">{cr.command}</pre>
  </HostsConfirm>
{/if}

{#if confirmDelete && draft}
  <HostsConfirm title={t('snippets.delete.title', { name: draft.name })} confirmLabel={t('snippets.delete.confirm')} onconfirm={remove} oncancel={() => (confirmDelete = false)}>
    <p>{store.settings?.sync.enabled && store.settings.sync.what.snippets ? t('snippets.delete.bodySynced') : t('snippets.delete.body')}</p>
  </HostsConfirm>
{/if}

<style>
  .cols { display: flex; gap: 14px; flex: 1; min-height: 0; }
  .lc { width: 250px; flex: none; }
  .lh { padding: 10px 10px 6px; display: flex; flex-direction: column; gap: 8px; border-bottom: 1px solid var(--line2); }
  .search { display: flex; align-items: center; gap: 7px; height: 30px; padding: 0 9px; border-radius: var(--rad-s); background: var(--inp); border: 1px solid var(--line); color: var(--muted); }
  .search:focus-within { border-color: var(--accent); box-shadow: 0 0 0 3px var(--soft); }
  .search input { flex: 1; min-width: 0; border: none; background: none; outline: none; font-size: 12.5px; color: var(--fg); user-select: text; -webkit-user-select: text; }
  .tags button { padding: 2px 9px; font-size: 11.5px; }
  .lc .lr { width: 100%; background: none; border: none; border-bottom: 1px solid var(--line2); color: var(--fg); text-align: left; cursor: pointer; }
  .lc .lr small { font-family: var(--mono); font-size: 11px; }
  .rcol { flex: 1; overflow: auto; padding-right: 2px; }
  .rcol > .card { flex: none; }
  .cmd { min-height: 92px; font-size: 12.5px; }
  .code { font: 12px/1.7 var(--mono); white-space: pre-wrap; word-break: break-word; padding: 9px 12px; background: var(--inp); border: 1px dashed var(--line); border-radius: var(--rad-s); color: var(--fg); }
  .code .var { color: var(--accent); background: var(--soft); border-radius: 4px; padding: 0 3px; }
  .vars { display: grid; grid-template-columns: repeat(auto-fill, minmax(180px, 1fr)); gap: 10px 12px; }
  .vars label { text-transform: none; }
  .target { display: flex; align-items: center; gap: 8px; font-size: 12.5px; min-height: 30px; }
  .target.wrap { flex-wrap: wrap; }
  .hostchip { display: inline-flex; align-items: center; gap: 5px; padding-right: 4px; }
  .x { display: inline-grid; place-items: center; width: 14px; height: 14px; border-radius: 50%; border: none; background: none; color: var(--muted); cursor: pointer; }
  .x:hover { color: var(--fg); }
  .fsel { width: 260px; }
  .runrow { display: flex; align-items: center; gap: 10px; font-size: 12px; }
  .resc { min-height: 160px; }
  .res { display: grid; grid-template-columns: repeat(auto-fill, minmax(280px, 1fr)); gap: 10px; padding: 12px; max-height: 520px; }
  .rb { border: 1px solid var(--line); border-radius: var(--rad-s); padding: 9px 11px; background: var(--inp); min-width: 0; display: flex; flex-direction: column; gap: 4px; }
  .rb.fail, .rb.error { border-color: color-mix(in srgb, var(--danger) 35%, var(--line)); }
  .rh { display: flex; align-items: center; gap: 8px; font-size: 12.5px; font-weight: 600; white-space: nowrap; min-width: 0; }
  .rh .meta { font-weight: 400; margin-left: auto; font-size: 11.5px; flex: none; }
  .rb.ok .ic { color: var(--ok); }
  .rb.fail .ic, .rb.error .ic { color: var(--danger); }
  .rb pre { font: 11.5px/1.5 var(--mono); color: var(--muted); white-space: pre-wrap; word-break: break-word; margin: 0; max-height: 220px; overflow: auto; }
  .rb pre.e { color: var(--danger); }
  .iconbtn.sm { width: 20px; height: 20px; }
  .cmdprev { font: 12px/1.6 var(--mono); white-space: pre-wrap; word-break: break-word; padding: 9px 12px; background: var(--inp); border: 1px solid var(--line); border-radius: var(--rad-s); max-height: 200px; overflow: auto; }
</style>
