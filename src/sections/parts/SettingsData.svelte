<script lang="ts">
  // Export/import hosts, encrypted backups, and where the data lives.
  import Icon from '../../components/Icon.svelte';
  import { api, copyText, pickFile, revealPath } from '../../lib/api';
  import { store } from '../../lib/state.svelte';
  import { importDetail, plural } from './HostsUtil';

  let busy = $state<string | null>(null);

  async function run(id: string, fn: () => Promise<void>) {
    busy = id;
    try {
      await fn();
    } finally {
      busy = null;
    }
  }

  const exportHosts = () =>
    run('export', async () => {
      const path = await pickFile({ save: true, title: 'Export hosts', defaultPath: 'watermelon-hosts.json', filters: [{ name: 'JSON', extensions: ['json'] }, { name: 'CSV', extensions: ['csv'] }] });
      if (!path) return;
      try {
        const n = await api.hostsExportFile(path);
        store.toast('success', `Exported ${plural(n, 'host')}`, 'Keys, key paths and passwords are left out of the file.');
      } catch (e) {
        store.error('Export failed', e);
      }
    });

  const importHosts = () =>
    run('import', async () => {
      const path = await pickFile({ title: 'Import hosts', filters: [{ name: 'Hosts (JSON or CSV)', extensions: ['json', 'csv'] }] });
      if (!path) return;
      try {
        const r = await api.hostsImportFile(path);
        store.toast(r.hostsAdded ? 'success' : 'info', r.hostsAdded ? `Imported ${plural(r.hostsAdded, 'host')}` : 'No new hosts in that file', importDetail(r) || undefined);
      } catch (e) {
        store.error('Import failed', e);
      }
    });

  const backupExport = () =>
    run('bexport', async () => {
      const day = new Date().toISOString().slice(0, 10);
      const path = await pickFile({ save: true, title: 'Save encrypted backup', defaultPath: `watermelon-backup-${day}.wmbackup`, filters: [{ name: 'Watermelon backup', extensions: ['wmbackup'] }] });
      if (!path) return;
      try {
        await api.backupExport(path);
        store.toast('success', 'Backup saved', path);
      } catch (e) {
        store.error('Backup not saved', e);
      }
    });

  const backupImport = () =>
    run('bimport', async () => {
      const path = await pickFile({ title: 'Restore from a backup', filters: [{ name: 'Watermelon backup', extensions: ['wmbackup'] }] });
      if (!path) return;
      try {
        const r = await api.backupImport(path);
        store.toast('success', 'Backup restored', `${plural(r.hostsAdded, 'host')}, ${plural(r.keysAdded, 'key')} and ${plural(r.knownHostsAdded, 'host key')} added. ${importDetail(r)}`.trim());
      } catch (e) {
        store.error('Backup not restored', e);
      }
    });

  async function copyDir() {
    if (!store.app?.dataDir) return;
    try {
      await copyText(store.app.dataDir);
      store.toast('success', 'Path copied');
    } catch (e) {
      store.error('Could not copy', e);
    }
  }
</script>

<div class="card">
  <div class="hd">Hosts</div>
  <div class="opt">
    <div class="t"><b>Export hosts</b><small>Hosts, folders, ports, users and colors as JSON, or a CSV for spreadsheets. Keys, key paths and passwords are left out.</small></div>
    <button class="btn sm" onclick={exportHosts} disabled={!!busy}><Icon name="upload" size={13} />Export…</button>
  </div>
  <div class="opt">
    <div class="t"><b>Import hosts</b><small>From a Watermelon export or a CSV file. Startup commands, environment variables and agent forwarding are turned off on the way in.</small></div>
    <button class="btn sm" onclick={importHosts} disabled={!!busy}><Icon name="download" size={13} />Import…</button>
  </div>
  <div class="opt">
    <div class="t"><b>Import from ~/.ssh/config and other apps</b><small>Preview and pick what to bring in</small></div>
    <button class="btn sm" onclick={() => store.openSection('hosts')}><Icon name="external" size={13} />Open Hosts</button>
  </div>
</div>

<div class="card">
  <div class="hd">Encrypted backup</div>
  <div class="opt">
    <div class="t"><b>Save a backup</b><small>Everything, secrets included, in one file protected by a password you type in the secure window</small></div>
    <button class="btn sm" onclick={backupExport} disabled={!!busy}>{#if busy === 'bexport'}<span class="spinner"></span>{:else}<Icon name="lock" size={13} />{/if}Save backup…</button>
  </div>
  <div class="opt">
    <div class="t"><b>Restore a backup</b><small>Adds what's missing; nothing on this device is overwritten</small></div>
    <button class="btn sm" onclick={backupImport} disabled={!!busy}>{#if busy === 'bimport'}<span class="spinner"></span>{:else}<Icon name="download" size={13} />{/if}Restore…</button>
  </div>
</div>

<div class="card">
  <div class="hd">Storage</div>
  <div class="opt">
    <div class="t"><b>Data folder</b><small class="mono selectable">{store.app?.dataDir ?? '—'}</small></div>
    <button class="iconbtn" onclick={copyDir} title="Copy path" aria-label="Copy data folder path"><Icon name="copy" size={14} /></button>
    <button class="btn sm" onclick={() => store.app?.dataDir && revealPath(store.app.dataDir).catch((e) => store.error('Could not open the folder', e))}><Icon name="folderOpen" size={13} />Show</button>
  </div>
  <div class="opt">
    <div class="t"><b>What is stored there</b><small>An encrypted vault (hosts, keys, passwords, history) and a plain settings file. Without your master password the vault only shows how many items it holds.</small></div>
  </div>
</div>
