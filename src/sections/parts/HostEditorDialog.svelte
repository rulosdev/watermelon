<script lang="ts">
  // The host editor itself: a draft copy of the host, six tabs mapping the Host type,
  // connection test, delete and save.
  import { onMount, untrack } from 'svelte';
  import Modal from '../../components/Modal.svelte';
  import Icon from '../../components/Icon.svelte';
  import Trans from '../../components/Trans.svelte';
  import { api, errorMessage } from '../../lib/api';
  import { t } from '../../lib/i18n.svelte';
  import { store } from '../../lib/state.svelte';
  import type * as T from '../../lib/types';
  import { TERM_THEMES, termThemeById } from '../../lib/termThemes';
  import HostsConfirm from './HostsConfirm.svelte';
  import HostsPicker from './HostsPicker.svelte';
  import HostsTagInput from './HostsTagInput.svelte';
  import { deleteHosts } from './HostsActions';
  import {
    ENV_BADGE,
    ENV_LABEL,
    HOST_COLORS,
    TUNNEL_LETTER,
    deepCopy,
    effectiveUser,
    folderTree,
    inherited,
    isValidPort,
    parseDestination,
    tunnelMapping,
  } from './HostsUtil';

  let { host, isNew, onclose }: { host: T.Host; isNew: boolean; onclose: () => void } = $props();

  type TabId = 'general' | 'auth' | 'jump' | 'terminal' | 'tunnels' | 'advanced';
  const TABS: { id: TabId; label: string }[] = [
    { id: 'general', get label() { return t('hosts.editor.tabGeneral'); } },
    { id: 'auth', get label() { return t('hosts.editor.tabAuth'); } },
    { id: 'jump', get label() { return t('hosts.editor.tabJump'); } },
    { id: 'terminal', get label() { return t('hosts.editor.tabTerminal'); } },
    { id: 'tunnels', get label() { return t('hosts.editor.tabTunnels'); } },
    { id: 'advanced', get label() { return t('hosts.editor.tabAdvanced'); } },
  ];
  const ENCODINGS: [string, string][] = $derived([
    ['utf-8', 'UTF-8'],
    ['iso-8859-1', 'Latin-1 (ISO-8859-1)'],
    ['iso-8859-15', 'Latin-9 (ISO-8859-15)'],
    ['windows-1252', 'Windows-1252'],
    ['windows-1251', t('hosts.editor.encodingCyrillic')],
    ['koi8-r', 'KOI8-R'],
    ['shift_jis', 'Shift-JIS'],
    ['euc-jp', 'EUC-JP'],
    ['euc-kr', 'EUC-KR'],
    ['gbk', 'GBK'],
    ['big5', 'Big5'],
  ]);

  let h = $state<T.Host>(untrack(() => deepCopy(host)));
  const original = untrack(() => JSON.stringify(host));
  let tab = $state<TabId>('general');
  let error = $state<string | null>(null);
  let addrError = $state<string | null>(null);
  let saving = $state(false);
  let testing = $state(false);
  let testResult = $state<T.ConnectionDetails | null>(null);
  let testError = $state<string | null>(null);
  let picking = $state(false);
  let confirmDelete = $state(false);
  let confirmDiscard = $state<(() => void) | null>(null);
  let labelEl: HTMLInputElement | undefined = $state();
  let addrEl: HTMLInputElement | undefined = $state();

  onMount(() => setTimeout(() => (isNew ? addrEl : labelEl)?.focus(), 40));

  const dirty = $derived(JSON.stringify(h) !== original);
  const nested = $derived(picking || confirmDelete || !!confirmDiscard);
  const env = $derived(store.envOf(h));
  const folders = $derived(folderTree(store.library));
  const inhUser = $derived(effectiveUser(store.library, { ...h, user: '' }));
  const inhPort = $derived(inherited(store.library, h.folderId, 'port'));
  const inhEnv = $derived(inherited(store.library, h.folderId, 'environment'));
  const inhIdentity = $derived(inherited(store.library, h.folderId, 'identityId'));
  const inhJump = $derived(inherited(store.library, h.folderId, 'jumpChain'));
  const shownChain = $derived(h.jumpChain.length ? h.jumpChain : (inhJump?.value ?? []));
  const identity = $derived(store.library.identities.find((i) => i.id === h.auth.identityId) ?? null);
  const key = $derived(store.keys.find((k) => k.id === (identity ? identity.keyId : h.auth.keyId)) ?? null);
  const savedPassword = $derived(!!h.id && store.library.savedPasswords.includes(`host:${h.id}`));
  const tunnels = $derived(h.id ? store.tunnels.filter((t) => t.hostId === h.id) : []);
  const allTags = $derived([...new Set(store.library.hosts.flatMap((x) => x.tags))].sort());
  const pasteSetting = $derived(store.settings?.security.pasteWarning ?? 'always');

  // ------------------------------------------------------------ live validation

  const ENV_NAME = /^[A-Za-z_][A-Za-z0-9_]*$/;
  const portError = $derived(isValidPort(h.port) ? null : t('hosts.editor.portRange'));
  const keepaliveError = $derived(Number.isInteger(h.keepaliveSecs) && h.keepaliveSecs >= 0 && h.keepaliveSecs <= 3600 ? null : t('hosts.editor.keepaliveRange'));
  /** Per variable row: why its name is rejected, or null. */
  const envErrors = $derived(
    h.envVars.map((v, i) => {
      const n = v.name.trim();
      if (!n) return v.value ? t('hosts.editor.envNoName') : null;
      if (!ENV_NAME.test(n)) return t('hosts.editor.envBadName');
      if (h.envVars.findIndex((x) => x.name.trim() === n) !== i) return t('hosts.editor.envTwice', { name: n });
      return null;
    }),
  );

  // a fresh edit hides the last save error; the field messages above stay live
  $effect(() => {
    void JSON.stringify(h);
    untrack(() => (error = null));
  });

  // ------------------------------------------------------------ address helpers

  function addressBlur() {
    const p = parseDestination(h.address);
    if (p) {
      h.address = p.host;
      if (p.user && !h.user) h.user = p.user;
      if (p.port) h.port = p.port;
    }
    addrError = validateAddress();
  }

  function validateAddress(): string | null {
    const a = h.address.trim();
    if (!a) return t('hosts.editor.addressRequired');
    if (/\s/.test(a)) return t('hosts.editor.addressSpaces');
    if (a.includes('/')) return t('hosts.editor.addressPath');
    return null;
  }

  function validate(): string | null {
    // a pasted user@host:port or ssh command is split up even without leaving the field
    // (Ctrl+S, Ctrl+Enter)
    addressBlur();
    if (addrError) {
      tab = 'general';
      return addrError;
    }
    if (portError) {
      tab = 'general';
      return t('hosts.editor.portInvalid');
    }
    if (keepaliveError) {
      tab = 'advanced';
      return t('hosts.editor.keepaliveInvalid');
    }
    const bad = envErrors.findIndex((x) => x);
    if (bad >= 0) {
      tab = 'terminal';
      const name = h.envVars[bad].name.trim();
      return name ? t('hosts.editor.envErrorNamed', { name, error: envErrors[bad] }) : t('hosts.editor.envErrorNumber', { n: bad + 1, error: envErrors[bad] });
    }
    return null;
  }

  function cleaned(): T.Host {
    const c = deepCopy($state.snapshot(h) as T.Host);
    c.address = c.address.trim();
    c.label = c.label.trim() || c.address;
    c.user = c.user.trim();
    c.tmuxSession = c.tmuxSession?.trim() || null;
    c.startupCommand = c.startupCommand?.trim() || null;
    c.sftpStartDir = c.sftpStartDir?.trim() || null;
    c.envVars = c.envVars.map((v) => ({ name: v.name.trim(), value: v.value })).filter((v) => v.name);
    if (c.auth.identityId) c.auth.keyId = null;
    return c;
  }

  // ------------------------------------------------------------ actions

  async function save() {
    error = validate();
    if (error || saving) return;
    saving = true;
    try {
      // bookmarks change from the Files pane while this editor is open: keep the latest
      const c = cleaned();
      const live = c.id ? store.hostById(c.id) : undefined;
      const saved = await api.hostSave(live ? { ...c, bookmarks: live.bookmarks ?? c.bookmarks } : c);
      store.toast('success', isNew ? t('hosts.editor.added', { name: saved.label }) : t('hosts.editor.saved', { name: saved.label }));
      onclose();
    } catch (e) {
      error = errorMessage(e);
    } finally {
      saving = false;
    }
  }

  async function test() {
    error = validate();
    if (error || testing) return;
    testing = true;
    testResult = null;
    testError = null;
    try {
      testResult = await api.connectionTest(cleaned());
    } catch (e) {
      testError = errorMessage(e);
    } finally {
      testing = false;
    }
  }

  async function remove() {
    if (await deleteHosts([h.id])) {
      confirmDelete = false;
      onclose();
    }
  }

  async function forgetPassword() {
    try {
      await api.passwordForget(`host:${h.id}`);
      store.toast('success', t('hosts.editor.passwordForgotten'), t('hosts.editor.passwordForgottenBody'));
    } catch (e) {
      store.error(t('hosts.editor.passwordForgetFailed'), e);
    }
  }

  function requestClose(after?: () => void) {
    if (dirty && !saving) {
      confirmDiscard = () => {
        onclose();
        after?.();
      };
    } else {
      onclose();
      after?.();
    }
  }

  function setIdentity(id: string | null) {
    h.auth.identityId = id;
    if (id) h.auth.keyId = null;
  }

  function moveHop(i: number, d: number) {
    const j = i + d;
    if (j < 0 || j >= h.jumpChain.length) return;
    const c = [...h.jumpChain];
    [c[i], c[j]] = [c[j], c[i]];
    h.jumpChain = c;
  }

  function keydown(e: KeyboardEvent) {
    if (nested) return;
    if ((e.ctrlKey || e.metaKey) && (e.key === 's' || e.key === 'Enter')) {
      e.preventDefault();
      save();
    }
  }

  function keyText(k: T.KeyInfo): string {
    return `${k.name} · ${k.label}${k.inAgent ? ` · ${t('hosts.editor.keyInAgent')}` : ''}${k.warnings.includes('weak') ? ` · ${t('hosts.editor.keyWeak')}` : ''}`;
  }
</script>

<Modal title={isNew ? t('hosts.editor.titleNew') : t('hosts.editor.titleEdit')} icon="server" width={820} onkey={keydown} onclose={nested ? null : () => requestClose()}>
  {#snippet header()}
    {#if !isNew}<span class="mut hl ellipsis">{host.label}</span>{/if}
    {#if dirty}<span class="chip off">{t('hosts.editor.unsaved')}</span>{/if}
  {/snippet}

  <div class="tabsbar edtabs" role="tablist">
    {#each TABS as t (t.id)}
      <button class:on={tab === t.id} role="tab" aria-selected={tab === t.id} onclick={() => (tab = t.id)}>
        {t.label}{#if t.id === 'tunnels' && tunnels.length}<span class="cnt">{tunnels.length}</span>{/if}
      </button>
    {/each}
  </div>

  <div class="pane">
    {#if tab === 'general'}
      <div class="two">
        <div class="col">
          <div class="field">
            <label for="he-label">{t('hosts.editor.label')}</label>
            <input id="he-label" bind:this={labelEl} class="input" bind:value={h.label} placeholder={h.address || 'prod-api-01'} />
          </div>
          <div class="ap">
            <div class="field">
              <label for="he-addr">{t('hosts.editor.address')}</label>
              <input
                id="he-addr"
                bind:this={addrEl}
                class="input mono"
                bind:value={h.address}
                placeholder={t('hosts.editor.addressPlaceholder')}
                onblur={addressBlur}
                oninput={() => (addrError = null)}
                aria-invalid={!!addrError}
              />
              {#if addrError}<span class="err">{addrError}</span>{:else}<span class="hint">{t('hosts.editor.addressHint')}</span>{/if}
            </div>
            <div class="field">
              <label for="he-port">{t('hosts.field.port')}</label>
              <input id="he-port" class="input mono" type="number" min="1" max="65535" bind:value={h.port} aria-invalid={!!portError} />
              {#if portError}<span class="err">{portError}</span>{/if}
            </div>
          </div>
          {#if inhPort && inhPort.value !== 22}
            <span class="hint porthint" class:on={h.port === 22}>
              {#if h.port === 22}<Trans k="hosts.editor.portInherited" p={{ port: String(inhPort.value), folder: inhPort.from.name }} />{:else}{t('hosts.editor.portLeave22', { port: String(inhPort.value) })}{/if}
            </span>
          {/if}
          <div class="grid2">
            <div class="field">
              <label for="he-user">{t('hosts.field.user')}</label>
              <input id="he-user" class="input mono" bind:value={h.user} placeholder={inhUser.user ? (inhUser.from === 'identity' ? t('hosts.editor.userFromIdentity', { user: inhUser.user, source: inhUser.source }) : t('hosts.editor.userFromFolder', { user: inhUser.user, source: inhUser.source })) : t('hosts.editor.userLocal')} />
            </div>
            <div class="field">
              <label for="he-folder">{t('hosts.field.folder')}</label>
              <select id="he-folder" class="input" bind:value={h.folderId}>
                <option value={null}>{t('hosts.bulk.noFolder')}</option>
                {#each folders as f (f.folder.id)}<option value={f.folder.id}>{'   '.repeat(f.depth)}{f.folder.name}</option>{/each}
              </select>
            </div>
          </div>
          <div class="field">
            <span class="label">{t('hosts.field.environment')}</span>
            <div class="seg" role="radiogroup" aria-label={t('hosts.field.environment')}>
              {#each ['production', 'staging', 'dev', 'none'] as const as e (e)}
                <button class:on={h.environment === e} role="radio" aria-checked={h.environment === e} onclick={() => (h.environment = e)}>{ENV_LABEL[e]}</button>
              {/each}
            </div>
            {#if h.environment === 'none' && inhEnv}
              <span class="hint"><Trans k="hosts.editor.envInherited" p={{ env: ENV_LABEL[inhEnv.value], folder: inhEnv.from.name }} /></span>
            {/if}
          </div>
          <div class="field">
            <span class="label">{t('hosts.field.color')}</span>
            <div class="row swatches">
              <button class="sw none" class:on={!h.color} onclick={() => (h.color = null)} aria-label={t('hosts.field.noColor')} title={t('hosts.field.noColor')}><Icon name="x" size={12} /></button>
              {#each HOST_COLORS as c (c)}
                <button class="sw" class:on={h.color?.toLowerCase() === c.toLowerCase()} style="background:{c}" onclick={() => (h.color = c)} aria-label={t('hosts.field.colorSwatch', { color: c })} title={c}></button>
              {/each}
            </div>
          </div>
        </div>
        <div class="col">
          <div class="field">
            <label for="he-tags">{t('hosts.field.tags')}</label>
            <HostsTagInput id="he-tags" bind:tags={h.tags} suggestions={allTags} />
          </div>
          <div class="field grow">
            <label for="he-notes">{t('hosts.editor.notes')} <span class="faint">· Markdown</span></label>
            <textarea id="he-notes" class="input notes" bind:value={h.notes} placeholder={t('hosts.editor.notesPlaceholder')}></textarea>
          </div>
          <div class="card">
            <div class="opt">
              <div class="t"><b>{t('hosts.editor.favorite')}</b><small>{t('hosts.editor.favoriteHint')}</small></div>
              <button class="toggle" class:on={h.favorite} role="switch" aria-checked={h.favorite} aria-label={t('hosts.editor.favorite')} onclick={() => (h.favorite = !h.favorite)}></button>
            </div>
            <div class="opt">
              <div class="t"><b>{t('hosts.editor.pasteWarning')}</b><small>{env === 'production' ? t('hosts.editor.pasteAlwaysProd') : pasteSetting === 'always' ? t('hosts.editor.pasteFollowsAlways') : pasteSetting === 'production' ? t('hosts.editor.pasteFollowsProduction') : t('hosts.editor.pasteFollowsNever')}</small></div>
              <button class="toggle" class:on={env === 'production' || pasteSetting === 'always'} disabled role="switch" aria-checked={env === 'production' || pasteSetting === 'always'} aria-label={t('hosts.editor.pasteWarning')}></button>
            </div>
          </div>
        </div>
      </div>
      {#if env === 'production'}
        <div class="banner">
          <Icon name="shieldAlert" class="acc" />
          <span>{t('hosts.editor.prodBanner')}</span>
        </div>
      {/if}
    {:else if tab === 'auth'}
      <div class="two">
        <div class="col">
          <div class="field">
            <label for="he-ident">{t('hosts.field.identity')}</label>
            <select id="he-ident" class="input" value={h.auth.identityId ?? ''} onchange={(e) => setIdentity(e.currentTarget.value || null)}>
              <option value="">{inhIdentity ? t('hosts.editor.identityFromFolder', { name: store.library.identities.find((i) => i.id === inhIdentity.value)?.name ?? '?' }) : t('hosts.editor.identityNone')}</option>
              {#each store.library.identities as i (i.id)}<option value={i.id}>{i.name}{i.user ? ` · ${i.user}` : ''}</option>{/each}
            </select>
            <span class="hint">{t('hosts.editor.identityHint')}</span>
          </div>
          {#if identity}
            <div class="card">
              <div class="bd idsum">
                <div class="kv">
                  <span>{t('hosts.field.user')}</span><b>{identity.user || h.user || '—'}</b>
                  <span>{t('hosts.field.key')}</span><b>{key ? key.name : t('hosts.editor.keyNone')}</b>
                  <span>{t('hosts.editor.agent')}</span><b>{identity.useAgent ? t('hosts.editor.yes') : t('hosts.editor.no')}</b>
                  <span>{t('hosts.editor.password')}</span><b>{identity.usePassword ? t('hosts.editor.yes') : t('hosts.editor.no')}</b>
                </div>
                <button class="btn sm ghost" onclick={() => requestClose(() => store.openSection('keys'))}><Icon name="external" size={13} />{t('hosts.editor.editIdentities')}</button>
              </div>
            </div>
          {:else}
            <div class="field">
              <label for="he-key">{t('hosts.field.key')}</label>
              <select id="he-key" class="input" bind:value={h.auth.keyId}>
                <option value={null}>{t('hosts.editor.noSpecificKey')}</option>
                {#each store.keys as k (k.id)}<option value={k.id}>{keyText(k)}</option>{/each}
              </select>
              {#if key?.warnings.includes('weak')}<span class="err">{t('hosts.editor.keyWeakWarning')}</span>{/if}
              {#if !store.keys.length}<span class="hint">{t('hosts.editor.noKeys')}</span>{/if}
            </div>
          {/if}
        </div>
        <div class="col">
          <div class="card">
            <div class="opt">
              <div class="t"><b>{t('hosts.editor.agentKeys')}</b><small>{t('hosts.editor.agentKeysHint')}</small></div>
              <button class="toggle" class:on={h.auth.useAgent} role="switch" aria-checked={h.auth.useAgent} aria-label={t('hosts.editor.agentKeysAria')} onclick={() => (h.auth.useAgent = !h.auth.useAgent)}></button>
            </div>
            <div class="opt">
              <div class="t"><b>{t('hosts.editor.password')}</b><small>{t('hosts.editor.passwordHint')}</small></div>
              <button class="toggle" class:on={h.auth.usePassword} role="switch" aria-checked={h.auth.usePassword} aria-label={t('hosts.editor.passwordAria')} onclick={() => (h.auth.usePassword = !h.auth.usePassword)}></button>
            </div>
            <div class="opt">
              <div class="t"><b>{t('hosts.editor.kbdInteractive')}</b><small>{t('hosts.editor.kbdInteractiveHint')}</small></div>
              <button class="toggle" class:on={h.auth.useKeyboardInteractive} role="switch" aria-checked={h.auth.useKeyboardInteractive} aria-label={t('hosts.editor.kbdInteractiveAria')} onclick={() => (h.auth.useKeyboardInteractive = !h.auth.useKeyboardInteractive)}></button>
            </div>
            <div class="opt">
              <div class="t">
                <b>{t('hosts.editor.savedPassword')}</b>
                <small>{savedPassword ? t('hosts.editor.savedPasswordYes') : isNew ? t('hosts.editor.savedPasswordNew') : t('hosts.editor.savedPasswordNo')}</small>
              </div>
              {#if savedPassword}
                <span class="chip ok">{t('hosts.editor.savedChip')}</span>
                <button class="btn sm" onclick={forgetPassword}>{t('common.actions.forget')}</button>
              {:else}
                <span class="chip off">{t('hosts.editor.noneChip')}</span>
              {/if}
            </div>
          </div>
          {#if !h.auth.useAgent && !h.auth.usePassword && !h.auth.useKeyboardInteractive && !key && !identity && !inhIdentity}
            <div class="banner warn"><Icon name="alert" />{t('hosts.editor.noAuth')}</div>
          {/if}
        </div>
      </div>
      <div class="banner">
        <Icon name="lock" class="acc" />
        <span>{t('hosts.editor.passwordBanner')}</span>
      </div>
    {:else if tab === 'jump'}
      <div class="field">
        <span class="label">{t('hosts.jump.chain')}</span>
        <div class="chain">
          <span class="hop"><Icon name="home" size={13} />{t('hosts.jump.thisComputer')}</span>
          {#each shownChain as id (id)}
            <Icon name="right" size={13} />
            <span class="hop" class:inh={!h.jumpChain.length}><Icon name="server" size={13} />{store.hostById(id)?.label ?? t('hosts.jump.missingHost')}</span>
          {/each}
          <Icon name="right" size={13} />
          <span class="hop on"><Icon name="server" size={13} />{h.label || h.address || t('hosts.jump.thisHost')}</span>
        </div>
        {#if !h.jumpChain.length && inhJump}
          <span class="hint">{t('hosts.jump.inherited', { folder: inhJump.from.name })}</span>
        {/if}
      </div>

      <div class="card">
        <div class="hd">{t('hosts.jump.hops')}<span class="mut">{t('hosts.jump.hopsOrder')}</span><span class="grow"></span><button class="btn sm" onclick={() => (picking = true)}><Icon name="plus" size={13} />{t('hosts.jump.addHop')}</button></div>
        {#if h.jumpChain.length}
          <div class="list">
            {#each h.jumpChain as id, i (id)}
              {@const jh = store.hostById(id)}
              {@const jenv = store.envOf(jh)}
              <div class="lr">
                <span class="step">{i + 1}</span>
                <div class="grow">
                  <b class="row">{jh?.label ?? t('hosts.jump.missingHostTitle')}{#if jenv !== 'none'}<span class="badge {jenv}">{ENV_BADGE[jenv]}</span>{/if}</b>
                  <small class="mono">{jh ? `${jh.user ? `${jh.user}@` : ''}${jh.address}${jh.port !== 22 ? `:${jh.port}` : ''}` : t('hosts.jump.deletedHop')}</small>
                </div>
                <button class="iconbtn" onclick={() => moveHop(i, -1)} disabled={i === 0} aria-label={t('hosts.jump.moveUp')}><Icon name="up" size={14} /></button>
                <button class="iconbtn" onclick={() => moveHop(i, 1)} disabled={i === h.jumpChain.length - 1} aria-label={t('hosts.jump.moveDown')}><Icon name="down" size={14} /></button>
                <button class="iconbtn" onclick={() => (h.jumpChain = h.jumpChain.filter((x) => x !== id))} aria-label={t('hosts.jump.removeHop')}><Icon name="x" size={14} /></button>
              </div>
            {/each}
          </div>
        {:else}
          <div class="bd"><p class="mut">{t('hosts.jump.direct')}</p></div>
        {/if}
      </div>

      <div class="card">
        <div class="opt">
          <div class="t"><b>{t('hosts.editor.agentForwarding')}</b><small>{t('hosts.editor.agentForwardingHint')}</small></div>
          <button class="toggle" class:on={h.agentForwarding} role="switch" aria-checked={h.agentForwarding} aria-label={t('hosts.editor.agentForwarding')} onclick={() => (h.agentForwarding = !h.agentForwarding)}></button>
        </div>
      </div>
      {#if h.agentForwarding}
        <div class="banner warn">
          <Icon name="alert" />
          <span>{t('hosts.editor.agentForwardingBanner')}</span>
        </div>
      {/if}
      <p class="faint small">{t('hosts.editor.proxiesPlanned')}</p>
    {:else if tab === 'terminal'}
      <div class="card">
        <div class="opt">
          <div class="t"><b>{t('hosts.editor.tmux')}</b><small>{t('hosts.editor.tmuxHint')}</small></div>
          {#if h.tmuxSession !== null}
            <input class="input mono tmux" bind:value={h.tmuxSession} aria-label={t('hosts.editor.tmuxName')} placeholder="main" />
          {/if}
          <button class="toggle" class:on={h.tmuxSession !== null} role="switch" aria-checked={h.tmuxSession !== null} aria-label={t('hosts.editor.tmux')} onclick={() => (h.tmuxSession = h.tmuxSession === null ? 'main' : null)}></button>
        </div>
        <div class="opt">
          <div class="t"><b>{t('hosts.editor.shellIntegration')}</b><small>{t('hosts.editor.shellIntegrationHint')}</small></div>
          <button class="toggle" class:on={h.shellIntegration} role="switch" aria-checked={h.shellIntegration} aria-label={t('hosts.editor.shellIntegration')} onclick={() => (h.shellIntegration = !h.shellIntegration)}></button>
        </div>
        <div class="opt">
          <div class="t"><b>{t('hosts.editor.encoding')}</b><small>{t('hosts.editor.encodingHint')}</small></div>
          <select class="input" bind:value={h.encoding} aria-label={t('hosts.editor.encoding')}>
            {#each ENCODINGS as [v, label] (v)}<option value={v}>{label}</option>{/each}
            {#if !ENCODINGS.some(([v]) => v === h.encoding)}<option value={h.encoding}>{h.encoding}</option>{/if}
          </select>
        </div>
        <div class="opt">
          <div class="t"><b>{t('hosts.editor.theme')}</b><small>{t('hosts.editor.themeHint')}</small></div>
          <select class="input" value={h.termTheme ?? ''} onchange={(e) => (h.termTheme = e.currentTarget.value || null)} aria-label={t('hosts.editor.themeAria')}>
            <option value="">{t('hosts.editor.themeDefault', { theme: termThemeById(store.settings?.terminal.theme).name })}</option>
            {#each TERM_THEMES as t (t.id)}<option value={t.id}>{t.name}</option>{/each}
            {#if h.termTheme && !TERM_THEMES.some((t) => t.id === h.termTheme)}<option value={h.termTheme}>{h.termTheme}</option>{/if}
          </select>
        </div>
      </div>

      <div class="field">
        <label for="he-start">{t('hosts.editor.startup')}</label>
        <input id="he-start" class="input mono" value={h.startupCommand ?? ''} oninput={(e) => (h.startupCommand = e.currentTarget.value || null)} placeholder="cd /srv/app && git status" />
        <span class="hint">{t('hosts.editor.startupHint')}</span>
      </div>

      <div class="card">
        <div class="hd">{t('hosts.editor.envVars')}<span class="grow"></span><button class="btn sm" onclick={() => (h.envVars = [...h.envVars, { name: '', value: '' }])}><Icon name="plus" size={13} />{t('hosts.editor.envAdd')}</button></div>
        {#if h.envVars.length}
          <div class="bd envs">
            {#each h.envVars as v, i (i)}
              <div class="envrow">
                <input class="input mono" bind:value={v.name} placeholder={t('hosts.editor.envNamePlaceholder')} aria-label={t('hosts.editor.envName')} aria-invalid={!!envErrors[i]} />
                <span class="mut">=</span>
                <input class="input mono" bind:value={v.value} placeholder={t('hosts.editor.envValuePlaceholder')} aria-label={t('hosts.editor.envValue')} />
                <button class="iconbtn" onclick={() => (h.envVars = h.envVars.filter((_, j) => j !== i))} aria-label={t('hosts.editor.envRemove')}><Icon name="x" size={14} /></button>
                {#if envErrors[i]}<span class="err enverr">{envErrors[i]}</span>{/if}
              </div>
            {/each}
            <span class="hint">{t('hosts.editor.envHint')}</span>
          </div>
        {:else}
          <div class="bd"><p class="mut">{t('hosts.editor.envEmpty')}</p></div>
        {/if}
      </div>
    {:else if tab === 'tunnels'}
      {#if isNew}
        <div class="empty">
          <Icon name="tunnel" size={24} />
          <h3>{t('hosts.editor.tunnelsSaveFirst')}</h3>
          <p>{t('hosts.editor.tunnelsSaveFirstBody')}</p>
        </div>
      {:else}
        <div class="card">
          <div class="hd">{t('hosts.editor.tunnelsTitle')}<span class="grow"></span><button class="btn sm ghost" onclick={() => requestClose(() => store.openSection('tunnels'))}><Icon name="external" size={13} />{t('hosts.editor.tunnelsOpen')}</button><button class="btn sm" onclick={() => requestClose(() => store.openSection('tunnels', { path: `new:${h.id}` }))}><Icon name="plus" size={13} />{t('hosts.editor.tunnelsNew')}</button></div>
          {#if tunnels.length}
            <div class="list">
              {#each tunnels as tn (tn.id)}
                {@const s = store.tunnelStatus[tn.id]}
                <div class="lr">
                  <span class="ty">{TUNNEL_LETTER[tn.kind]}</span>
                  <div class="grow"><b>{tn.name}</b><small class="mono">{tunnelMapping(tn, h.label || h.address)}</small></div>
                  {#if tn.autoStart}<span class="chip off">{t('hosts.editor.tunnelAutoStart')}</span>{/if}
                  {#if s?.status === 'running'}<span class="chip ok">{t('hosts.editor.tunnelRunning', { count: s.connections })}</span>
                  {:else if s?.status === 'error'}<span class="chip warn" title={s.error ?? ''}>{t('hosts.editor.tunnelError')}</span>
                  {:else}<span class="chip off">{t('hosts.editor.tunnelStopped')}</span>{/if}
                </div>
              {/each}
            </div>
          {:else}
            <div class="bd"><p class="mut">{t('hosts.editor.tunnelsEmpty')}</p></div>
          {/if}
        </div>
      {/if}
    {:else if tab === 'advanced'}
      <div class="card">
        <div class="opt">
          <div class="t"><b>{t('hosts.editor.autoReconnect')}</b><small>{t('hosts.editor.autoReconnectHint')}</small></div>
          <button class="toggle" class:on={h.autoReconnect} role="switch" aria-checked={h.autoReconnect} aria-label={t('hosts.editor.autoReconnect')} onclick={() => (h.autoReconnect = !h.autoReconnect)}></button>
        </div>
        <div class="opt">
          <div class="t"><b>{t('hosts.editor.keepalive')}</b><small>{t('hosts.editor.keepaliveHint')}</small></div>
          <div class="numcol">
            <input class="input mono num" type="number" min="0" max="3600" bind:value={h.keepaliveSecs} aria-label={t('hosts.editor.keepaliveAria')} aria-invalid={!!keepaliveError} />
            {#if keepaliveError}<span class="err">{keepaliveError}</span>{/if}
          </div>
        </div>
        <div class="opt">
          <div class="t"><b>{t('hosts.editor.compression')}</b><small>{t('hosts.editor.compressionHint')}</small></div>
          <button class="toggle" class:on={h.compression} role="switch" aria-checked={h.compression} aria-label={t('hosts.editor.compression')} onclick={() => (h.compression = !h.compression)}></button>
        </div>
        <div class="opt">
          <div class="t"><b>{t('hosts.editor.legacy')}</b><small>{t('hosts.editor.legacyHint')}</small></div>
          <button class="toggle" class:on={h.legacyAlgorithms} role="switch" aria-checked={h.legacyAlgorithms} aria-label={t('hosts.editor.legacy')} onclick={() => (h.legacyAlgorithms = !h.legacyAlgorithms)}></button>
        </div>
        <div class="opt">
          <div class="t"><b>{t('hosts.editor.sftpStart')}</b><small>{t('hosts.editor.sftpStartHint')}</small></div>
          <input class="input mono path" value={h.sftpStartDir ?? ''} oninput={(e) => (h.sftpStartDir = e.currentTarget.value || null)} placeholder="/srv/app" aria-label={t('hosts.editor.sftpStart')} />
        </div>
        <div class="opt">
          <div class="t"><b>{t('hosts.editor.archived')}</b><small>{t('hosts.editor.archivedHint')}</small></div>
          <button class="toggle" class:on={h.archived} role="switch" aria-checked={h.archived} aria-label={t('hosts.editor.archived')} onclick={() => (h.archived = !h.archived)}></button>
        </div>
      </div>
      {#if h.legacyAlgorithms}
        <div class="banner warn">
          <Icon name="alert" />
          <span>{t('hosts.editor.legacyBanner')}</span>
        </div>
      {/if}
      {#if h.compression}
        <div class="banner warn"><Icon name="alert" /><span>{t('hosts.editor.compressionBanner')}</span></div>
      {/if}
    {/if}
  </div>

  {#if testing || testResult || testError}
    <div class="test">
      {#if testing}
        <div class="banner"><span class="spinner"></span>{t('hosts.editor.testing')}</div>
      {:else if testResult}
        <div class="banner ok">
          <Icon name="check" />
          <span class="grow"><Trans k="hosts.editor.testConnectedAs" p={{ user: testResult.user }} />{testResult.latencyMs != null ? ` · ${t('hosts.editor.testLatency', { ms: testResult.latencyMs })}` : ''}{testResult.via.length ? ` · ${t('hosts.editor.testVia', { chain: testResult.via.join(' → ') })}` : ''}</span>
          <button class="iconbtn" onclick={() => (testResult = null)} aria-label={t('common.actions.dismiss')}><Icon name="x" size={13} /></button>
        </div>
        <div class="kv selectable">
          <span>{t('hosts.editor.testServer')}</span><code>{testResult.serverVersion || '—'}</code>
          <span>{t('hosts.editor.testKex')}</span><code>{testResult.kex}</code>
          <span>{t('hosts.editor.testCipher')}</span><code>{testResult.cipher}{testResult.mac ? ` · ${testResult.mac}` : ''}</code>
          <span>{t('hosts.editor.testHostKey')}</span><code>{testResult.hostKeyAlgorithm} {testResult.hostKeyFingerprint}</code>
        </div>
      {:else if testError}
        <div class="banner err">
          <Icon name="alert" />
          <span class="grow selectable">{testError}</span>
          <button class="iconbtn" onclick={() => (testError = null)} aria-label={t('common.actions.dismiss')}><Icon name="x" size={13} /></button>
        </div>
      {/if}
    </div>
  {/if}

  {#if error}<div class="banner err"><Icon name="alert" /><span class="selectable">{error}</span></div>{/if}

  {#snippet footer()}
    <button class="btn ghost" onclick={test} disabled={testing}>{#if testing}<span class="spinner"></span>{:else}<Icon name="bolt" size={14} />{/if}{t('hosts.editor.test')}</button>
    {#if !isNew}<button class="btn ghost danger" onclick={() => (confirmDelete = true)}><Icon name="trash" size={14} />{t('common.actions.delete')}</button>{/if}
    <span class="grow"></span>
    <button class="btn" onclick={() => requestClose()}>{t('common.actions.cancel')}</button>
    <button class="btn pri" onclick={save} disabled={saving}>{#if saving}<span class="spinner"></span>{:else}<Icon name="check" size={14} />{/if}{isNew ? t('hosts.editor.addHost') : t('hosts.editor.saveHost')}</button>
  {/snippet}
</Modal>

{#if picking}
  <HostsPicker
    title={t('hosts.jump.pickTitle')}
    multiple={false}
    exclude={[...h.jumpChain, ...(h.id ? [h.id] : [])]}
    confirmLabel={t('hosts.jump.addHop')}
    onpick={(ids) => {
      h.jumpChain = [...h.jumpChain, ...ids];
      picking = false;
    }}
    oncancel={() => (picking = false)}
  />
{/if}

{#if confirmDelete}
  <HostsConfirm
    title={t('hosts.delete.title', { count: 1, name: host.label })}
    confirmLabel={t('hosts.delete.confirm', { count: 1 })}
    typeToConfirm={store.envOf(host) === 'production' ? host.label : null}
    onconfirm={remove}
    oncancel={() => (confirmDelete = false)}
  >
    <p>{t('hosts.editor.deleteBody')}</p>
  </HostsConfirm>
{/if}

{#if confirmDiscard}
  {@const after = confirmDiscard}
  <HostsConfirm title={t('hosts.editor.discardTitle')} confirmLabel={t('hosts.editor.discard')} icon="alert" onconfirm={() => { const fn = after; confirmDiscard = null; fn(); }} oncancel={() => (confirmDiscard = null)}>
    <p>{host.label ? t('hosts.editor.discardBody', { name: host.label }) : t('hosts.editor.discardBodyThis')}</p>
  </HostsConfirm>
{/if}

<style>
  .hl { font-weight: 400; max-width: 280px; }
  .edtabs { margin: -16px -18px 0; padding: 0 14px; }
  .cnt { margin-left: 6px; font-size: 10.5px; padding: 0 5px; border-radius: 999px; background: var(--soft); color: var(--accent); }
  .pane { display: flex; flex-direction: column; gap: 14px; min-height: 380px; padding-top: 4px; }
  .two { display: grid; grid-template-columns: minmax(0, 1fr) minmax(0, 1fr); gap: 18px; }
  .ap { display: grid; grid-template-columns: minmax(0, 1fr) 92px; gap: 12px; }
  .notes { min-height: 92px; flex: 1; }
  .swatches { gap: 6px; flex-wrap: wrap; }
  .sw { width: 22px; height: 22px; border-radius: 6px; border: 2px solid transparent; cursor: pointer; display: grid; place-items: center; color: var(--muted); transition: transform var(--t-fast) var(--ease-out), box-shadow var(--t-base) var(--ease-out); }
  .sw:hover { transform: scale(1.08); }
  .sw:active { transform: scale(0.94); }
  .sw.none { background: var(--inp); border-color: var(--line); }
  .sw.on { box-shadow: 0 0 0 2px var(--card), 0 0 0 4px var(--fg); }
  .idsum { gap: 10px; }
  .chain { display: flex; align-items: center; gap: 6px; flex-wrap: wrap; font-size: 12px; color: var(--muted); }
  .hop { display: inline-flex; align-items: center; gap: 6px; padding: 5px 10px; border-radius: var(--rad-s); border: 1px solid var(--line); background: var(--inp); color: var(--fg); }
  .hop.on { border-color: var(--accent); background: var(--soft); }
  .hop.inh { border-style: dashed; color: var(--muted); }
  .step { width: 22px; height: 22px; border-radius: 50%; display: grid; place-items: center; border: 1px solid var(--line); font-size: 11px; color: var(--muted); flex: none; }
  .iconbtn:disabled { opacity: 0.3; cursor: default; }
  .small { font-size: 11.5px; }
  .opt .input.tmux { width: 120px; }
  .opt .input.num { width: 90px; }
  .opt .input.path { width: 200px; }
  .envs { gap: 8px; }
  .envrow { display: grid; grid-template-columns: minmax(0, 0.8fr) auto minmax(0, 1.2fr) auto; gap: 8px; align-items: center; }
  .enverr { grid-column: 1 / -1; margin-top: -4px; }
  .numcol { display: flex; flex-direction: column; align-items: flex-end; gap: 3px; }
  .porthint { margin-top: -6px; }
  .porthint.on :global(b) { color: var(--fg); }
  .ty { width: 26px; height: 26px; border-radius: var(--rad-s); display: grid; place-items: center; font: 700 12px var(--mono); background: var(--soft); color: var(--accent); flex: none; }
  .test { display: flex; flex-direction: column; gap: 8px; }
  .test .kv { grid-template-columns: 100px 1fr; padding: 0 4px; }
</style>
