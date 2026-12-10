<script lang="ts">
  // "Bring in what you have": scans ~/.ssh and other clients, lets the user pick,
  // then imports. Used by the welcome flow and by the Hosts section.
  import { onMount } from 'svelte';
  import { SvelteSet } from 'svelte/reactivity';
  import Icon from '../../components/Icon.svelte';
  import { api, errorMessage } from '../../lib/api';
  import { t } from '../../lib/i18n.svelte';
  import { store } from '../../lib/state.svelte';
  import type * as T from '../../lib/types';

  let {
    onfinish,
    onskip = null,
    // left empty, they read "Start empty" and "Continue" in the UI language
    skipLabel,
    finishLabel,
  }: {
    onfinish: (report: T.ImportReport | null) => void;
    onskip?: (() => void) | null;
    skipLabel?: string;
    finishLabel?: string;
  } = $props();

  let scan = $state<T.ImportScan | null>(null);
  let loading = $state(true);
  let scanError = $state<string | null>(null);
  let applying = $state(false);
  let report = $state<T.ImportReport | null>(null);
  let showHosts = $state(false);
  let showKeys = $state(false);

  const aliases = new SvelteSet<string>();
  const keyPaths = new SvelteSet<string>();
  let knownHosts = $state(false);
  let putty = $state(false);
  let filezilla = $state(false);

  const src = (name: string) => scan?.sources.find((s) => s.source === name) ?? null;
  const known = $derived(new Set(store.keys.map((k) => k.fingerprint)));
  const sshSrc = $derived(src('sshConfig'));
  const khSrc = $derived(src('knownHosts'));
  const keySrc = $derived(src('keys'));
  const puttySrc = $derived(src('putty'));
  const fzSrc = $derived(src('filezilla'));
  const otherSources = $derived(scan?.sources.filter((s) => !['sshConfig', 'knownHosts', 'keys', 'putty', 'filezilla'].includes(s.source)) ?? []);
  const sshHosts = $derived(scan?.sshConfigHosts ?? []);
  const foundKeys = $derived(scan?.keys ?? []);

  const hostCount = $derived(aliases.size + (putty ? (puttySrc?.count ?? 0) : 0) + (filezilla ? (fzSrc?.count ?? 0) : 0));
  const nothing = $derived(!hostCount && !keyPaths.size && !knownHosts);
  const importLabel = $derived.by(() => {
    if (hostCount && keyPaths.size) return t('welcome.import.importBoth', { hosts: t('common.count.hosts', { count: hostCount }), keys: t('welcome.count.keys', { count: keyPaths.size }) });
    if (hostCount) return t('welcome.import.importHosts', { count: hostCount });
    if (keyPaths.size) return t('welcome.import.importKeys', { count: keyPaths.size });
    if (knownHosts) return t('welcome.import.importHostKeys');
    return t('common.actions.import');
  });

  onMount(load);

  async function load() {
    loading = true;
    scanError = null;
    try {
      const s = await api.importScan();
      scan = s;
      aliases.clear();
      keyPaths.clear();
      for (const h of s.sshConfigHosts) aliases.add(h.alias);
      for (const k of s.keys) if (!known.has(k.fingerprint)) keyPaths.add(k.path);
      knownHosts = !!s.sources.find((x) => x.source === 'knownHosts')?.found;
      putty = false;
      filezilla = false;
    } catch (e) {
      scanError = errorMessage(e);
    } finally {
      loading = false;
    }
  }

  function toggleAll(set: SvelteSet<string>, all: string[]) {
    const every = all.length > 0 && all.every((x) => set.has(x));
    set.clear();
    if (!every) for (const x of all) set.add(x);
  }

  function toggle(set: SvelteSet<string>, v: string) {
    if (set.has(v)) set.delete(v);
    else set.add(v);
  }

  function triState(set: SvelteSet<string>, all: string[]): 'on' | 'part' | '' {
    if (!all.length || !set.size) return '';
    return all.every((x) => set.has(x)) ? 'on' : 'part';
  }

  async function apply() {
    if (applying || nothing) return;
    applying = true;
    try {
      report = await api.importApply({
        sshConfigAliases: sshHosts.filter((h) => aliases.has(h.alias)).map((h) => h.alias),
        knownHosts,
        keyPaths: foundKeys.filter((k) => keyPaths.has(k.path)).map((k) => k.path),
        putty,
        filezilla,
      });
    } catch (e) {
      store.error(t('welcome.import.failed'), e);
    } finally {
      applying = false;
    }
  }

  const sshAll = $derived(sshHosts.map((h) => h.alias));
  const keyAll = $derived(foundKeys.filter((k) => !known.has(k.fingerprint)).map((k) => k.path));
  const sshState = $derived(triState(aliases, sshAll));
  const keyState = $derived(triState(keyPaths, keyAll));
  const jumpCount = $derived(new Set(sshHosts.flatMap((h) => h.proxyJump)).size);
  const unsupportedHosts = $derived(sshHosts.filter((h) => h.unsupported.length).length);
</script>

{#if report}
  <div class="card">
    <div class="hd"><Icon name="check" class="acc" />{t('welcome.import.finished')}</div>
    <div class="bd">
      <div class="banner ok">
        <Icon name="check" />
        <span>
          {t('welcome.import.added', { hosts: t('common.count.hosts', { count: report.hostsAdded }), keys: t('welcome.count.keys', { count: report.keysAdded }), hostKeys: t('welcome.import.trustedHostKeys', { count: report.knownHostsAdded }) })}
        </span>
      </div>
      {#if report.notes.length}
        <div class="label">{t('welcome.import.changedOnImport')}</div>
        <ul class="skipped scroll selectable">
          {#each report.notes as s, i (i)}<li>{s}</li>{/each}
        </ul>
      {/if}
      {#if report.skipped.length}
        <div class="label">{t('welcome.import.skipped')}</div>
        <ul class="skipped scroll selectable">
          {#each report.skipped as s, i (i)}<li class="mono">{s}</li>{/each}
        </ul>
      {/if}
    </div>
  </div>
  <div class="acts">
    <button class="btn pri" onclick={() => onfinish(report)}>{finishLabel ?? t('common.actions.continue')}<Icon name="right" size={14} /></button>
  </div>
{:else}
  <div class="card imp">
    <div class="hd">
      {#if loading}<span class="spinner"></span>{t('welcome.import.looking')}{:else}{t('welcome.import.found')}{/if}
      <span class="grow"></span><span class="mut">{t('welcome.import.nothingUploaded')}</span>
      <button class="iconbtn" onclick={load} disabled={loading} title={t('welcome.import.scanAgain')} aria-label={t('welcome.import.scanAgain')}><Icon name="refresh" size={14} /></button>
    </div>
    {#if scanError}
      <div class="bd"><div class="banner err"><Icon name="alert" />{scanError}</div></div>
    {:else if scan}
      <div class="scroll body">
        <!-- ~/.ssh/config -->
        <div class="ir" class:dis={!sshSrc?.found}>
          <button class="check {sshState === 'on' ? 'on' : ''}" class:part={sshState === 'part'} role="checkbox" aria-checked={sshState === 'on' ? true : sshState === 'part' ? 'mixed' : false} aria-label={t('welcome.import.sshLabel')} disabled={!sshHosts.length} onclick={() => toggleAll(aliases, sshAll)}></button>
          <Icon name="file" class={sshSrc?.found ? 'acc' : ''} />
          <div class="grow">
            <b>{sshSrc?.path ?? '~/.ssh/config'}</b>
            <small>
              {#if sshSrc?.found}
                {t('common.count.hosts', { count: sshHosts.length })}{#if jumpCount} · {t('welcome.import.jumpHosts', { count: jumpCount })}{/if}{#if unsupportedHosts || scan.unsupportedOptions.length} · {t('welcome.import.unsupportedReported', { count: scan.unsupportedOptions.length || unsupportedHosts })}{/if}
              {:else}{sshSrc?.detail || t('welcome.import.notFound')}{/if}
            </small>
          </div>
          {#if sshHosts.length}
            <button class="btn sm ghost" onclick={() => (showHosts = !showHosts)} aria-expanded={showHosts}>
              {t('welcome.import.nOfTotal', { n: aliases.size, total: sshHosts.length })}<Icon name={showHosts ? 'chevd' : 'chev'} size={13} />
            </button>
          {/if}
        </div>
        {#if showHosts}
          <div class="sub">
            {#each sshHosts as h (h.alias)}
              <button class="sr" role="checkbox" aria-checked={aliases.has(h.alias)} onclick={() => toggle(aliases, h.alias)}>
                <span class="check" class:on={aliases.has(h.alias)}></span>
                <span class="nm">{h.alias}</span>
                <span class="mono mut ellipsis grow">{h.user ? `${h.user}@` : ''}{h.hostname}{h.port && h.port !== 22 ? `:${h.port}` : ''}</span>
                {#if h.proxyJump.length}<span class="chip info">{t('welcome.import.via', { hops: h.proxyJump.join(' → ') })}</span>{/if}
                {#if h.localForwards.length + h.remoteForwards.length + h.dynamicForwards.length}<span class="chip off">{t('welcome.import.tunnels', { count: h.localForwards.length + h.remoteForwards.length + h.dynamicForwards.length })}</span>{/if}
                {#if h.forwardAgent}<span class="chip warn" title={t('welcome.import.agentOffTitle')}>{t('welcome.import.agentOff')}</span>{/if}
                {#if h.unsupported.length}<span class="chip warn" title={h.unsupported.join('\n')}>{t('welcome.import.unsupported', { count: h.unsupported.length })}</span>{/if}
              </button>
            {/each}
          </div>
        {/if}

        <!-- known_hosts -->
        <div class="ir" class:dis={!khSrc?.found}>
          <button class="check" class:on={knownHosts} role="checkbox" aria-checked={knownHosts} aria-label={t('welcome.import.knownLabel')} disabled={!khSrc?.found} onclick={() => (knownHosts = !knownHosts)}></button>
          <Icon name="shield" class={khSrc?.found ? 'acc' : ''} />
          <div class="grow">
            <b>{khSrc?.path ?? '~/.ssh/known_hosts'}</b>
            <small>{khSrc?.found ? t('welcome.import.knownFound', { count: khSrc.count }) : khSrc?.detail || t('welcome.import.notFound')}</small>
          </div>
        </div>

        <!-- keys -->
        <div class="ir" class:dis={!foundKeys.length}>
          <button class="check {keyState === 'on' ? 'on' : ''}" class:part={keyState === 'part'} role="checkbox" aria-checked={keyState === 'on' ? true : keyState === 'part' ? 'mixed' : false} aria-label={t('welcome.import.keysLabel')} disabled={!keyAll.length} onclick={() => toggleAll(keyPaths, keyAll)}></button>
          <Icon name="key" class={foundKeys.length ? 'acc' : ''} />
          <div class="grow">
            <b>{t('welcome.import.keysIn', { path: keySrc?.path ?? '~/.ssh' })}</b>
            <small>
              {#if foundKeys.length}
                {foundKeys.map((k) => (k.encrypted ? t('welcome.import.keyWithPassphrase', { name: k.path.split('/').pop() ?? k.path }) : (k.path.split('/').pop() ?? k.path))).join(' · ')}
              {:else}{keySrc?.detail || t('welcome.import.noKeys')}{/if}
            </small>
          </div>
          {#if foundKeys.length}
            <button class="btn sm ghost" onclick={() => (showKeys = !showKeys)} aria-expanded={showKeys}>
              {t('welcome.import.nOfTotal', { n: keyPaths.size, total: foundKeys.length })}<Icon name={showKeys ? 'chevd' : 'chev'} size={13} />
            </button>
          {/if}
        </div>
        {#if showKeys}
          <div class="sub">
            {#each foundKeys as k (k.path)}
              {@const dup = known.has(k.fingerprint)}
              <button class="sr" role="checkbox" aria-checked={keyPaths.has(k.path)} disabled={dup} onclick={() => toggle(keyPaths, k.path)}>
                <span class="check" class:on={keyPaths.has(k.path)}></span>
                <span class="mono ellipsis grow">{k.path}</span>
                <span class="mut">{k.algorithm}</span>
                {#if k.encrypted}<span class="chip off">{t('welcome.import.passphrase')}</span>{/if}
                {#if dup}<span class="chip ok">{t('welcome.import.inVault')}</span>{/if}
              </button>
            {/each}
          </div>
        {/if}

        <!-- other clients -->
        {#each [{ s: puttySrc, name: t('welcome.import.putty'), get: () => putty, set: (v: boolean) => (putty = v) }, { s: fzSrc, name: t('welcome.import.filezilla'), get: () => filezilla, set: (v: boolean) => (filezilla = v) }] as o (o.name)}
          <div class="ir" class:dis={!o.s?.found}>
            <button class="check" class:on={o.get()} role="checkbox" aria-checked={o.get()} aria-label={t('welcome.import.importSource', { name: o.name })} disabled={!o.s?.found} onclick={() => o.set(!o.get())}></button>
            <Icon name="file" class={o.s?.found ? 'acc' : ''} />
            <div class="grow">
              <b class="ui">{o.name}</b>
              <small>{o.s?.found ? (o.s.path ? t('welcome.import.clientFoundAt', { hosts: t('common.count.hosts', { count: o.s.count }), path: o.s.path }) : t('welcome.import.clientFound', { hosts: t('common.count.hosts', { count: o.s.count }) })) : o.s?.detail || t('welcome.import.notFound')}</small>
            </div>
          </div>
        {/each}

        {#each otherSources as o (o.source)}
          <div class="ir dis">
            <span class="check"></span>
            <Icon name="file" />
            <div class="grow"><b class="ui">{o.source}</b><small>{o.detail}</small></div>
          </div>
        {/each}
      </div>
    {:else if loading}
      <div class="bd"><p class="mut">{t('welcome.import.reading')}</p></div>
    {/if}
  </div>

  {#if scan?.unsupportedOptions.length}
    <div class="banner warn">
      <Icon name="alert" />
      <span class="grow">{t('welcome.import.unsupportedBanner')} <span class="mono">{scan.unsupportedOptions.join(', ')}</span></span>
    </div>
  {/if}

  <div class="acts">
    {#if onskip}<button class="btn ghost" onclick={onskip} disabled={applying}>{skipLabel ?? t('welcome.import.startEmpty')}</button>{/if}
    <button class="btn pri" onclick={apply} disabled={applying || loading || nothing}>
      {#if applying}<span class="spinner"></span>{:else}<Icon name="download" size={15} />{/if}{importLabel}
    </button>
  </div>
{/if}

<style>
  .imp { min-height: 0; }
  .imp .body { max-height: min(52vh, 460px); }
  .ir { display: flex; align-items: center; gap: 12px; padding: 12px 14px; border-bottom: 1px solid var(--line2); font-size: 12.5px; }
  .ir:last-child { border-bottom: none; }
  .ir b { display: block; font-weight: 600; font-family: var(--mono); font-size: 12px; }
  .ir b.ui { font-family: var(--ui); font-size: 12.5px; }
  .ir small { display: block; color: var(--muted); font-size: 11.5px; }
  .ir.dis { opacity: 0.5; }
  .check.part { border-color: var(--accent); background: var(--soft); }
  .check.part::after { content: ''; width: 7px; height: 2px; background: var(--accent); }
  .check:disabled { cursor: default; }
  .sub { display: flex; flex-direction: column; padding: 2px 14px 8px 44px; border-bottom: 1px solid var(--line2); background: color-mix(in srgb, var(--fg) 2.5%, transparent); }
  .sr { display: flex; align-items: center; gap: 9px; padding: 5px 4px; background: none; border: none; color: var(--fg); text-align: left; cursor: pointer; font-size: 12px; min-width: 0; border-radius: 6px; }
  .sr:hover:not(:disabled) { background: color-mix(in srgb, var(--fg) 4%, transparent); }
  .sr:disabled { opacity: 0.6; cursor: default; }
  .sr .nm { font-weight: 600; min-width: 90px; }
  .sr .mono { font-size: 11.5px; }
  .acts { display: flex; justify-content: flex-end; gap: 8px; flex: none; }
  .skipped { list-style: none; max-height: 160px; font-size: 11.5px; color: var(--muted); display: flex; flex-direction: column; gap: 3px; }
</style>
