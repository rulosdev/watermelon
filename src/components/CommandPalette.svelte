<script lang="ts">
  import Icon from './Icon.svelte';
  import { api } from '../lib/api';
  import { store, SECTIONS, blankHost } from '../lib/state.svelte';
  import { binding, pretty } from '../lib/keys';
  import { fadeOut, liftOut } from '../lib/motion';

  interface Item {
    group: string;
    label: string;
    detail?: string;
    icon: string;
    badge?: string;
    meta?: string;
    score: number;
    run: (alt: boolean) => void;
  }

  let q = $state('');
  let sel = $state(0);
  let workspaces = $state<import('../lib/types').Workspace[]>([]);
  let input: HTMLInputElement | undefined = $state();
  let list: HTMLDivElement | undefined = $state();

  $effect(() => {
    if (store.paletteOpen) {
      q = '';
      sel = 0;
      setTimeout(() => input?.focus(), 0);
      api.workspacesList().then((w) => (workspaces = w)).catch(() => {});
    }
  });

  // subsequence fuzzy match; higher is better
  function score(text: string, query: string): number {
    if (!query) return 1;
    const t = text.toLowerCase();
    const qq = query.toLowerCase();
    const idx = t.indexOf(qq);
    if (idx >= 0) return 100 - idx + (idx === 0 ? 50 : 0);
    let ti = 0;
    let s = 0;
    for (const c of qq) {
      const f = t.indexOf(c, ti);
      if (f < 0) return 0;
      s += f === ti ? 3 : 1;
      ti = f + 1;
    }
    return s;
  }

  function mark(text: string, query: string): string {
    const esc = (s: string) => s.replace(/[&<>"]/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;' })[c]!);
    if (!query) return esc(text);
    const i = text.toLowerCase().indexOf(query.toLowerCase());
    if (i < 0) return esc(text);
    return esc(text.slice(0, i)) + '<mark>' + esc(text.slice(i, i + query.length)) + '</mark>' + esc(text.slice(i + query.length));
  }

  function parseQuick(s: string): { user: string; address: string; port: number } | null {
    const t = s.trim().replace(/^ssh\s+/, '');
    const m = /^(?:(?:-p\s*(\d+)\s+)?)?(?:([\w.-]+)@)?([\w.-]+|\[[0-9a-fA-F:]+\])(?::(\d+))?(?:\s+-p\s*(\d+))?$/.exec(t);
    if (!m || !m[3] || !/[.:]|localhost/.test(m[3])) return null;
    return { user: m[2] ?? '', address: m[3].replace(/^\[|\]$/g, ''), port: Number(m[1] ?? m[4] ?? m[5] ?? 22) };
  }

  const items = $derived.by(() => {
    const out: Item[] = [];
    const query = q.trim();
    for (const h of store.library.hosts.filter((h) => !h.archived)) {
      const s = Math.max(score(h.label, query), score(h.address, query) * 0.8, ...h.tags.map((t) => score(t, query) * 0.6));
      if (s > 0) {
        const env = store.envOf(h);
        out.push({
          group: 'Hosts',
          label: h.label,
          detail: `${h.user ? h.user + '@' : ''}${h.address}`,
          icon: 'server',
          badge: env !== 'none' ? env : undefined,
          meta: store.details[h.id]?.latencyMs ? `${store.details[h.id].latencyMs} ms` : undefined,
          score: s + (h.favorite ? 5 : 0) + (h.lastUsed ? 2 : 0),
          run: (alt) => store.connect(h.id, { companion: alt }),
        });
      }
    }
    const quick = parseQuick(query);
    if (quick && !store.library.hosts.some((h) => h.address === quick.address && (h.user === quick.user || !quick.user))) {
      out.push({
        group: 'Quick connect',
        label: `Connect to ${quick.user ? quick.user + '@' : ''}${quick.address}${quick.port !== 22 ? ':' + quick.port : ''}`,
        detail: 'Saves it as a new host',
        icon: 'bolt',
        score: 1000,
        run: async () => {
          try {
            const h = await api.hostSave({ ...blankHost(store.settings), label: quick.address, address: quick.address, user: quick.user, port: quick.port, tags: ['quick'] });
            await store.loadAll();
            store.connect(h.id);
          } catch (e) {
            store.error('Could not create the host', e);
          }
        },
      });
    }
    const actions: Omit<Item, 'score' | 'group'>[] = [
      { label: 'New local terminal', icon: 'term', meta: pretty(binding(store.settings, 'newLocal')), run: () => store.openLocal() },
      { label: 'New host', icon: 'plus', meta: pretty(binding(store.settings, 'newHost')), run: () => store.newHost() },
      ...SECTIONS.map((s) => ({ label: `Open ${s.label}`, icon: s.icon, run: () => store.openSection(s.id) })),
      { label: 'Toggle files beside the terminal', icon: 'split', meta: pretty(binding(store.settings, 'toggleFiles')), run: () => { const t = store.activeTab; if (t && (t.kind === 'terminal' || t.kind === 'local')) t.companion = !t.companion; } },
      { label: 'Full SFTP tab in the current folder', icon: 'folder', meta: pretty(binding(store.settings, 'openSftp')), run: () => store.openSftpHere() },
      { label: 'Broadcast to the hosts in this folder', icon: 'cast', meta: pretty(binding(store.settings, 'broadcast')), run: () => store.broadcastHere() },
      { label: 'Save open tabs as a workspace…', icon: 'grid', run: async () => { const name = await store.ask({ title: 'Save the open tabs as a workspace', input: 'My workspace', confirm: 'Save' }); if (name?.trim()) store.saveWorkspace(name.trim()); } },
      { label: 'Lock Watermelon', icon: 'lock', meta: pretty(binding(store.settings, 'lock')), run: () => store.lock() },
      { label: 'Keyboard shortcuts', icon: 'keyboard', run: () => store.openSection('settings', { path: 'keyboard' }) },
    ];
    for (const a of actions) {
      const s = score(a.label, query);
      if (s > 0) out.push({ ...a, group: 'Actions', score: s });
    }
    for (const w of workspaces) {
      const s = score(w.name, query);
      const layout = (w.layout as { tabs?: unknown[] } | null)?.tabs ?? [];
      if (s > 0)
        out.push({
          group: 'Workspaces',
          label: `Open workspace “${w.name}”`,
          detail: `${layout.length} tabs`,
          icon: 'grid',
          score: s,
          run: () => store.openLayout(layout as never[]),
        });
    }
    for (const sn of store.snippets) {
      const s = Math.max(score(sn.name, query), ...sn.tags.map((t) => score(t, query) * 0.6));
      if (s > 0 && query)
        out.push({
          group: 'Snippets',
          label: `Run “${sn.name}”`,
          detail: sn.command,
          icon: 'bolt',
          score: s,
          run: () => {
            const t = store.activeTab;
            if (t?.sessionId && !sn.command.includes('{{')) store.termInsert[t.sessionId]?.(sn.command + '\r');
            else store.openSection('snippets', { path: sn.id });
          },
        });
    }
    for (const t of store.tunnels) {
      const s = score(t.name, query);
      if (s > 0 && query) {
        const running = store.tunnelStatus[t.id]?.status === 'running';
        out.push({
          group: 'Tunnels',
          label: `${running ? 'Stop' : 'Start'} tunnel “${t.name}”`,
          detail: `${t.bindAddress}:${t.bindPort}`,
          icon: 'tunnel',
          score: s,
          run: () => (running ? api.tunnelStop(t.id) : api.tunnelStart(t.id, false)).catch((e) => store.error('Tunnel', e)),
        });
      }
    }
    const order = ['Quick connect', 'Hosts', 'Workspaces', 'Actions', 'Snippets', 'Tunnels'];
    return out
      .sort((a, b) => order.indexOf(a.group) - order.indexOf(b.group) || b.score - a.score)
      .filter((it, i, arr) => arr.slice(0, i).filter((x) => x.group === it.group).length < (query ? 8 : it.group === 'Hosts' ? 6 : 8));
  });

  function run(i: number, alt = false) {
    const it = items[i];
    if (!it) return;
    store.paletteOpen = false;
    it.run(alt);
  }

  function key(e: KeyboardEvent) {
    if (e.key === 'Escape') store.paletteOpen = false;
    else if (e.key === 'ArrowDown') {
      sel = Math.min(items.length - 1, sel + 1);
      e.preventDefault();
    } else if (e.key === 'ArrowUp') {
      sel = Math.max(0, sel - 1);
      e.preventDefault();
    } else if (e.key === 'Enter') {
      run(sel, e.ctrlKey || e.metaKey);
      e.preventDefault();
    }
    setTimeout(() => list?.querySelector('.it.on')?.scrollIntoView({ block: 'nearest' }), 0);
  }
</script>

{#if store.paletteOpen}
  <div class="pov" role="presentation" out:fadeOut onmousedown={(e) => { if (e.target === e.currentTarget) store.paletteOpen = false; }}>
    <div class="pal" role="dialog" aria-label="Command palette" out:liftOut>
      <div class="pin">
        <Icon name="search" size={18} />
        <input bind:this={input} bind:value={q} oninput={() => (sel = 0)} onkeydown={key} placeholder="Search hosts and actions, or type user@host" spellcheck="false" />
        <span class="kbd">Esc</span>
      </div>
      <div class="res" bind:this={list}>
        {#each items as it, i}
          {#if i === 0 || items[i - 1].group !== it.group}<h6>{it.group}</h6>{/if}
          <button class="it" class:on={i === sel} onmouseenter={() => (sel = i)} onclick={(e) => run(i, e.ctrlKey)}>
            <span class="ico"><Icon name={it.icon} size={15} /></span>
            <span class="lbl ellipsis">{@html mark(it.label, q.trim())}</span>
            {#if it.badge}<span class="badge {it.badge}">{it.badge === 'production' ? 'prod' : it.badge}</span>{/if}
            {#if it.detail}<span class="det ellipsis mono">{it.detail}</span>{/if}
            <span class="meta">{#if it.meta}{it.meta}{/if}{#if i === sel}<span class="kbd">↵</span>{/if}</span>
          </button>
        {:else}
          <div class="none">Nothing matches “{q}”.</div>
        {/each}
      </div>
      <div class="pft"><span><span class="kbd">↑↓</span>Navigate</span><span><span class="kbd">↵</span>Open</span><span><span class="kbd">Ctrl ↵</span>With files beside</span></div>
    </div>
  </div>
{/if}

<style>
  .pov { position: fixed; inset: 0; z-index: 120; background: var(--scrim); animation: wm-fade var(--t-base) var(--ease-out); }
  /* centered with margins, so transform is free for the entrance */
  .pal { position: absolute; left: 0; right: 0; top: 70px; margin: 0 auto; width: min(640px, 92vw); background: var(--card); border: 1px solid var(--line); border-radius: 14px; box-shadow: var(--elev-3), var(--edge); overflow: hidden; transform-origin: 50% 0; animation: wm-drop var(--t-slow) var(--ease-out); }
  .pin { display: flex; align-items: center; gap: 12px; padding: 14px 18px; border-bottom: 1px solid var(--line); color: var(--muted); }
  .pin input { flex: 1; background: none; border: none; outline: none; font-size: 16px; color: var(--fg); }
  .res { max-height: min(460px, 60vh); overflow: auto; padding: 4px 8px 8px; }
  h6 { font-size: 10.5px; letter-spacing: 0.08em; text-transform: uppercase; color: var(--muted); padding: 10px 10px 4px; font-weight: 650; }
  .it { display: flex; align-items: center; gap: 12px; width: 100%; padding: 7px 10px; border-radius: 8px; background: none; border: none; cursor: pointer; text-align: left; color: var(--fg); font-size: 13.5px; }
  .it.on { background: var(--soft); }
  .ico { width: 28px; height: 28px; border-radius: 8px; display: grid; place-items: center; background: var(--inp); color: var(--muted); flex: none; }
  .it.on .ico { background: var(--accent); color: var(--accent-fg); }
  .lbl :global(mark) { background: none; color: var(--accent); font-weight: 750; }
  .det { color: var(--muted); font-size: 11.5px; max-width: 240px; }
  .meta { margin-left: auto; color: var(--muted); font-size: 12px; display: flex; gap: 8px; align-items: center; flex: none; }
  .none { padding: 26px; text-align: center; color: var(--muted); }
  .pft { display: flex; gap: 18px; padding: 9px 18px; border-top: 1px solid var(--line); color: var(--muted); font-size: 11.5px; }
  .pft span { display: flex; gap: 6px; align-items: center; }
</style>
