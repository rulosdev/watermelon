#!/usr/bin/env node
// Release helpers for .github/workflows/release.yml.
//
//   node scripts/release.mjs version <run>   prints the release's version: the workspace
//                                            version's major.minor and <run> (the workflow's
//                                            run number) as the patch, e.g. 0.1.57
//   node scripts/release.mjs set <version>   writes <version> into the workspace Cargo.toml,
//                                            the app's only version (tauri.conf.json has none)
//   node scripts/release.mjs latest-json <version> <dir> <notes-file>
//                                            prints latest.json, what installed copies ask for
//                                            (src-tauri/src/updates.rs), from the bundles and
//                                            their .sig files in <dir>
//
// latest.json names every bundle by its download address in the release tagged v<version>
// and carries each one's signature. The Windows installer and the AppImage are required;
// a .deb or .rpm is listed when it has a signature (those copies only link to the release).

import { readFileSync, readdirSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';

const root = join(import.meta.dirname, '..');
const cargoToml = join(root, 'Cargo.toml');
const [cmd, ...args] = process.argv.slice(2);

function fail(msg) {
  console.error(`release.mjs: ${msg}`);
  process.exit(1);
}

/** The `version = "…"` line of [workspace.package], as a regex match. */
function workspaceVersion(text) {
  const section = text.indexOf('[workspace.package]');
  if (section < 0) fail('Cargo.toml has no [workspace.package]');
  const rest = text.slice(section);
  // up to the next [section]
  const next = rest.slice(1).search(/^\[/m);
  const body = next < 0 ? rest : rest.slice(0, next + 1);
  const m = /^version\s*=\s*"(\d+)\.(\d+)\.(\d+)"/m.exec(body);
  if (!m) fail('[workspace.package] has no plain version = "x.y.z"');
  return { m, at: section + m.index };
}

function semver(v) {
  if (!/^\d+\.\d+\.\d+$/.test(v ?? '')) fail(`not a version: ${v}`);
  return v;
}

if (cmd === 'version') {
  const run = args[0];
  if (!/^\d+$/.test(run ?? '')) fail('usage: version <run number>');
  const { m } = workspaceVersion(readFileSync(cargoToml, 'utf8'));
  console.log(`${m[1]}.${m[2]}.${Number(run)}`);
} else if (cmd === 'set') {
  const version = semver(args[0]);
  const text = readFileSync(cargoToml, 'utf8');
  const { m, at } = workspaceVersion(text);
  writeFileSync(cargoToml, text.slice(0, at) + `version = "${version}"` + text.slice(at + m[0].length));
  console.log(`Cargo.toml: version ${m[1]}.${m[2]}.${m[3]} -> ${version}`);
} else if (cmd === 'latest-json') {
  const [v, dir, notesFile] = args;
  const version = semver(v);
  if (!dir || !notesFile) fail('usage: latest-json <version> <dir> <notes-file>');
  const repo = process.env.GITHUB_REPOSITORY || 'rulosdev/watermelon';
  const files = readdirSync(dir);

  /** The bundle in `dir` whose name matches, with its signature; null when it has none. */
  function bundle(re, required) {
    const found = files.filter((f) => re.test(f));
    if (found.length > 1) fail(`more than one bundle matches ${re}: ${found.join(', ')}`);
    const name = found[0];
    if (!name || !files.includes(`${name}.sig`)) {
      if (required) fail(`no signed bundle matches ${re} in ${dir}`);
      return null;
    }
    const signature = readFileSync(join(dir, `${name}.sig`), 'utf8').trim();
    const url = `https://github.com/${repo}/releases/download/v${version}/${encodeURIComponent(name)}`;
    return { signature, url };
  }

  const nsis = bundle(/_x64-setup\.exe$/, true);
  const appimage = bundle(/_amd64\.AppImage$/, true);
  const deb = bundle(/_amd64\.deb$/, false);
  const rpm = bundle(/\.x86_64\.rpm$/, false);
  const platforms = {
    // installer-specific keys first in the updater's lookup, then the plain ones
    'windows-x86_64-nsis': nsis,
    'windows-x86_64': nsis,
    'linux-x86_64-appimage': appimage,
    'linux-x86_64': appimage,
    ...(deb && { 'linux-x86_64-deb': deb }),
    ...(rpm && { 'linux-x86_64-rpm': rpm }),
  };
  const notes = readFileSync(notesFile, 'utf8').trim();
  console.log(JSON.stringify({ version, notes, pub_date: new Date().toISOString(), platforms }, null, 2));
} else {
  fail('usage: version <run> | set <version> | latest-json <version> <dir> <notes-file>');
}
