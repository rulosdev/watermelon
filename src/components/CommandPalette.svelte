<script lang="ts">
  // Command palette: hosts (field search, recent first), open tabs, actions, settings pages,
  // workspaces, snippets and tunnels. → or Tab on a host or snippet shows its own actions.
  import Icon from './Icon.svelte';
  import { api } from '../lib/api';
  import { store, SECTIONS, blankHost, fmtAgo, type Tab } from '../lib/state.svelte';
  import { actionFor, binding, pretty } from '../lib/keys';
  import { fadeOut, liftOut } from '../lib/motion';
  import { popModal, pushModal } from '../lib/modalStack';
  import { isLiveTerminal, runInTerminal } from '../lib/run';
  import type * as T from '../lib/types';
  import { copyAddress, copySshCommand, disconnect, newTunnelThrough, setFavorite } from '../sections/parts/HostsActions';
  import { effectivePort, effectiveUser, hostColor, hostScore, isEmptyQuery, matchesQuery, parseDestination, parseHostQuery, placeholders, safeColor, userAtHost } from '../sections/parts/HostsUtil';
  import { SETTINGS_PAGES } from '../sections/parts/SettingsPages';

  interface Item {
    key: string;
    group: string;
    label: string;
    detail?: string;
    icon: string;
    badge?: string;
    meta?: string;
    color?: string | null;
    score: number;
    /** host rows: Ctrl+Enter opens files beside */
    host?: boolean;
    /** → or Tab lists these */
    sub?: { title: string; icon: string; items: () => Item[] };
    run: (alt: boolean) => void;
  }

  let q = $state('');
  let sel = $state(0);
  let sub = $state<{ title: string; icon: string; items: () => Item[]; q: string } | null>(null);
  let workspaces = $state<T.Workspace[]>([]);
  let input: HTMLInputElement | undefined = $state();
  let list: HTMLDivElement | undefined = $state();

  $effect(() => {
    if (!store.paletteOpen) return;
    // on the modal stack while open: Escape here never closes a dialog underneath
    const id = pushModal();
    const prev = document.activeElement instanceof HTMLElement ? document.activeElement : null;
    q = '';
    sel = 0;
    sub = null;
    setTimeout(() => input?.focus(), 0);
    api.workspacesList().then((w) => (workspaces = w)).catch(() => {});
    return () => {
      popModal(id);
      // give focus back (a terminal, a list row) unless something else took it
      setTimeout(() => {
        const now = document.activeElement;
        if (prev?.isConnected && (!now || now === document.body)) prev.focus({ preventScroll: true });
      }, 0);
    };
  });

  function close() {
    input?.blur();
    store.paletteOpen = false;
  }

  /** Higher is better; 0 means no match. `loose` allows subsequence matches. */
  function score(text: string, query: string, loose = true): number {
    if (!query) return 1;
    const t = text.toLowerCase();
    const qq = query.toLowerCase();
    const idx = t.indexOf(qq);
    if (idx >= 0) {
      const wordStart = idx === 0 || /[\s\-_./:“”]/.test(t[idx - 1]);
      return 100 - Math.min(idx, 60) + (idx === 0 ? 50 : 0) + (wordStart ? 20 : 0);
    }
    const words = qq.split(/\s+/).filter(Boolean);
    if (words.length > 1 && words.every((w) => t.includes(w))) return 60;
    if (!loose) return 0;
    let ti = 0;
    let s = 0;
    for (const c of qq) {
      if (c === ' ') continue;
      const f = t.indexOf(c, ti);
      if (f < 0) return 0;
      s += f === ti ? 3 : 1;
      ti = f + 1;
    }
    return Math.min(s, 40);
  }

  function mark(text: string, query: string): string {
    const esc = (s: string) => s.replace(/[&<>"]/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;' })[c]!);
    if (!query) return esc(text);
    const i = text.toLowerCase().indexOf(query.toLowerCase());
    if (i < 0) return esc(text);
    return esc(text.slice(0, i)) + '<mark>' + esc(text.slice(i, i + query.length)) + '</mark>' + esc(text.slice(i + query.length));
  }

  /** `user@host:port`, `ssh://…` or a whole pasted `ssh …` command (-p, -l, -J are read;
   *  other options are skipped). A bare word is a search, not a destination. */
  function parseQuick(s: string): { user: string; address: string; port: number; jump: string[] } | null {
    const d = parseDestination(s);
    if (!d || !/^[\w.:-]+$/.test(d.host) || (d.user !== null && !/^[\w.-]+$/.test(d.user))) return null;
    const jump = /^ssh\s/.test(s.trim()) ? (/\s-J\s*(\S+)/.exec(s)?.[1] ?? '').split(',').filter(Boolean) : [];
    return { user: d.user ?? '', address: d.host, port: d.port ?? 22, jump };
  }

  /** A saved host for a jump given as `[user@]host[:port]`: by name or address. */
  function jumpHost(spec: string): T.Host | undefined {
    const d = parseDestination(spec.includes('@') || spec.includes(':') ? spec : `x@${spec}`);
    const name = d?.host ?? spec;
    return store.library.hosts.find((h) => !h.archived && (h.label === spec || h.label === name || h.address === name));
  }

  const meta = (id: string) => pretty(binding(store.settings, id));
  const isTermTab = (t: Tab | null) => !!t && (t.kind === 'terminal' || t.kind === 'local');

  // ------------------------------------------------------------ workspaces

  function workspaceActions(w: T.Workspace): Item[] {
    const a = (key: string, label: string, icon: string, run: () => void, extra: Partial<Item> = {}): Item => ({ key: `wa:${key}`, group: w.name, label, icon, score: 0, run, ...extra });
    return [
      a('open', 'Open', 'grid', () => store.openWorkspace(w)),
      a('replace', 'Replace with the open tabs', 'refresh', () => store.replaceWorkspace(w), { detail: `${store.tabs.length} open now` }),
      a('rename', 'Rename…', 'edit', () => store.renameWorkspace(w)),
      a('delete', 'Delete', 'trash', () => store.deleteWorkspace(w), { detail: 'Undo from the notice' }),
    ];
  }

  // ------------------------------------------------------------ hosts

  function hostActions(h: T.Host): Item[] {
    const connected = store.conn[h.id]?.state === 'connected';
    const a = (key: string, label: string, icon: string, run: () => void, extra: Partial<Item> = {}): Item => ({ key: `ha:${key}`, group: h.label, label, icon, score: 0, run, ...extra });
    return [
      a('connect', connected || store.tabs.some((t) => t.kind === 'terminal' && t.hostId === h.id) ? 'Go to its terminal' : 'Connect', 'term', () => store.connect(h.id)),
      a('fresh', 'New session', 'plus', () => store.connect(h.id, { fresh: true })),
      a('companion', 'Connect with files beside', 'split', () => store.connect(h.id, { companion: true })),
      a('sftp', 'Open SFTP', 'folder', () => store.openSftp(h.id)),
      a('stats', 'Server stats', 'chart', () => store.openSection('stats', { statsHost: h.id })),
      a('edit', 'Edit…', 'edit', () => store.editHost(h.id)),
      a('ssh', 'Copy SSH command', 'copy', () => copySshCommand(h)),
      a('addr', 'Copy address', 'link', () => copyAddress(h), { detail: userAtHost(store.library, h) }),
      a('tunnel', 'New tunnel through this host', 'tunnel', () => newTunnelThrough(h)),
      a('fav', h.favorite ? 'Remove from favorites' : 'Add to favorites', 'star', () => setFavorite([h], !h.favorite)),
      ...(connected ? [a('disconnect', 'Disconnect', 'logout', () => disconnect(h))] : []),
    ];
  }

  function hostItem(h: T.Host, group: string, s: number): Item {
    const env = store.envOf(h);
    const port = effectivePort(store.library, h);
    const d = store.details[h.id];
    const connected = store.conn[h.id]?.state === 'connected';
    return {
      key: `h:${h.id}`,
      group,
      label: h.label,
      detail: `${userAtHost(store.library, h)}${port !== 22 ? `:${port}` : ''}`,
      icon: 'server',
      color: hostColor(store.library, h),
      badge: env !== 'none' ? env : undefined,
      meta: connected && d?.latencyMs ? `${d.latencyMs} ms` : group === 'Recent' && h.lastUsed ? fmtAgo(h.lastUsed) : undefined,
      score: s,
      host: true,
      sub: { title: h.label, icon: 'server', items: () => hostActions(h) },
      run: (alt) => store.connect(h.id, { companion: alt }),
    };
  }

  /** Recently used hosts rank higher: up to +25 for today, fading over about 2 weeks. */
  function recency(h: T.Host): number {
    if (!h.lastUsed) return 0;
    const days = (Date.now() - h.lastUsed) / 86_400_000;
    return Math.max(0, 25 - days * 1.7);
  }

  // ------------------------------------------------------------ tabs, snippets

  function tabIcon(t: Tab): string {
    if (t.kind === 'section') return SECTIONS.find((s) => s.id === t.section)?.icon ?? 'grid';
    return { terminal: 'term', local: 'term', sftp: 'folder', editor: 'fileCode', grid: 'grid' }[t.kind] ?? 'term';
  }

  function tabDetail(t: Tab): string {
    const h = store.hostById(t.hostId);
    if (t.kind === 'terminal') return h ? `Terminal · ${userAtHost(store.library, h)}` : 'Terminal';
    if (t.kind === 'local') return 'This computer';
    if (t.kind === 'sftp') return `Files${h ? ` · ${h.label}` : ''}${t.path ? ` · ${t.path}` : ''}`;
    if (t.kind === 'editor') return `${h?.label ?? ''} · ${t.path ?? ''}`;
    if (t.kind === 'grid') return `Broadcast · ${t.members?.length ?? 0} hosts`;
    return 'Section';
  }

  function snippetActions(sn: T.Snippet): Item[] {
    const t = store.activeTab;
    const live = isLiveTerminal(t) ? t : null;
    const out: Item[] = [];
    if (live) {
      out.push({
        key: 'sa:run',
        group: sn.name,
        label: `Run in ${live.title.replace(/^● /, '')}`,
        detail: placeholders(sn.command).length ? 'Asks for each value first' : sn.command,
        icon: 'bolt',
        score: 0,
        run: () => runInTerminal(live, sn.command, { title: sn.name }),
      });
    }
    out.push(
      { key: 'sa:open', group: sn.name, label: 'Open in Snippets', detail: 'Fill in values, run on many hosts', icon: 'external', score: 0, run: () => store.openSection('snippets', { path: sn.id }) },
      {
        key: 'sa:copy',
        group: sn.name,
        label: 'Copy the command',
        icon: 'copy',
        score: 0,
        run: () => navigator.clipboard.writeText(sn.command).then(() => store.toast('success', 'Command copied'), (e) => store.error('Could not copy', e)),
      },
    );
    return out;
  }

  // ------------------------------------------------------------ the list

  const GROUP_ORDER = ['Quick connect', 'Recent', 'Favorites', 'Hosts', 'Open tabs', 'Actions', 'Settings', 'Workspaces', 'Snippets', 'Tunnels'];

  const items = $derived.by((): Item[] => {
    const query = q.trim();
    if (sub) {
      const all = sub.items();
      return query ? all.map((it) => ({ ...it, score: score(it.label, query) })).filter((it) => it.score > 0).sort((a, b) => b.score - a.score) : all;
    }

    const out: Item[] = [];
    const lib = store.library;
    const live = store.library.hosts.filter((h) => !h.archived);
    const pq = parseHostQuery(query);
    const fielded = pq.fields.some((f) => f.values.length);
    const text = pq.text.join(' ');
    const ctx = { connected: (h: T.Host) => store.conn[h.id]?.state === 'connected' };

    // hosts
    if (isEmptyQuery(pq)) {
      const recent = live.filter((h) => h.lastUsed).sort((a, b) => (b.lastUsed ?? 0) - (a.lastUsed ?? 0)).slice(0, 5);
      recent.forEach((h, i) => out.push(hostItem(h, 'Recent', 100 - i)));
      live
        .filter((h) => h.favorite && !recent.includes(h))
        .sort((a, b) => a.label.localeCompare(b.label))
        .slice(0, 5)
        .forEach((h, i) => out.push(hostItem(h, 'Favorites', 100 - i)));
      if (!recent.length && !out.length) live.slice(0, 6).forEach((h, i) => out.push(hostItem(h, 'Hosts', 100 - i)));
    } else {
      for (const h of live) {
        if (!matchesQuery(lib, h, pq, ctx)) continue;
        const s = hostScore(lib, h, pq) + recency(h) + (h.favorite ? 8 : 0) + (ctx.connected(h) ? 4 : 0);
        out.push(hostItem(h, 'Hosts', s));
      }
    }

    // field filters only make sense for hosts
    if (!fielded) {
      const quick = parseQuick(query);
      // the same server saved already: that host, not a new copy of it
      const saved = quick
        ? live.find((h) => h.address === quick.address && effectivePort(lib, h) === quick.port && (!quick.user || effectiveUser(lib, h).user === quick.user))
        : undefined;
      if (saved) {
        const dup = out.findIndex((x) => x.key === `h:${saved.id}`);
        if (dup >= 0) out.splice(dup, 1);
        out.push({ ...hostItem(saved, 'Quick connect', 1000), key: 'quick-saved' });
      } else if (quick) {
        const jumps = quick.jump.map((j) => ({ spec: j, host: jumpHost(j) }));
        const missing = jumps.filter((j) => !j.host).map((j) => j.spec);
        out.push({
          key: 'quick',
          group: 'Quick connect',
          label: `Connect to ${quick.user ? quick.user + '@' : ''}${quick.address}${quick.port !== 22 ? ':' + quick.port : ''}`,
          detail: missing.length
            ? `Saves it as a new host · jump host ${missing.join(', ')} isn't saved: add it first`
            : jumps.length
              ? `Saves it as a new host · via ${jumps.map((j) => j.host!.label).join(' → ')}`
              : 'Saves it as a new host',
          icon: 'bolt',
          score: 1000,
          run: async () => {
            if (missing.length) {
              store.toast('warning', 'Add the jump host first', `${missing.join(', ')} is not in your hosts. Save it, then paste the command again.`);
              return;
            }
            try {
              const h = await api.hostSave({ ...blankHost(store.settings), label: quick.address, address: quick.address, user: quick.user, port: quick.port, jumpChain: jumps.map((j) => j.host!.id), tags: ['quick'] });
              await store.loadAll();
              store.connect(h.id);
            } catch (e) {
              store.error('Could not create the host', e);
            }
          },
        });
      }

      // open tabs
      const tabs = store.tabs.filter((t) => t.id !== store.activeTabId);
      for (const t of tabs) {
        const title = t.title.replace(/^● /, '');
        const s = text ? Math.max(score(title, text), score(tabDetail(t), text, false) * 0.6) : 1;
        const th = store.hostById(t.hostId);
        if (s > 0) out.push({ key: `t:${t.id}`, group: 'Open tabs', label: title, detail: tabDetail(t), icon: tabIcon(t), color: th ? hostColor(lib, th) : null, score: s, run: () => store.activate(t.id) });
      }

      // actions
      const t = store.activeTab;
      const light = document.documentElement.classList.contains('light');
      const actions: Omit<Item, 'score' | 'group' | 'key'>[] = [
        { label: 'New local terminal', icon: 'term', meta: meta('newLocal'), run: () => store.openLocal() },
        { label: 'New host', icon: 'plus', meta: meta('newHost'), run: () => store.newHost() },
        { label: 'New tunnel', icon: 'tunnel', run: () => store.openSection('tunnels', { path: 'new' }) },
        { label: 'New snippet', icon: 'bolt', run: () => store.openSection('snippets', { path: 'new' }) },
        { label: 'Generate key', icon: 'key', run: () => store.openSection('keys', { path: 'generate' }) },
        { label: 'Import ~/.ssh/config', icon: 'download', detail: 'And PuTTY, FileZilla, known_hosts', run: () => store.openSection('hosts', { path: 'import' }) },
        { label: 'Reopen closed tab', icon: 'history', meta: meta('reopenTab'), run: () => store.reopenTab() },
        ...(isTermTab(t)
          ? [
              { label: t!.split ? 'Close the split terminal' : 'Split terminal', icon: 'splitH', meta: meta('splitTerminal'), run: () => store.updateTab(t!.id, { split: !t!.split }) },
              { label: 'Toggle files beside the terminal', icon: 'split', meta: meta('toggleFiles'), run: () => store.updateTab(t!.id, { companion: !t!.companion }) },
            ]
          : []),
        { label: 'Full SFTP tab in the current folder', icon: 'folder', meta: meta('openSftp'), run: () => store.openSftpHere() },
        { label: 'Broadcast to the hosts in this folder', icon: 'cast', meta: meta('broadcast'), run: () => store.broadcastHere() },
        { label: light ? 'Switch to dark theme' : 'Switch to light theme', detail: 'Toggle light/dark', icon: 'palette', run: () => store.patchSettings((s) => (s.appearance = light ? 'dark' : 'light')) },
        { label: store.settings?.sidebarCollapsed ? 'Expand the sidebar' : 'Compact sidebar', icon: 'sidebar', run: () => store.patchSettings((s) => (s.sidebarCollapsed = !s.sidebarCollapsed)) },
        ...SECTIONS.map((s) => ({ label: `Open ${s.label}`, icon: s.icon, run: () => store.openSection(s.id) })),
        { label: 'Save open tabs as a workspace…', icon: 'grid', detail: 'Workspace layout', run: () => store.saveWorkspaceAs() },
        { label: 'Lock Watermelon', icon: 'lock', meta: meta('lock'), run: () => store.lock() },
        { label: 'Keyboard shortcuts', icon: 'keyboard', meta: meta('shortcuts'), run: () => store.openSection('settings', { path: 'keyboard' }) },
      ];
      for (const a of actions) {
        const s = Math.max(score(a.label, text), a.detail ? score(a.detail, text, false) * 0.7 : 0);
        if (s > 0) out.push({ ...a, key: `a:${a.label}`, group: 'Actions', score: s });
      }

      // settings pages
      if (text) {
        for (const p of SETTINGS_PAGES) {
          const words = text.toLowerCase().split(/\s+/);
          const kw = `${p.sub} ${p.keywords}`.toLowerCase().split(/\s+/);
          const kwHit = words.every((w) => kw.some((k) => k.startsWith(w)));
          const s = Math.max(score(`Settings ${p.label}`, text), kwHit ? 55 : 0);
          if (s > 0) out.push({ key: `s:${p.id}`, group: 'Settings', label: `Settings · ${p.label}`, detail: p.sub, icon: p.icon, score: s, run: () => store.openSection('settings', { path: p.id }) });
        }
      }

      for (const w of workspaces) {
        const s = Math.max(score(w.name, text), score(`workspace ${w.name}`, text, false) * 0.8);
        const layout = (w.layout as { tabs?: unknown[] } | null)?.tabs ?? [];
        if (s > 0) {
          out.push({
            key: `w:${w.id}`,
            group: 'Workspaces',
            label: `Open workspace “${w.name}”`,
            detail: `${layout.length} tab${layout.length === 1 ? '' : 's'}`,
            icon: 'grid',
            score: s,
            sub: { title: w.name, icon: 'grid', items: () => workspaceActions(w) },
            run: () => store.openWorkspace(w),
          });
        }
      }

      if (text) {
        for (const sn of store.snippets) {
          const s = Math.max(score(sn.name, text), ...sn.tags.map((x) => score(x, text, false) * 0.6), score(sn.command, text, false) * 0.4);
          if (s <= 0) continue;
          const vars = placeholders(sn.command);
          out.push({
            key: `sn:${sn.id}`,
            group: 'Snippets',
            label: `Run “${sn.name}”`,
            detail: sn.command,
            icon: 'bolt',
            meta: vars.length ? `${vars.length} value${vars.length > 1 ? 's' : ''}` : undefined,
            score: s,
            sub: { title: sn.name, icon: 'bolt', items: () => snippetActions(sn) },
            run: () => {
              const tab = store.activeTab;
              // values are filled in on the Snippets page, which opens on this snippet
              if (isLiveTerminal(tab) && !vars.length) runInTerminal(tab, sn.command, { title: sn.name });
              else store.openSection('snippets', { path: sn.id });
            },
          });
        }
        for (const tu of store.tunnels) {
          const s = score(tu.name, text);
          if (s <= 0) continue;
          const running = store.tunnelStatus[tu.id]?.status === 'running';
          out.push({
            key: `tu:${tu.id}`,
            group: 'Tunnels',
            label: `${running ? 'Stop' : 'Start'} tunnel “${tu.name}”`,
            detail: `${tu.bindAddress}:${tu.bindPort}`,
            icon: 'tunnel',
            score: s,
            run: () => (running ? api.tunnelStop(tu.id) : api.tunnelStart(tu.id, false)).catch((e) => store.error('Tunnel', e)),
          });
        }
      }
    }

    const cap = (g: string) => (query ? 8 : g === 'Actions' ? 8 : 5);
    const seen: Record<string, number> = {};
    return out
      .sort((a, b) => GROUP_ORDER.indexOf(a.group) - GROUP_ORDER.indexOf(b.group) || b.score - a.score)
      .filter((it) => (seen[it.group] = (seen[it.group] ?? 0) + 1) <= cap(it.group));
  });

  const current = $derived(items[Math.min(sel, items.length - 1)] ?? null);
  const markQ = $derived(sub ? q.trim() : parseHostQuery(q).text.join(' '));

  // ------------------------------------------------------------ keys

  function run(i: number, alt = false) {
    // the list can shrink while open (a host goes away): the row shown as selected runs
    const it = items[Math.min(i, items.length - 1)];
    if (!it) return;
    close();
    it.run(alt);
  }

  function openSub(it: Item | null) {
    if (!it?.sub) return;
    sub = { ...it.sub, q };
    q = '';
    sel = 0;
  }

  function back() {
    if (!sub) return;
    q = sub.q;
    sub = null;
    sel = 0;
  }

  function scrollSel() {
    setTimeout(() => list?.querySelector('.it.on')?.scrollIntoView({ block: 'nearest' }), 0);
  }

  function key(e: KeyboardEvent) {
    const a = actionFor(e, store.settings);
    if (a === 'palette' || a === 'paletteAlt') {
      close();
    } else if (e.key === 'Escape') {
      if (sub) back();
      else close();
    } else if (e.key === 'ArrowDown') {
      sel = Math.min(items.length - 1, sel + 1);
    } else if (e.key === 'ArrowUp') {
      sel = Math.max(0, sel - 1);
    } else if (e.key === 'PageDown') {
      sel = Math.min(items.length - 1, sel + 8);
    } else if (e.key === 'PageUp') {
      sel = Math.max(0, sel - 8);
    } else if (e.key === 'Enter') {
      run(sel, e.ctrlKey || e.metaKey);
    } else if (e.key === 'Tab') {
      if (e.shiftKey) back();
      else openSub(current);
    } else if (e.key === 'ArrowRight' && !sub && current?.sub && input && input.selectionStart === input.value.length) {
      openSub(current);
    } else if (e.key === 'ArrowLeft' && sub && input && input.selectionStart === 0 && input.selectionEnd === 0) {
      back();
    } else if (e.key === 'Backspace' && sub && !q) {
      back();
    } else {
      return;
    }
    e.preventDefault();
    e.stopPropagation();
    scrollSel();
  }
</script>

{#if store.paletteOpen}
  <div class="pov" role="presentation" out:fadeOut onmousedown={(e) => { if (e.target === e.currentTarget) close(); }}>
    <div class="pal" role="dialog" aria-modal="true" aria-label="Command palette" out:liftOut onkeydown={key} tabindex="-1">
      <div class="pin">
        {#if sub}
          <button class="crumb" onmousedown={(e) => e.preventDefault()} onclick={back} title="Back (Esc)"><Icon name="chevl" size={13} /><Icon name={sub.icon} size={13} /><span class="ellipsis">{sub.title}</span></button>
        {:else}
          <Icon name="search" size={18} />
        {/if}
        <input
          bind:this={input}
          bind:value={q}
          oninput={() => (sel = 0)}
          placeholder={sub ? 'Filter actions' : 'Hosts, tabs, actions, settings · tag:web env:prod · user@host'}
          spellcheck="false"
          aria-label="Search"
          aria-controls="pal-res"
          aria-activedescendant={current ? `pal-${items.indexOf(current)}` : undefined}
        />
        <span class="kbd">Esc</span>
      </div>
      <div class="res" id="pal-res" role="listbox" bind:this={list}>
        {#each items as it, i (it.key)}
          {#if i === 0 || items[i - 1].group !== it.group}<h6 role="presentation">{sub ? 'Actions' : it.group}</h6>{/if}
          <!-- options never take focus: the search field keeps it and drives them (aria-activedescendant) -->
          <!-- svelte-ignore a11y_click_events_have_key_events -->
          <div
            id="pal-{i}"
            class="it"
            class:on={i === sel}
            role="option"
            aria-selected={i === sel}
            tabindex="-1"
            onmouseenter={() => (sel = i)}
            onmousedown={(e) => e.preventDefault()}
            onclick={(e) => run(i, e.ctrlKey || e.metaKey)}
          >
            <span class="ico" style={safeColor(it.color) ? `--hc:${safeColor(it.color)}` : ''} class:hc={!!safeColor(it.color)}><Icon name={it.icon} size={15} /></span>
            <span class="lbl ellipsis">{@html mark(it.label, markQ)}</span>
            {#if it.badge}<span class="badge {it.badge}">{it.badge === 'production' ? 'prod' : it.badge}</span>{/if}
            {#if it.detail}<span class="det ellipsis mono">{it.detail}</span>{/if}
            <span class="meta">
              {#if it.meta}{it.meta}{/if}
              {#if it.sub}
                <button class="more" tabindex="-1" title="More actions (→)" aria-label="More actions for {it.label}" onmousedown={(e) => e.preventDefault()} onclick={(e) => { e.stopPropagation(); openSub(it); }}><Icon name="chev" size={13} /></button>
              {:else if i === sel}<span class="kbd">↵</span>{/if}
            </span>
          </div>
        {:else}
          <div class="none">Nothing matches “{q}”.</div>
        {/each}
      </div>
      <div class="pft">
        <span><span class="kbd">↑↓</span>Navigate</span>
        <span><span class="kbd">↵</span>{current?.host ? 'Connect' : 'Open'}</span>
        {#if current?.host}<span><span class="kbd">{pretty('Ctrl+↵')}</span>With files beside</span>{/if}
        {#if !sub && current?.sub}<span><span class="kbd">→</span>More actions</span>{/if}
        {#if sub}<span><span class="kbd">←</span>Back</span>{/if}
      </div>
    </div>
  </div>
{/if}

<style>
  .pov { position: fixed; inset: 0; z-index: 120; background: var(--scrim); animation: wm-fade var(--t-base) var(--ease-out); }
  /* centered with margins, so transform is free for the entrance */
  .pal { position: absolute; left: 0; right: 0; top: 70px; margin: 0 auto; width: min(660px, 92vw); background: var(--card); border: 1px solid var(--line); border-radius: 14px; box-shadow: var(--elev-3), var(--edge); overflow: hidden; transform-origin: 50% 0; animation: wm-drop var(--t-slow) var(--ease-out); outline: none; }
  .pin { display: flex; align-items: center; gap: 12px; padding: 14px 18px; border-bottom: 1px solid var(--line); color: var(--muted); }
  .pin input { flex: 1; min-width: 0; background: none; border: none; outline: none; font-size: 16px; color: var(--fg); }
  .crumb { display: inline-flex; align-items: center; gap: 5px; max-width: 220px; padding: 3px 9px 3px 5px; border-radius: 999px; background: var(--soft); color: var(--accent); border: none; font-size: 12.5px; font-weight: 600; cursor: pointer; flex: none; animation: wm-rise var(--t-base) var(--ease-out); }
  .res { max-height: min(460px, 60vh); overflow: auto; padding: 4px 8px 8px; }
  h6 { font-size: 10.5px; letter-spacing: 0.08em; text-transform: uppercase; color: var(--muted); padding: 10px 10px 4px; font-weight: 650; }
  .it { display: flex; align-items: center; gap: 12px; width: 100%; padding: 7px 10px; border-radius: 8px; cursor: pointer; text-align: left; color: var(--fg); font-size: 13.5px; outline: none; }
  .it.on { background: var(--soft); }
  .ico { width: 28px; height: 28px; border-radius: 8px; display: grid; place-items: center; background: var(--inp); color: var(--muted); flex: none; transition: background-color var(--t-fast) var(--ease-out), color var(--t-fast); }
  .ico.hc { box-shadow: inset 3px 0 0 var(--hc); }
  .it.on .ico { background: var(--accent); color: var(--accent-fg); }
  .lbl :global(mark) { background: none; color: var(--accent); font-weight: 750; }
  .det { color: var(--muted); font-size: 11.5px; max-width: 260px; }
  .meta { margin-left: auto; color: var(--muted); font-size: 12px; display: flex; gap: 8px; align-items: center; flex: none; }
  .more { display: grid; place-items: center; width: 22px; height: 22px; border-radius: 6px; border: none; background: none; color: var(--muted); cursor: pointer; opacity: 0.5; transition: opacity var(--t-fast), background-color var(--t-fast); }
  .it.on .more { opacity: 1; }
  .more:hover { background: color-mix(in srgb, var(--fg) 8%, transparent); color: var(--fg); }
  .none { padding: 26px; text-align: center; color: var(--muted); }
  .pft { display: flex; gap: 18px; padding: 9px 18px; border-top: 1px solid var(--line); color: var(--muted); font-size: 11.5px; }
  .pft span { display: flex; gap: 6px; align-items: center; }
</style>
