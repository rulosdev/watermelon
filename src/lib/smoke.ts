// End-to-end smoke test of the real app (IPC, capabilities, CSP, isolation) against
// the throwaway sshd from scripts/e2e-sshd.sh. Runs only in debug builds when the backend
// says WATERMELON_SMOKE=1; results are printed on the app's stderr.
//
// It can't type into the secure prompt windows: in smoke mode the backend answers their
// questions itself (src-tauri/src/smoke.rs), with the smoke master password
// (WATERMELON_SMOKE_PASSWORD) or with answers queued here through api.devSmoke(null, [...]).

import { invoke } from '@tauri-apps/api/core';
import { api, errorKind, errorMessage, onEvent } from './api';
import { blankHost, store } from './state.svelte';

function waitFor(cond: () => boolean, ms: number): Promise<void> {
  return new Promise((resolve, reject) => {
    const start = Date.now();
    const tick = () => {
      if (cond()) return resolve();
      if (Date.now() - start > ms) return reject(new Error('timed out'));
      setTimeout(tick, 50);
    };
    tick();
  });
}

export async function runSmoke(cfg: Record<string, string>): Promise<void> {
  const log = (s: string) => api.devSmoke(s);
  let pass = 0;
  let fail = 0;
  async function step(name: string, fn: () => Promise<unknown>) {
    try {
      const r = await fn();
      pass++;
      await log(`PASS ${name}${r !== undefined && r !== null && r !== '' ? ` — ${typeof r === 'string' ? r : JSON.stringify(r)}` : ''}`);
    } catch (e) {
      fail++;
      await log(`FAIL ${name} — ${errorMessage(e)}`);
    }
  }
  const PASSWORD = cfg.password;
  /** The next prompt-window question gets these answers. */
  const answer = (...values: string[]) => api.devSmoke(null, values);
  // Every question asked in a prompt window, by prompt id (asked again = same id).
  const asked: { id: string; kind: string }[] = [];
  const un = await onEvent((e) => {
    if (e.type === 'securePrompt') asked.push({ id: e.promptId, kind: e.kind });
  });
  const askedSince = (n: number, kind: string) => asked.slice(n).filter((a) => a.kind === kind);

  const st = await api.appState();
  if (!st.vaultExists) await step('vault create', () => api.vaultCreate());
  else await step('vault unlock', () => api.vaultUnlock());
  await step('load the vault', () => store.afterUnlock());

  await step('settings roundtrip', async () => {
    const s = await api.settingsGet();
    s.accent = '#E63946';
    const r = await api.settingsSet(s);
    if (r.accent !== '#E63946') throw new Error('accent not saved');
    s.accent = '#C41E3A';
    s.onboarded = true;
    await api.settingsSet(s);
    return 'accent saved and restored';
  });

  let keyId = '';
  await step('key import', async () => {
    const k = await api.keyImport(cfg.key, 'smoke key');
    keyId = k.id;
    return k.fingerprint;
  });

  let hostId = '';
  await step('host save', async () => {
    const h = await api.hostSave({
      ...blankHost(store.settings),
      label: 'smoke-local',
      address: '127.0.0.1',
      port: Number(cfg.port || 2222),
      user: cfg.user,
      auth: { identityId: null, keyId, useAgent: false, usePassword: false, useKeyboardInteractive: false },
    });
    hostId = h.id;
    return h.id;
  });

  await step('connect (host key trusted via event)', async () => {
    const d = await api.connectionConnect(hostId);
    return `${d.kex} · ${d.cipher} · ${d.hostKeyAlgorithm}`;
  });

  await step('remote terminal', async () => {
    let out = '';
    const dec = new TextDecoder();
    const sid = await api.terminalOpen(hostId, 100, 30, (d) => (out += dec.decode(d)));
    await api.terminalResize(sid, 120, 40);
    await api.terminalWrite(sid, 'echo smoke-term-ok\r');
    await waitFor(() => out.split('smoke-term-ok').length > 2, 15000);
    await api.terminalPaste(sid, 'echo pasted\x1b[201~-safe', true);
    await waitFor(() => out.includes('pasted[201~-safe') || out.includes('pasted'), 10000);
    await api.terminalClose(sid);
    return `${out.length} bytes received`;
  });

  await step('local terminal', async () => {
    let out = '';
    const dec = new TextDecoder();
    const cmd = (await api.shellsList()).find((s) => /\\cmd\.exe$/i.test(s));
    const [shell, command] = cmd ? [cmd, "for /f %i in ('set /a 2+3') do @echo local-%i-ok"] : ['/bin/sh', 'echo local-$((2+3))-ok'];
    const sid = await api.terminalOpenLocal({ cols: 80, rows: 24, shell, command }, (d) => (out += dec.decode(d)));
    if (cmd) {
      // the Windows console asks where the cursor is and waits for the answer (xterm gives it in the app)
      await waitFor(() => out.includes('\x1b[6n'), 10000);
      await api.terminalWrite(sid, '\x1b[1;1R', false);
    }
    await waitFor(() => out.includes('local-5-ok'), 10000);
    await api.terminalClose(sid);
  });

  const dir = `/tmp/wm-smoke-${Date.now()}`;
  // Downloads go to a folder of their own, removed by the cleanup step.
  const localDir = `/tmp/wm-smoke-dl-${Date.now()}`;
  await step('sftp mkdir/write/read/list', async () => {
    await api.sftpMkdir(hostId, dir);
    const m = await api.sftpWriteText(hostId, `${dir}/hello.txt`, 'hello smoke\n', null, false);
    const t = await api.sftpReadText(hostId, `${dir}/hello.txt`);
    if (t.content !== 'hello smoke\n') throw new Error('content mismatch');
    try {
      await api.sftpWriteText(hostId, `${dir}/hello.txt`, 'x', m + 100, false);
      throw new Error('conflict not detected');
    } catch (e) {
      if (errorKind(e) !== 'conflict') throw e;
    }
    const l = await api.sftpList(hostId, dir);
    return l.entries.map((e) => e.name).join(',');
  });

  await step('sftp checksum', async () => api.sftpChecksum(hostId, `${dir}/hello.txt`));

  await step('transfer upload + download', async () => {
    const [up] = await api.transferStart({ hostId, direction: 'upload', sources: [`${cfg.key}.pub`], destDir: dir });
    await waitFor(() => store.transfers.some((t) => t.id === up && t.state === 'done'), 30000);
    const name = cfg.key.split('/').pop() + '.pub';
    await api.localMkdir(localDir);
    const [down] = await api.transferStart({ hostId, direction: 'download', sources: [`${dir}/${name}`], destDir: localDir, conflict: 'overwrite' });
    await waitFor(() => store.transfers.some((t) => t.id === down && (t.state === 'done' || t.state === 'failed')), 30000);
    const t = store.transfers.find((x) => x.id === down)!;
    if (t.state !== 'done') throw new Error(t.error ?? 'download failed');
    return `${t.bytesTotal} bytes each way`;
  });

  await step('tunnel start/stop', async () => {
    const t = await api.tunnelSave({ id: '', name: 'smoke', hostId, kind: 'local', bindAddress: '127.0.0.1', bindPort: 0, destHost: '127.0.0.1', destPort: Number(cfg.port || 2222), autoStart: false, updatedAt: 0 });
    const s = await api.tunnelStart(t.id, false);
    if (s.status !== 'running') throw new Error(`status ${s.status}`);
    await api.tunnelStop(t.id);
    await api.tunnelDelete(t.id);
    return `listened on ${s.boundPort}`;
  });

  await step('public bind needs confirmation', async () => {
    const t = await api.tunnelSave({ id: '', name: 'public', hostId, kind: 'local', bindAddress: '0.0.0.0', bindPort: 0, destHost: '127.0.0.1', destPort: 22, autoStart: false, updatedAt: 0 });
    try {
      await api.tunnelStart(t.id, false);
      throw new Error('started without confirmation');
    } catch (e) {
      if (errorMessage(e).includes('without confirmation')) throw e;
    } finally {
      await api.tunnelDelete(t.id);
    }
  });

  await step('server stats', async () => {
    const s = await api.serverStats(hostId);
    return `${s.osName} · ${s.cores} cores · ${(s.memTotal / 1024 ** 3).toFixed(1)} GiB`;
  });

  await step('snippet run', async () => {
    const r = await api.snippetRun('echo {{w}}', { w: 'snippet-ok' }, [hostId], false);
    if (r[0]?.stdout.trim() !== 'snippet-ok') throw new Error(JSON.stringify(r));
  });

  await step('library / keys / known hosts', async () => {
    const [lib, keys, kh] = await Promise.all([api.libraryGet(), api.keysList(), api.knownHostsList()]);
    return `${lib.hosts.length} host, ${keys.length} key (${keys[0]?.label}), ${kh.length} known host`;
  });

  await step('agents, shells, import scan, sync status', async () => {
    const [a, sh, scan, sync] = await Promise.all([api.agentsList(), api.shellsList(), api.importScan(), api.syncStatus()]);
    return `${a.length} agents, ${sh.length} shells, ${scan.sources.length} import sources, sync ${sync.settings.enabled ? 'on' : 'off'}`;
  });

  // Paste reads the clipboard natively (WebKitGTK refuses navigator.clipboard.readText).
  // Never logs what it read: it's the user's clipboard.
  await step('clipboard read for paste (native)', async () => {
    try {
      const text = await api.clipboardReadText();
      if (typeof text !== 'string') throw new Error('no text came back');
      return 'read natively';
    } catch (e) {
      // Without the focus (another window in front) the read is refused on purpose.
      if (errorKind(e) === 'invalid' && /focus/.test(errorMessage(e))) return 'refused without the focus, as designed';
      throw e;
    }
  });

  await step('main window cannot read or answer secure prompts', async () => {
    const refused: string[] = [];
    for (const [cmd, args] of [
      ['prompt_get', { promptId: 'x' }],
      ['auth_prompt_respond', { promptId: 'x', answers: ['stolen'], remember: false }],
      ['prompt_host_key_respond', { promptId: 'x', decision: 'trust', confirm: null, acknowledged: true }],
      ['prompt_secret_respond', { promptId: 'x', acknowledged: true }],
      ['prompt_copy_secret', { promptId: 'x' }],
    ] as const) {
      try {
        await invoke(cmd, args);
      } catch {
        refused.push(cmd);
        continue;
      }
      throw new Error(`the main window was allowed to call ${cmd}`);
    }
    return `refused: ${refused.join(', ')}`;
  });

  await step('cleanup', async () => {
    await api.sftpDelete(hostId, [dir]);
    await api.localTrash([localDir], true).catch(() => {});
  });

  await step('lock wipes access', async () => {
    await api.vaultLock();
    try {
      await api.libraryGet();
      throw new Error('library readable while locked');
    } catch (e) {
      if (errorKind(e) !== 'locked') throw e;
    }
  });
  await step('unlock (a wrong password is asked again in the same window)', async () => {
    const n = asked.length;
    await answer('not the password');
    await api.vaultUnlock();
    const q = askedSince(n, 'unlock');
    if (q.length !== 2 || q[0].id !== q[1].id) throw new Error(`asked ${JSON.stringify(q)}`);
    return 'retried in place';
  });

  // forgot-password path: a recovery key opens the vault and sets a new password
  const NEW_PASSWORD = 'smoke recovered password';
  await step('recovery key create (master password first, key in the prompt window)', async () => {
    const n = asked.length;
    await answer('not the password');
    if (!(await api.vaultRecoveryCreate())) throw new Error('the key was not acknowledged');
    const kinds = asked.slice(n).map((a) => a.kind).join(',');
    if (kinds !== 'confirm,confirm,secret' || new Set(asked.slice(n).map((a) => a.id)).size !== 1) throw new Error(`asked ${kinds}`);
    if (!(await api.appState()).recoveryKeyCreatedAt) throw new Error('app state does not show it');
    return 'password, retry, key: one window';
  });
  await step('recover with the key, new password', async () => {
    await api.vaultLock();
    await answer('0000-0000-0000-0000-0000-0000-0000-0000', NEW_PASSWORD, NEW_PASSWORD);
    await answer('{recovery-sloppy}', NEW_PASSWORD, NEW_PASSWORD);
    const n = asked.length;
    await api.vaultRecover();
    if (askedSince(n, 'recover').length !== 2) throw new Error('a wrong key was not asked again');
    await api.libraryGet();
    await api.vaultLock();
    await answer(PASSWORD);
    await answer(NEW_PASSWORD);
    const m = asked.length;
    await api.vaultUnlock();
    if (askedSince(m, 'unlock').length !== 2) throw new Error('the old password still works');
    await answer(NEW_PASSWORD, PASSWORD, PASSWORD);
    await api.vaultChangePassword();
    await answer(PASSWORD);
    await api.vaultRecoveryRemove();
    if ((await api.appState()).recoveryKeyCreatedAt) throw new Error('still listed after removal');
    return 'old password refused, new one works';
  });
  await step('closing a prompt window cancels', async () => {
    await answer(); // no values: the smoke answerer cancels
    try {
      await api.vaultChangePassword();
    } catch (e) {
      if (errorKind(e) === 'cancelled') return 'cancelled';
      throw e;
    }
    throw new Error('changed the password without one');
  });
  await step('profiles', async () => {
    const before = await api.profilesList();
    if (!before.some((p) => p.active)) throw new Error('no active profile');
    const p = await api.profileCreate(`Smoke ${Date.now()}`);
    const r = await api.profileRename(p.id, `${p.name} renamed`);
    const after = await api.profilesList();
    if (!after.some((x) => x.id === p.id && x.name === r.name && !x.active && !x.vaultExists)) throw new Error('new profile not listed');
    try {
      await api.profileRemove(after.find((x) => x.active)!.id);
      throw new Error('removed the open profile');
    } catch (e) {
      if (errorKind(e) !== 'invalid') throw e;
    }
    return `${after.length} profiles`;
  });

  // Back to the UI's normal state; a failure here is a failed step, not a lost summary.
  await step('reload the app state', () => store.afterUnlock());
  un();
  const profiles = await api.profilesList();
  const active = profiles.find((p) => p.active);
  await log(`PROFILE ${active?.name ?? '?'}`);
  await log(`SUMMARY pass=${pass} fail=${fail}`);
  // First run (default profile): switch to the profile made above. The app restarts into
  // it and runs this whole test again there, with a fresh vault; that run doesn't switch.
  const next = profiles.find((p) => !p.active && p.name.startsWith('Smoke'));
  if (active?.id === 'default' && next) {
    await log(`SWITCH ${next.name}`);
    await api.profileSwitch(next.id);
  }
}
