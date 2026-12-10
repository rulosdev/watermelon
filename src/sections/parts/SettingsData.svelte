<script lang="ts">
  // Export/import hosts, encrypted backups, and where the data lives.
  import Icon from '../../components/Icon.svelte';
  import { api, copyText, pickFile, revealPath } from '../../lib/api';
  import { t } from '../../lib/i18n.svelte';
  import { store } from '../../lib/state.svelte';
  import { importDetail } from './HostsUtil';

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
      const path = await pickFile({ save: true, title: t('settings.data.exportTitle'), defaultPath: 'watermelon-hosts.json', filters: [{ name: 'JSON', extensions: ['json'] }, { name: 'CSV', extensions: ['csv'] }] });
      if (!path) return;
      try {
        const n = await api.hostsExportFile(path);
        store.toast('success', t('settings.data.exported', { count: n }), t('settings.data.exportedDetail'));
      } catch (e) {
        store.error(t('settings.data.exportFailed'), e);
      }
    });

  const importHosts = () =>
    run('import', async () => {
      const path = await pickFile({ title: t('settings.data.importTitle'), filters: [{ name: t('settings.data.importFilter'), extensions: ['json', 'csv'] }] });
      if (!path) return;
      try {
        const r = await api.hostsImportFile(path);
        store.toast(r.hostsAdded ? 'success' : 'info', r.hostsAdded ? t('settings.data.imported', { count: r.hostsAdded }) : t('settings.data.importNothing'), importDetail(r) || undefined);
      } catch (e) {
        store.error(t('settings.data.importFailed'), e);
      }
    });

  const backupExport = () =>
    run('bexport', async () => {
      const day = new Date().toISOString().slice(0, 10);
      const path = await pickFile({ save: true, title: t('settings.data.backupSaveTitle'), defaultPath: `watermelon-backup-${day}.wmbackup`, filters: [{ name: t('settings.data.backupFilter'), extensions: ['wmbackup'] }] });
      if (!path) return;
      try {
        await api.backupExport(path);
        store.toast('success', t('settings.data.backupSaved'), path);
      } catch (e) {
        store.error(t('settings.data.backupNotSaved'), e);
      }
    });

  const backupImport = () =>
    run('bimport', async () => {
      const path = await pickFile({ title: t('settings.data.backupRestoreTitle'), filters: [{ name: t('settings.data.backupFilter'), extensions: ['wmbackup'] }] });
      if (!path) return;
      try {
        const r = await api.backupImport(path);
        const added = t('settings.data.backupRestoredDetail', {
          hosts: t('common.count.hosts', { count: r.hostsAdded }),
          keys: t('settings.data.keys', { count: r.keysAdded }),
          hostKeys: t('settings.data.hostKeys', { count: r.knownHostsAdded }),
        });
        store.toast('success', t('settings.data.backupRestored'), `${added} ${importDetail(r)}`.trim());
      } catch (e) {
        store.error(t('settings.data.backupNotRestored'), e);
      }
    });

  async function copyDir() {
    if (!store.app?.dataDir) return;
    try {
      await copyText(store.app.dataDir);
      store.toast('success', t('settings.data.pathCopied'));
    } catch (e) {
      store.error(t('settings.data.copyFailed'), e);
    }
  }
</script>

<div class="card">
  <div class="hd">{t('settings.data.hosts')}</div>
  <div class="opt">
    <div class="t"><b>{t('settings.data.exportTitle')}</b><small>{t('settings.data.exportHint')}</small></div>
    <button class="btn sm" onclick={exportHosts} disabled={!!busy}><Icon name="upload" size={13} />{t('settings.data.exportButton')}</button>
  </div>
  <div class="opt">
    <div class="t"><b>{t('settings.data.importTitle')}</b><small>{t('settings.data.importHint')}</small></div>
    <button class="btn sm" onclick={importHosts} disabled={!!busy}><Icon name="download" size={13} />{t('settings.data.importButton')}</button>
  </div>
  <div class="opt">
    <div class="t"><b>{t('settings.data.importOther')}</b><small>{t('settings.data.importOtherHint')}</small></div>
    <button class="btn sm" onclick={() => store.openSection('hosts')}><Icon name="external" size={13} />{t('settings.data.openHosts')}</button>
  </div>
</div>

<div class="card">
  <div class="hd">{t('settings.data.backup')}</div>
  <div class="opt">
    <div class="t"><b>{t('settings.data.backupSave')}</b><small>{t('settings.data.backupSaveHint')}</small></div>
    <button class="btn sm" onclick={backupExport} disabled={!!busy}>{#if busy === 'bexport'}<span class="spinner"></span>{:else}<Icon name="lock" size={13} />{/if}{t('settings.data.backupSaveButton')}</button>
  </div>
  <div class="opt">
    <div class="t"><b>{t('settings.data.backupRestore')}</b><small>{t('settings.data.backupRestoreHint')}</small></div>
    <button class="btn sm" onclick={backupImport} disabled={!!busy}>{#if busy === 'bimport'}<span class="spinner"></span>{:else}<Icon name="download" size={13} />{/if}{t('settings.data.backupRestoreButton')}</button>
  </div>
</div>

<div class="card">
  <div class="hd">{t('settings.data.storage')}</div>
  <div class="opt">
    <div class="t"><b>{t('settings.data.dataFolder')}</b><small class="mono selectable">{store.app?.dataDir ?? '—'}</small></div>
    <button class="iconbtn" onclick={copyDir} title={t('settings.data.copyPath')} aria-label={t('settings.data.copyPathLabel')}><Icon name="copy" size={14} /></button>
    <button class="btn sm" onclick={() => store.app?.dataDir && revealPath(store.app.dataDir).catch((e) => store.error(t('settings.data.openFailed'), e))}><Icon name="folderOpen" size={13} />{t('common.actions.show')}</button>
  </div>
  <div class="opt">
    <div class="t"><b>{t('settings.data.stored')}</b><small>{t('settings.data.storedHint')}</small></div>
  </div>
</div>
