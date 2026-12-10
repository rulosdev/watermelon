<script lang="ts">
  // Command palette: hosts (field search, recent first), open tabs, actions, settings pages,
  // workspaces, snippets and tunnels. → or Tab on a host or snippet shows its own actions.
  import Icon from './Icon.svelte';
  import { api } from '../lib/api';
  import { store, SECTIONS, blankHost, fmtAgo, tabTitle, type Tab } from '../lib/state.svelte';
  import { t, type Params } from '../lib/i18n.svelte';
  import enApp from '../locales/en/app.json';
  import enCommon from '../locales/en/common.json';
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
    /** the label in English, searched too */
    en?: string;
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

  /** A message in English (`app.*` or `common.*`), whatever language the UI is in: the
   *  palette searches it too, so English words keep finding things. */
  function english(key: string, params: Params = {}): string {
    let node: unknown = { app: enApp, common: enCommon };
    for (const part of key.split('.')) node = (node as Record<string, unknown> | undefined)?.[part];
    if (typeof node !== 'string') return '';
    return node.replace(/\{(\w+)\}/g, (all, name: string) => String(params[name] ?? all));
  }

  /** A label in the UI language, with its English for search. */
  type Text = { label: string; en?: string };
  const L = (key: string, params?: Params): Text => ({ label: t(key, params), en: english(key, params) });

  /** Higher of the label's and its English's score. */
  const scoreText = (it: Text, query: string) => Math.max(score(it.label, query), it.en && it.en !== it.label ? score(it.en, query) : 0);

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
    const a = (key: string, text: Text, icon: string, run: () => void, extra: Partial<Item> = {}): Item => ({ key: `wa:${key}`, group: w.name, ...text, icon, score: 0, run, ...extra });
    return [
      a('open', L('common.actions.open'), 'grid', () => store.openWorkspace(w)),
      a('replace', L('app.palette.workspace.replace'), 'refresh', () => store.replaceWorkspace(w), { detail: t('app.palette.workspace.openNow', { count: store.tabs.length }) }),
      a('rename', L('app.palette.workspace.rename'), 'edit', () => store.renameWorkspace(w)),
      a('delete', L('common.actions.delete'), 'trash', () => store.deleteWorkspace(w), { detail: t('app.palette.workspace.undoHint') }),
    ];
  }

  // ------------------------------------------------------------ hosts

  function hostActions(h: T.Host): Item[] {
    const connected = store.conn[h.id]?.state === 'connected';
    const a = (key: string, text: Text, icon: string, run: () => void, extra: Partial<Item> = {}): Item => ({ key: `ha:${key}`, group: h.label, ...text, icon, score: 0, run, ...extra });
    return [
      a('connect', connected || store.tabs.some((x) => x.kind === 'terminal' && x.hostId === h.id) ? L('app.palette.host.goToTerminal') : L('common.actions.connect'), 'term', () => store.connect(h.id)),
      a('fresh', L('app.newSession'), 'plus', () => store.connect(h.id, { fresh: true })),
      a('companion', L('app.palette.host.withFiles'), 'split', () => store.connect(h.id, { companion: true })),
      a('sftp', L('app.openSftp'), 'folder', () => store.openSftp(h.id)),
      a('stats', L('app.sections.stats'), 'chart', () => store.openSection('stats', { statsHost: h.id })),
      a('edit', L('app.palette.host.edit'), 'edit', () => store.editHost(h.id)),
      a('ssh', L('app.palette.host.copySsh'), 'copy', () => copySshCommand(h)),
      a('addr', L('app.palette.host.copyAddress'), 'link', () => copyAddress(h), { detail: userAtHost(store.library, h) }),
      a('tunnel', L('app.palette.host.newTunnel'), 'tunnel', () => newTunnelThrough(h)),
      a('fav', h.favorite ? L('app.palette.host.unfavorite') : L('app.palette.host.favorite'), 'star', () => setFavorite([h], !h.favorite)),
      ...(connected ? [a('disconnect', L('common.actions.disconnect'), 'logout', () => disconnect(h))] : []),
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
      meta: connected && d?.latencyMs ? `${d.latencyMs} ms` : group === 'recent' && h.lastUsed ? fmtAgo(h.lastUsed) : undefined,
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

  function tabDetail(tab: Tab): string {
    const h = store.hostById(tab.hostId);
    if (tab.kind === 'terminal') return h ? t('app.palette.tabDetail.terminalOn', { target: userAtHost(store.library, h) }) : t('app.palette.tabDetail.terminal');
    if (tab.kind === 'local') return t('app.thisComputer');
    if (tab.kind === 'sftp') return `${t('app.palette.tabDetail.files')}${h ? ` · ${h.label}` : ''}${tab.path ? ` · ${tab.path}` : ''}`;
    if (tab.kind === 'editor') return `${h?.label ?? ''} · ${tab.path ?? ''}`;
    if (tab.kind === 'grid') return t('app.palette.tabDetail.broadcast', { count: tab.members?.length ?? 0 });
    return t('app.palette.tabDetail.section');
  }

  function snippetActions(sn: T.Snippet): Item[] {
    const cur = store.activeTab;
    const live = isLiveTerminal(cur) ? cur : null;
    const out: Item[] = [];
    if (live) {
      out.push({
        key: 'sa:run',
        group: sn.name,
        ...L('app.palette.snippet.runIn', { tab: tabTitle(live).replace(/^● /, '') }),
        detail: placeholders(sn.command).length ? t('app.palette.snippet.asksValues') : sn.command,
        icon: 'bolt',
        score: 0,
        run: () => runInTerminal(live, sn.command, { title: sn.name }),
      });
    }
    out.push(
      { key: 'sa:open', group: sn.name, ...L('app.palette.snippet.openIn'), detail: t('app.palette.snippet.openDetail'), icon: 'external', score: 0, run: () => store.openSection('snippets', { path: sn.id }) },
      {
        key: 'sa:copy',
        group: sn.name,
        ...L('app.palette.snippet.copy'),
        icon: 'copy',
        score: 0,
        run: () => navigator.clipboard.writeText(sn.command).then(() => store.toast('success', t('app.palette.snippet.copied')), (e) => store.error(t('app.palette.snippet.copyFailed'), e)),
      },
    );
    return out;
  }

  // ------------------------------------------------------------ the list

  // group ids, in the order shown; named in the UI language by groupLabel
  const GROUP_ORDER = ['quick', 'recent', 'favorites', 'hosts', 'tabs', 'actions', 'settings', 'workspaces', 'snippets', 'tunnels'];
  const groupLabel = (g: string) => t(`app.palette.groups.${g}`);

  const items = $derived.by((): Item[] => {
    const query = q.trim();
    if (sub) {
      const all = sub.items();
      return query ? all.map((it) => ({ ...it, score: scoreText(it, query) })).filter((it) => it.score > 0).sort((a, b) => b.score - a.score) : all;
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
      recent.forEach((h, i) => out.push(hostItem(h, 'recent', 100 - i)));
      live
        .filter((h) => h.favorite && !recent.includes(h))
        .sort((a, b) => a.label.localeCompare(b.label))
        .slice(0, 5)
        .forEach((h, i) => out.push(hostItem(h, 'favorites', 100 - i)));
      if (!recent.length && !out.length) live.slice(0, 6).forEach((h, i) => out.push(hostItem(h, 'hosts', 100 - i)));
    } else {
      for (const h of live) {
        if (!matchesQuery(lib, h, pq, ctx)) continue;
        const s = hostScore(lib, h, pq) + recency(h) + (h.favorite ? 8 : 0) + (ctx.connected(h) ? 4 : 0);
        out.push(hostItem(h, 'hosts', s));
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
        out.push({ ...hostItem(saved, 'quick', 1000), key: 'quick-saved' });
      } else if (quick) {
        const jumps = quick.jump.map((j) => ({ spec: j, host: jumpHost(j) }));
        const missing = jumps.filter((j) => !j.host).map((j) => j.spec);
        out.push({
          key: 'quick',
          group: 'quick',
          ...L('app.palette.quick.connectTo', { target: `${quick.user ? quick.user + '@' : ''}${quick.address}${quick.port !== 22 ? ':' + quick.port : ''}` }),
          detail: missing.length
            ? t('app.palette.quick.jumpMissing', { count: missing.length, hosts: missing.join(', ') })
            : jumps.length
              ? t('app.palette.quick.savesVia', { chain: jumps.map((j) => j.host!.label).join(' → ') })
              : t('app.palette.quick.saves'),
          icon: 'bolt',
          score: 1000,
          run: async () => {
            if (missing.length) {
              store.toast('warning', t('app.palette.quick.addJumpFirst'), t('app.palette.quick.addJumpFirstBody', { count: missing.length, hosts: missing.join(', ') }));
              return;
            }
            try {
              const h = await api.hostSave({ ...blankHost(store.settings), label: quick.address, address: quick.address, user: quick.user, port: quick.port, jumpChain: jumps.map((j) => j.host!.id), tags: ['quick'] });
              await store.loadAll();
              store.connect(h.id);
            } catch (e) {
              store.error(t('app.palette.quick.createFailed'), e);
            }
          },
        });
      }

      // open tabs
      const tabs = store.tabs.filter((x) => x.id !== store.activeTabId);
      for (const tab of tabs) {
        const title = tabTitle(tab).replace(/^● /, '');
        const s = text ? Math.max(score(title, text), score(tabDetail(tab), text, false) * 0.6) : 1;
        const th = store.hostById(tab.hostId);
        if (s > 0) out.push({ key: `t:${tab.id}`, group: 'tabs', label: title, detail: tabDetail(tab), icon: tabIcon(tab), color: th ? hostColor(lib, th) : null, score: s, run: () => store.activate(tab.id) });
      }

      // actions
      const at = store.activeTab;
      const light = document.documentElement.classList.contains('light');
      const actions: Omit<Item, 'score' | 'group' | 'key'>[] = [
        { ...L('app.newLocal'), icon: 'term', meta: meta('newLocal'), run: () => store.openLocal() },
        { ...L('app.newHost'), icon: 'plus', meta: meta('newHost'), run: () => store.newHost() },
        { ...L('app.palette.actions.newTunnel'), icon: 'tunnel', run: () => store.openSection('tunnels', { path: 'new' }) },
        { ...L('app.palette.actions.newSnippet'), icon: 'bolt', run: () => store.openSection('snippets', { path: 'new' }) },
        { ...L('app.palette.actions.generateKey'), icon: 'key', run: () => store.openSection('keys', { path: 'generate' }) },
        { ...L('app.palette.actions.importConfig'), icon: 'download', detail: t('app.palette.actions.importDetail'), run: () => store.openSection('hosts', { path: 'import' }) },
        { ...L('app.reopenTab'), icon: 'history', meta: meta('reopenTab'), run: () => store.reopenTab() },
        ...(isTermTab(at)
          ? [
              { ...(at!.split ? L('app.palette.actions.closeSplit') : L('app.palette.actions.split')), icon: 'splitH', meta: meta('splitTerminal'), run: () => store.updateTab(at!.id, { split: !at!.split }) },
              { ...L('app.palette.actions.toggleFiles'), icon: 'split', meta: meta('toggleFiles'), run: () => store.updateTab(at!.id, { companion: !at!.companion }) },
            ]
          : []),
        { ...L('app.palette.actions.sftpHere'), icon: 'folder', meta: meta('openSftp'), run: () => store.openSftpHere() },
        { ...L('app.palette.actions.broadcastHere'), icon: 'cast', meta: meta('broadcast'), run: () => store.broadcastHere() },
        { ...(light ? L('app.palette.actions.darkTheme') : L('app.palette.actions.lightTheme')), detail: t('app.palette.actions.themeDetail'), icon: 'palette', run: () => store.patchSettings((s) => (s.appearance = light ? 'dark' : 'light')) },
        { ...(store.settings?.sidebarCollapsed ? L('app.expandSidebar') : L('app.compactSidebar')), icon: 'sidebar', run: () => store.patchSettings((s) => (s.sidebarCollapsed = !s.sidebarCollapsed)) },
        ...SECTIONS.map((s) => ({
          label: t('app.palette.actions.openSection', { section: s.label }),
          en: english('app.palette.actions.openSection', { section: english(`app.sections.${s.id}`) }),
          icon: s.icon,
          run: () => store.openSection(s.id),
        })),
        { ...L('app.saveWorkspace'), icon: 'grid', detail: t('app.palette.actions.workspaceDetail'), run: () => store.saveWorkspaceAs() },
        { ...L('app.lockApp'), icon: 'lock', meta: meta('lock'), run: () => store.lock() },
        { ...L('app.palette.actions.shortcuts'), icon: 'keyboard', meta: meta('shortcuts'), run: () => store.openSection('settings', { path: 'keyboard' }) },
      ];
      for (const a of actions) {
        const s = Math.max(scoreText(a, text), a.detail ? score(a.detail, text, false) * 0.7 : 0);
        if (s > 0) out.push({ ...a, key: `a:${a.label}`, group: 'actions', score: s });
      }

      // settings pages
      if (text) {
        for (const p of SETTINGS_PAGES) {
          const words = text.toLowerCase().split(/\s+/);
          const kw = `${p.sub} ${p.keywords}`.toLowerCase().split(/\s+/);
          const kwHit = words.every((w) => kw.some((k) => k.startsWith(w)));
          const s = Math.max(score(`${groupLabel('settings')} ${p.label}`, text), score(`${english('app.palette.groups.settings')} ${p.label}`, text), kwHit ? 55 : 0);
          if (s > 0) out.push({ key: `s:${p.id}`, group: 'settings', label: t('app.palette.settingsPage', { page: p.label }), detail: p.sub, icon: p.icon, score: s, run: () => store.openSection('settings', { path: p.id }) });
        }
      }

      for (const w of workspaces) {
        const s = Math.max(score(w.name, text), score(`${english('app.palette.workspaceWord')} ${w.name}`, text, false) * 0.8, score(`${t('app.palette.workspaceWord')} ${w.name}`, text, false) * 0.8);
        const layout = (w.layout as { tabs?: unknown[] } | null)?.tabs ?? [];
        if (s > 0) {
          out.push({
            key: `w:${w.id}`,
            group: 'workspaces',
            label: t('app.palette.openWorkspace', { name: w.name }),
            detail: t('common.count.tabs', { count: layout.length }),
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
            group: 'snippets',
            label: t('app.palette.runSnippet', { name: sn.name }),
            detail: sn.command,
            icon: 'bolt',
            meta: vars.length ? t('app.palette.values', { count: vars.length }) : undefined,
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
            group: 'tunnels',
            label: t(running ? 'app.palette.stopTunnel' : 'app.palette.startTunnel', { name: tu.name }),
            detail: `${tu.bindAddress}:${tu.bindPort}`,
            icon: 'tunnel',
            score: s,
            run: () => (running ? api.tunnelStop(tu.id) : api.tunnelStart(tu.id, false)).catch((e) => store.error(t('app.palette.tunnelFailed'), e)),
          });
        }
      }
    }

    const cap = (g: string) => (query ? 8 : g === 'actions' ? 8 : 5);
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
    <div class="pal" role="dialog" aria-modal="true" aria-label={t('app.palette.aria')} out:liftOut onkeydown={key} tabindex="-1">
      <div class="pin">
        {#if sub}
          <button class="crumb" onmousedown={(e) => e.preventDefault()} onclick={back} title={t('app.withShortcut', { label: t('common.actions.back'), key: 'Esc' })}><Icon name="chevl" size={13} /><Icon name={sub.icon} size={13} /><span class="ellipsis">{sub.title}</span></button>
        {:else}
          <Icon name="search" size={18} />
        {/if}
        <input
          bind:this={input}
          bind:value={q}
          oninput={() => (sel = 0)}
          placeholder={sub ? t('app.palette.filterActions') : t('app.palette.placeholder')}
          spellcheck="false"
          aria-label={t('common.actions.search')}
          aria-controls="pal-res"
          aria-activedescendant={current ? `pal-${items.indexOf(current)}` : undefined}
        />
        <span class="kbd">Esc</span>
      </div>
      <div class="res" id="pal-res" role="listbox" bind:this={list}>
        {#each items as it, i (it.key)}
          {#if i === 0 || items[i - 1].group !== it.group}<h6 role="presentation">{sub ? groupLabel('actions') : groupLabel(it.group)}</h6>{/if}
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
                <button class="more" tabindex="-1" title={t('app.withShortcut', { label: t('app.moreActions'), key: '→' })} aria-label={t('app.palette.moreFor', { name: it.label })} onmousedown={(e) => e.preventDefault()} onclick={(e) => { e.stopPropagation(); openSub(it); }}><Icon name="chev" size={13} /></button>
              {:else if i === sel}<span class="kbd">↵</span>{/if}
            </span>
          </div>
        {:else}
          <div class="none">{t('app.palette.nothing', { query: q })}</div>
        {/each}
      </div>
      <div class="pft">
        <span><span class="kbd">↑↓</span>{t('app.palette.navigate')}</span>
        <span><span class="kbd">↵</span>{current?.host ? t('common.actions.connect') : t('common.actions.open')}</span>
        {#if current?.host}<span><span class="kbd">{pretty('Ctrl+↵')}</span>{t('app.palette.withFiles')}</span>{/if}
        {#if !sub && current?.sub}<span><span class="kbd">→</span>{t('app.moreActions')}</span>{/if}
        {#if sub}<span><span class="kbd">←</span>{t('common.actions.back')}</span>{/if}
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
