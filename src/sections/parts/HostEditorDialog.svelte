<script lang="ts">
  // The host editor itself: a draft copy of the host, six tabs mapping the Host type,
  // connection test, delete and save.
  import { onMount, untrack } from 'svelte';
  import Modal from '../../components/Modal.svelte';
  import Icon from '../../components/Icon.svelte';
  import { api, errorMessage } from '../../lib/api';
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
    plural,
    tunnelMapping,
  } from './HostsUtil';

  let { host, isNew, onclose }: { host: T.Host; isNew: boolean; onclose: () => void } = $props();

  type TabId = 'general' | 'auth' | 'jump' | 'terminal' | 'tunnels' | 'advanced';
  const TABS: { id: TabId; label: string }[] = [
    { id: 'general', label: 'General' },
    { id: 'auth', label: 'Authentication' },
    { id: 'jump', label: 'Jump & proxy' },
    { id: 'terminal', label: 'Terminal' },
    { id: 'tunnels', label: 'Tunnels' },
    { id: 'advanced', label: 'Advanced' },
  ];
  const ENCODINGS: [string, string][] = [
    ['utf-8', 'UTF-8'],
    ['iso-8859-1', 'Latin-1 (ISO-8859-1)'],
    ['iso-8859-15', 'Latin-9 (ISO-8859-15)'],
    ['windows-1252', 'Windows-1252'],
    ['windows-1251', 'Windows-1251 (Cyrillic)'],
    ['koi8-r', 'KOI8-R'],
    ['shift_jis', 'Shift-JIS'],
    ['euc-jp', 'EUC-JP'],
    ['euc-kr', 'EUC-KR'],
    ['gbk', 'GBK'],
    ['big5', 'Big5'],
  ];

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
  const portError = $derived(isValidPort(h.port) ? null : 'Use a port from 1 to 65535.');
  const keepaliveError = $derived(Number.isInteger(h.keepaliveSecs) && h.keepaliveSecs >= 0 && h.keepaliveSecs <= 3600 ? null : 'Use 0 to 3600 seconds.');
  /** Per variable row: why its name is rejected, or null. */
  const envErrors = $derived(
    h.envVars.map((v, i) => {
      const n = v.name.trim();
      if (!n) return v.value ? 'Give the variable a name.' : null;
      if (!ENV_NAME.test(n)) return 'Letters, digits and _ only, not starting with a digit.';
      if (h.envVars.findIndex((x) => x.name.trim() === n) !== i) return `${n} is set twice.`;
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
    if (!a) return 'The address is required.';
    if (/\s/.test(a)) return "The address can't contain spaces.";
    if (a.includes('/')) return 'Use a host name or IP address, without a path.';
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
      return 'The port must be a number between 1 and 65535.';
    }
    if (keepaliveError) {
      tab = 'advanced';
      return 'Keepalive must be between 0 and 3600 seconds.';
    }
    const bad = envErrors.findIndex((x) => x);
    if (bad >= 0) {
      tab = 'terminal';
      return `Environment variable ${h.envVars[bad].name.trim() ? `“${h.envVars[bad].name.trim()}”` : `${bad + 1}`}: ${envErrors[bad]}`;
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
      store.toast('success', isNew ? `Added ${saved.label}` : `Saved ${saved.label}`);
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
      store.toast('success', 'Saved password forgotten', 'You will be asked for it next time.');
    } catch (e) {
      store.error('Could not forget the password', e);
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
    return `${k.name} · ${k.label}${k.inAgent ? ' · in agent' : ''}${k.warnings.includes('weak') ? ' · weak' : ''}`;
  }
</script>

<Modal title={isNew ? 'New host' : 'Edit host'} icon="server" width={820} onkey={keydown} onclose={nested ? null : () => requestClose()}>
  {#snippet header()}
    {#if !isNew}<span class="mut hl ellipsis">{host.label}</span>{/if}
    {#if dirty}<span class="chip off">unsaved</span>{/if}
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
            <label for="he-label">Label</label>
            <input id="he-label" bind:this={labelEl} class="input" bind:value={h.label} placeholder={h.address || 'prod-api-01'} />
          </div>
          <div class="ap">
            <div class="field">
              <label for="he-addr">Address</label>
              <input
                id="he-addr"
                bind:this={addrEl}
                class="input mono"
                bind:value={h.address}
                placeholder="10.0.4.11 or user@host:port"
                onblur={addressBlur}
                oninput={() => (addrError = null)}
                aria-invalid={!!addrError}
              />
              {#if addrError}<span class="err">{addrError}</span>{:else}<span class="hint">You can paste user@host:port or a full ssh command.</span>{/if}
            </div>
            <div class="field">
              <label for="he-port">Port</label>
              <input id="he-port" class="input mono" type="number" min="1" max="65535" bind:value={h.port} aria-invalid={!!portError} />
              {#if portError}<span class="err">{portError}</span>{/if}
            </div>
          </div>
          {#if inhPort && inhPort.value !== 22}
            <span class="hint porthint" class:on={h.port === 22}>
              {#if h.port === 22}Connects on port <b>{inhPort.value}</b> from “{inhPort.from.name}”. Leave 22 to use the folder's port.{:else}Leave 22 to use the folder's port ({inhPort.value}).{/if}
            </span>
          {/if}
          <div class="grid2">
            <div class="field">
              <label for="he-user">User</label>
              <input id="he-user" class="input mono" bind:value={h.user} placeholder={inhUser.user ? `${inhUser.user} (from ${inhUser.from === 'identity' ? 'identity ' : ''}${inhUser.source})` : 'your local user'} />
            </div>
            <div class="field">
              <label for="he-folder">Folder</label>
              <select id="he-folder" class="input" bind:value={h.folderId}>
                <option value={null}>No folder</option>
                {#each folders as f (f.folder.id)}<option value={f.folder.id}>{'   '.repeat(f.depth)}{f.folder.name}</option>{/each}
              </select>
            </div>
          </div>
          <div class="field">
            <span class="label">Environment</span>
            <div class="seg" role="radiogroup" aria-label="Environment">
              {#each ['production', 'staging', 'dev', 'none'] as const as e (e)}
                <button class:on={h.environment === e} role="radio" aria-checked={h.environment === e} onclick={() => (h.environment = e)}>{ENV_LABEL[e]}</button>
              {/each}
            </div>
            {#if h.environment === 'none' && inhEnv}
              <span class="hint">Inherits <b>{ENV_LABEL[inhEnv.value]}</b> from the folder “{inhEnv.from.name}”.</span>
            {/if}
          </div>
          <div class="field">
            <span class="label">Color</span>
            <div class="row swatches">
              <button class="sw none" class:on={!h.color} onclick={() => (h.color = null)} aria-label="No color" title="No color"><Icon name="x" size={12} /></button>
              {#each HOST_COLORS as c (c)}
                <button class="sw" class:on={h.color?.toLowerCase() === c.toLowerCase()} style="background:{c}" onclick={() => (h.color = c)} aria-label="Color {c}" title={c}></button>
              {/each}
            </div>
          </div>
        </div>
        <div class="col">
          <div class="field">
            <label for="he-tags">Tags</label>
            <HostsTagInput id="he-tags" bind:tags={h.tags} suggestions={allTags} />
          </div>
          <div class="field grow">
            <label for="he-notes">Notes <span class="faint">· Markdown</span></label>
            <textarea id="he-notes" class="input notes" bind:value={h.notes} placeholder="Runbook links, who owns it, quirks…"></textarea>
          </div>
          <div class="card">
            <div class="opt">
              <div class="t"><b>Favorite</b><small>Pinned in the sidebar and the Favorites list</small></div>
              <button class="toggle" class:on={h.favorite} role="switch" aria-checked={h.favorite} aria-label="Favorite" onclick={() => (h.favorite = !h.favorite)}></button>
            </div>
            <div class="opt">
              <div class="t"><b>Multi-line paste warning</b><small>{env === 'production' ? 'Always on for production hosts' : `Follows Settings: ${pasteSetting === 'always' ? 'always' : pasteSetting === 'production' ? 'production only' : 'never'}`}</small></div>
              <button class="toggle" class:on={env === 'production' || pasteSetting === 'always'} disabled role="switch" aria-checked={env === 'production' || pasteSetting === 'always'} aria-label="Multi-line paste warning"></button>
            </div>
          </div>
        </div>
      </div>
      {#if env === 'production'}
        <div class="banner">
          <Icon name="shieldAlert" class="acc" />
          <span>Production host: its tabs get a colored frame, multi-line paste always warns, and broadcast input and SFTP delete or overwrite ask first.</span>
        </div>
      {/if}
    {:else if tab === 'auth'}
      <div class="two">
        <div class="col">
          <div class="field">
            <label for="he-ident">Identity</label>
            <select id="he-ident" class="input" value={h.auth.identityId ?? ''} onchange={(e) => setIdentity(e.currentTarget.value || null)}>
              <option value="">{inhIdentity ? `From folder: ${store.library.identities.find((i) => i.id === inhIdentity.value)?.name ?? '?'}` : 'None, set user and key here'}</option>
              {#each store.library.identities as i (i.id)}<option value={i.id}>{i.name}{i.user ? ` · ${i.user}` : ''}</option>{/each}
            </select>
            <span class="hint">An identity bundles a user with a key, agent or password, shared by many hosts.</span>
          </div>
          {#if identity}
            <div class="card">
              <div class="bd idsum">
                <div class="kv">
                  <span>User</span><b>{identity.user || h.user || '—'}</b>
                  <span>Key</span><b>{key ? key.name : 'none'}</b>
                  <span>Agent</span><b>{identity.useAgent ? 'yes' : 'no'}</b>
                  <span>Password</span><b>{identity.usePassword ? 'yes' : 'no'}</b>
                </div>
                <button class="btn sm ghost" onclick={() => requestClose(() => store.openSection('keys'))}><Icon name="external" size={13} />Edit identities in Keys</button>
              </div>
            </div>
          {:else}
            <div class="field">
              <label for="he-key">Key</label>
              <select id="he-key" class="input" bind:value={h.auth.keyId}>
                <option value={null}>No specific key</option>
                {#each store.keys as k (k.id)}<option value={k.id}>{keyText(k)}</option>{/each}
              </select>
              {#if key?.warnings.includes('weak')}<span class="err">This key is weak. Consider rotating it from the Keys section.</span>{/if}
              {#if !store.keys.length}<span class="hint">No keys yet. Generate or import one in Keys.</span>{/if}
            </div>
          {/if}
        </div>
        <div class="col">
          <div class="card">
            <div class="opt">
              <div class="t"><b>Keys in the SSH agent</b><small>System agent, 1Password, Bitwarden, KeePassXC…</small></div>
              <button class="toggle" class:on={h.auth.useAgent} role="switch" aria-checked={h.auth.useAgent} aria-label="Use the SSH agent" onclick={() => (h.auth.useAgent = !h.auth.useAgent)}></button>
            </div>
            <div class="opt">
              <div class="t"><b>Password</b><small>Asked in a secure window when the server wants it</small></div>
              <button class="toggle" class:on={h.auth.usePassword} role="switch" aria-checked={h.auth.usePassword} aria-label="Allow password" onclick={() => (h.auth.usePassword = !h.auth.usePassword)}></button>
            </div>
            <div class="opt">
              <div class="t"><b>Keyboard-interactive</b><small>One-time codes and 2FA prompts</small></div>
              <button class="toggle" class:on={h.auth.useKeyboardInteractive} role="switch" aria-checked={h.auth.useKeyboardInteractive} aria-label="Allow keyboard-interactive" onclick={() => (h.auth.useKeyboardInteractive = !h.auth.useKeyboardInteractive)}></button>
            </div>
            <div class="opt">
              <div class="t">
                <b>Saved password</b>
                <small>{savedPassword ? 'Remembered on this device, encrypted in the vault' : isNew ? 'You can choose to remember it the first time you connect' : 'No password saved for this host'}</small>
              </div>
              {#if savedPassword}
                <span class="chip ok">saved</span>
                <button class="btn sm" onclick={forgetPassword}>Forget</button>
              {:else}
                <span class="chip off">none</span>
              {/if}
            </div>
          </div>
          {#if !h.auth.useAgent && !h.auth.usePassword && !h.auth.useKeyboardInteractive && !key && !identity && !inhIdentity}
            <div class="banner warn"><Icon name="alert" />No way to sign in is enabled. Pick a key or turn on one of the methods.</div>
          {/if}
        </div>
      </div>
      <div class="banner">
        <Icon name="lock" class="acc" />
        <span>Passwords are never typed in this window. When the server asks for one, Watermelon opens a separate secure window that this page can't read, and you can choose to remember it there.</span>
      </div>
    {:else if tab === 'jump'}
      <div class="field">
        <span class="label">Jump chain</span>
        <div class="chain">
          <span class="hop"><Icon name="home" size={13} />This computer</span>
          {#each shownChain as id (id)}
            <Icon name="right" size={13} />
            <span class="hop" class:inh={!h.jumpChain.length}><Icon name="server" size={13} />{store.hostById(id)?.label ?? 'missing host'}</span>
          {/each}
          <Icon name="right" size={13} />
          <span class="hop on"><Icon name="server" size={13} />{h.label || h.address || 'this host'}</span>
        </div>
        {#if !h.jumpChain.length && inhJump}
          <span class="hint">Inherited from the folder “{inhJump.from.name}”. Add a hop below to use a different chain for this host.</span>
        {/if}
      </div>

      <div class="card">
        <div class="hd">Hops<span class="mut">· connected in this order</span><span class="grow"></span><button class="btn sm" onclick={() => (picking = true)}><Icon name="plus" size={13} />Add hop</button></div>
        {#if h.jumpChain.length}
          <div class="list">
            {#each h.jumpChain as id, i (id)}
              {@const jh = store.hostById(id)}
              {@const jenv = store.envOf(jh)}
              <div class="lr">
                <span class="step">{i + 1}</span>
                <div class="grow">
                  <b class="row">{jh?.label ?? 'Missing host'}{#if jenv !== 'none'}<span class="badge {jenv}">{ENV_BADGE[jenv]}</span>{/if}</b>
                  <small class="mono">{jh ? `${jh.user ? `${jh.user}@` : ''}${jh.address}${jh.port !== 22 ? `:${jh.port}` : ''}` : 'This host was deleted; remove the hop'}</small>
                </div>
                <button class="iconbtn" onclick={() => moveHop(i, -1)} disabled={i === 0} aria-label="Move up"><Icon name="up" size={14} /></button>
                <button class="iconbtn" onclick={() => moveHop(i, 1)} disabled={i === h.jumpChain.length - 1} aria-label="Move down"><Icon name="down" size={14} /></button>
                <button class="iconbtn" onclick={() => (h.jumpChain = h.jumpChain.filter((x) => x !== id))} aria-label="Remove hop"><Icon name="x" size={14} /></button>
              </div>
            {/each}
          </div>
        {:else}
          <div class="bd"><p class="mut">Direct connection. Add a bastion or jump host if this server is only reachable through another one. Each hop uses its own saved user and key.</p></div>
        {/if}
      </div>

      <div class="card">
        <div class="opt">
          <div class="t"><b>Agent forwarding</b><small>Off by default · only for hosts you fully trust</small></div>
          <button class="toggle" class:on={h.agentForwarding} role="switch" aria-checked={h.agentForwarding} aria-label="Agent forwarding" onclick={() => (h.agentForwarding = !h.agentForwarding)}></button>
        </div>
      </div>
      {#if h.agentForwarding}
        <div class="banner warn">
          <Icon name="alert" />
          <span>While you are connected, anyone with root on this server can ask your agent to sign in to other servers as you. Each use is confirmed in a prompt that shows the host chain.</span>
        </div>
      {/if}
      <p class="faint small">ProxyCommand, SOCKS5 and HTTP CONNECT proxies are planned.</p>
    {:else if tab === 'terminal'}
      <div class="card">
        <div class="opt">
          <div class="t"><b>Attach a tmux session</b><small>Work survives a dropped connection. Starts a plain shell when tmux isn't installed.</small></div>
          {#if h.tmuxSession !== null}
            <input class="input mono tmux" bind:value={h.tmuxSession} aria-label="tmux session name" placeholder="main" />
          {/if}
          <button class="toggle" class:on={h.tmuxSession !== null} role="switch" aria-checked={h.tmuxSession !== null} aria-label="Attach a tmux session" onclick={() => (h.tmuxSession = h.tmuxSession === null ? 'main' : null)}></button>
        </div>
        <div class="opt">
          <div class="t"><b>Shell integration</b><small>Command blocks, exit codes and “SFTP follows the terminal folder”. Injected for the session only; your dotfiles are never edited.</small></div>
          <button class="toggle" class:on={h.shellIntegration} role="switch" aria-checked={h.shellIntegration} aria-label="Shell integration" onclick={() => (h.shellIntegration = !h.shellIntegration)}></button>
        </div>
        <div class="opt">
          <div class="t"><b>Text encoding</b><small>UTF-8 unless the server uses a legacy encoding</small></div>
          <select class="input" bind:value={h.encoding} aria-label="Text encoding">
            {#each ENCODINGS as [v, label] (v)}<option value={v}>{label}</option>{/each}
            {#if !ENCODINGS.some(([v]) => v === h.encoding)}<option value={h.encoding}>{h.encoding}</option>{/if}
          </select>
        </div>
        <div class="opt">
          <div class="t"><b>Color theme</b><small>A different look for this host helps tell servers apart</small></div>
          <select class="input" value={h.termTheme ?? ''} onchange={(e) => (h.termTheme = e.currentTarget.value || null)} aria-label="Terminal color theme">
            <option value="">Same as Settings ({termThemeById(store.settings?.terminal.theme).name})</option>
            {#each TERM_THEMES as t (t.id)}<option value={t.id}>{t.name}</option>{/each}
            {#if h.termTheme && !TERM_THEMES.some((t) => t.id === h.termTheme)}<option value={h.termTheme}>{h.termTheme}</option>{/if}
          </select>
        </div>
      </div>

      <div class="field">
        <label for="he-start">Startup command</label>
        <input id="he-start" class="input mono" value={h.startupCommand ?? ''} oninput={(e) => (h.startupCommand = e.currentTarget.value || null)} placeholder="cd /srv/app && git status" />
        <span class="hint">Typed into the shell after login.</span>
      </div>

      <div class="card">
        <div class="hd">Environment variables<span class="grow"></span><button class="btn sm" onclick={() => (h.envVars = [...h.envVars, { name: '', value: '' }])}><Icon name="plus" size={13} />Add variable</button></div>
        {#if h.envVars.length}
          <div class="bd envs">
            {#each h.envVars as v, i (i)}
              <div class="envrow">
                <input class="input mono" bind:value={v.name} placeholder="NAME" aria-label="Variable name" aria-invalid={!!envErrors[i]} />
                <span class="mut">=</span>
                <input class="input mono" bind:value={v.value} placeholder="value" aria-label="Variable value" />
                <button class="iconbtn" onclick={() => (h.envVars = h.envVars.filter((_, j) => j !== i))} aria-label="Remove variable"><Icon name="x" size={14} /></button>
                {#if envErrors[i]}<span class="err enverr">{envErrors[i]}</span>{/if}
              </div>
            {/each}
            <span class="hint">Sent when the session opens. The server only accepts names listed in its AcceptEnv setting.</span>
          </div>
        {:else}
          <div class="bd"><p class="mut">None. Variables like LANG or EDITOR can be set for this host only.</p></div>
        {/if}
      </div>
    {:else if tab === 'tunnels'}
      {#if isNew}
        <div class="empty">
          <Icon name="tunnel" size={24} />
          <h3>Save the host first</h3>
          <p>Then add local, remote or SOCKS tunnels that go through it, started by hand or when the host connects.</p>
        </div>
      {:else}
        <div class="card">
          <div class="hd">Tunnels through this host<span class="grow"></span><button class="btn sm ghost" onclick={() => requestClose(() => store.openSection('tunnels'))}><Icon name="external" size={13} />Open Tunnels</button><button class="btn sm" onclick={() => requestClose(() => store.openSection('tunnels', { path: `new:${h.id}` }))}><Icon name="plus" size={13} />New tunnel</button></div>
          {#if tunnels.length}
            <div class="list">
              {#each tunnels as t (t.id)}
                {@const s = store.tunnelStatus[t.id]}
                <div class="lr">
                  <span class="ty">{TUNNEL_LETTER[t.kind]}</span>
                  <div class="grow"><b>{t.name}</b><small class="mono">{tunnelMapping(t, h.label || h.address)}</small></div>
                  {#if t.autoStart}<span class="chip off">auto-start</span>{/if}
                  {#if s?.status === 'running'}<span class="chip ok">running · {plural(s.connections, 'connection')}</span>
                  {:else if s?.status === 'error'}<span class="chip warn" title={s.error ?? ''}>error</span>
                  {:else}<span class="chip off">stopped</span>{/if}
                </div>
              {/each}
            </div>
          {:else}
            <div class="bd"><p class="mut">No tunnels go through this host yet. “New tunnel” opens the Tunnels page with this host picked, with presets for PostgreSQL, Redis, SOCKS and more.</p></div>
          {/if}
        </div>
      {/if}
    {:else if tab === 'advanced'}
      <div class="card">
        <div class="opt">
          <div class="t"><b>Reconnect automatically</b><small>After sleep or a network change, with backoff. Transfers resume by themselves.</small></div>
          <button class="toggle" class:on={h.autoReconnect} role="switch" aria-checked={h.autoReconnect} aria-label="Reconnect automatically" onclick={() => (h.autoReconnect = !h.autoReconnect)}></button>
        </div>
        <div class="opt">
          <div class="t"><b>Keepalive</b><small>Seconds between keepalive messages, at least 10. 0 sends one every 2 minutes, so a dead connection is still noticed.</small></div>
          <div class="numcol">
            <input class="input mono num" type="number" min="0" max="3600" bind:value={h.keepaliveSecs} aria-label="Keepalive seconds" aria-invalid={!!keepaliveError} />
            {#if keepaliveError}<span class="err">{keepaliveError}</span>{/if}
          </div>
        </div>
        <div class="opt">
          <div class="t"><b>Compression</b><small>Off by default: on shared connections it can leak what you type through packet sizes</small></div>
          <button class="toggle" class:on={h.compression} role="switch" aria-checked={h.compression} aria-label="Compression" onclick={() => (h.compression = !h.compression)}></button>
        </div>
        <div class="opt">
          <div class="t"><b>Legacy algorithms</b><small>ssh-rsa (SHA-1) signatures and CBC ciphers, for old devices only</small></div>
          <button class="toggle" class:on={h.legacyAlgorithms} role="switch" aria-checked={h.legacyAlgorithms} aria-label="Legacy algorithms" onclick={() => (h.legacyAlgorithms = !h.legacyAlgorithms)}></button>
        </div>
        <div class="opt">
          <div class="t"><b>SFTP start folder</b><small>Where the file browser opens; empty uses the last folder or home</small></div>
          <input class="input mono path" value={h.sftpStartDir ?? ''} oninput={(e) => (h.sftpStartDir = e.currentTarget.value || null)} placeholder="/srv/app" aria-label="SFTP start folder" />
        </div>
        <div class="opt">
          <div class="t"><b>Archived</b><small>Hidden from lists and search, settings kept</small></div>
          <button class="toggle" class:on={h.archived} role="switch" aria-checked={h.archived} aria-label="Archived" onclick={() => (h.archived = !h.archived)}></button>
        </div>
      </div>
      {#if h.legacyAlgorithms}
        <div class="banner warn">
          <Icon name="alert" />
          <span>Legacy algorithms are weaker against tampering and downgrade attacks. Keep this on only while the server can't be updated.</span>
        </div>
      {/if}
      {#if h.compression}
        <div class="banner warn"><Icon name="alert" /><span>Compression is on. Turn it off unless the link is very slow.</span></div>
      {/if}
    {/if}
  </div>

  {#if testing || testResult || testError}
    <div class="test">
      {#if testing}
        <div class="banner"><span class="spinner"></span>Testing the connection… answer any prompt that appears.</div>
      {:else if testResult}
        <div class="banner ok">
          <Icon name="check" />
          <span class="grow">Connected as <b>{testResult.user}</b>{testResult.latencyMs != null ? ` · ${testResult.latencyMs} ms` : ''}{testResult.via.length ? ` · via ${testResult.via.join(' → ')}` : ''}</span>
          <button class="iconbtn" onclick={() => (testResult = null)} aria-label="Dismiss"><Icon name="x" size={13} /></button>
        </div>
        <div class="kv selectable">
          <span>Server</span><code>{testResult.serverVersion || '—'}</code>
          <span>Key exchange</span><code>{testResult.kex}</code>
          <span>Cipher</span><code>{testResult.cipher}{testResult.mac ? ` · ${testResult.mac}` : ''}</code>
          <span>Host key</span><code>{testResult.hostKeyAlgorithm} {testResult.hostKeyFingerprint}</code>
        </div>
      {:else if testError}
        <div class="banner err">
          <Icon name="alert" />
          <span class="grow selectable">{testError}</span>
          <button class="iconbtn" onclick={() => (testError = null)} aria-label="Dismiss"><Icon name="x" size={13} /></button>
        </div>
      {/if}
    </div>
  {/if}

  {#if error}<div class="banner err"><Icon name="alert" /><span class="selectable">{error}</span></div>{/if}

  {#snippet footer()}
    <button class="btn ghost" onclick={test} disabled={testing}>{#if testing}<span class="spinner"></span>{:else}<Icon name="bolt" size={14} />{/if}Test connection</button>
    {#if !isNew}<button class="btn ghost danger" onclick={() => (confirmDelete = true)}><Icon name="trash" size={14} />Delete</button>{/if}
    <span class="grow"></span>
    <button class="btn" onclick={() => requestClose()}>Cancel</button>
    <button class="btn pri" onclick={save} disabled={saving}>{#if saving}<span class="spinner"></span>{:else}<Icon name="check" size={14} />{/if}{isNew ? 'Add host' : 'Save host'}</button>
  {/snippet}
</Modal>

{#if picking}
  <HostsPicker
    title="Add a jump host"
    multiple={false}
    exclude={[...h.jumpChain, ...(h.id ? [h.id] : [])]}
    confirmLabel="Add hop"
    onpick={(ids) => {
      h.jumpChain = [...h.jumpChain, ...ids];
      picking = false;
    }}
    oncancel={() => (picking = false)}
  />
{/if}

{#if confirmDelete}
  <HostsConfirm
    title="Delete {host.label}?"
    confirmLabel="Delete host"
    typeToConfirm={store.envOf(host) === 'production' ? host.label : null}
    onconfirm={remove}
    oncancel={() => (confirmDelete = false)}
  >
    <p>The host is removed with its saved tunnels, saved password and command history. Hosts that jump through it lose that hop. You can undo right after.</p>
  </HostsConfirm>
{/if}

{#if confirmDiscard}
  {@const after = confirmDiscard}
  <HostsConfirm title="Discard changes?" confirmLabel="Discard" icon="alert" onconfirm={() => { const fn = after; confirmDiscard = null; fn(); }} oncancel={() => (confirmDiscard = null)}>
    <p>Your changes to {host.label || 'this host'} haven't been saved.</p>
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
  .porthint.on b { color: var(--fg); }
  .ty { width: 26px; height: 26px; border-radius: var(--rad-s); display: grid; place-items: center; font: 700 12px var(--mono); background: var(--soft); color: var(--accent); flex: none; }
  .test { display: flex; flex-direction: column; gap: 8px; }
  .test .kv { grid-template-columns: 100px 1fr; padding: 0 4px; }
</style>
