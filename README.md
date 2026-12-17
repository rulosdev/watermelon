# Watermelon

A fast, private SSH and SFTP client. Terminals and files side by side, an encrypted vault, strict host keys, tunnels and a pipelined transfer engine. No account, no telemetry.

## Features

- **Terminals**
  - Tabs and splits, plus an SFTP pane beside each terminal that follows the shell's folder.
  - A broadcast grid that types into many servers at once.
  - Local shells, search, highlight rules, and auto-reconnect with tmux attach.
  - Command history per server, searchable (Ctrl+Shift+R) and inserted without running.
  - A notification when a long command finishes in a background tab.
  - Session logging to a file, "Save output…", and a right-click menu.
  - Files dropped from the desktop upload to the shell's folder, and their paths are typed in, quoted.
  - Shell keys stay with the shell: Ctrl+K, Ctrl+N and Alt+B never trigger app shortcuts inside a terminal.
- **Hosts**
  - Folders whose settings pass down to the hosts inside (user, identity, port, jump hosts, color).
  - Environment labels: production gets a red frame and extra confirmations.
  - Identities, jump host chains (loops are refused), and quick connect (`user@host:port`).
  - Field search everywhere: `tag:`, `user:`, `env:`, `folder:`, `port:`, `is:fav`, `-tag:x`.
  - Bulk edits with undo (delete restores tunnels, jump references and saved secrets too), drag and drop into folders, and a compact sidebar.
- **Files**
  - Dual-pane SFTP (local ↔ remote, remote ↔ remote) with bookmarks per server.
  - A remote editor that keeps line endings and encodings as they are, with a per-change merge when the file changed on the server.
  - Saving with sudo, checksums, compressing and extracting on the server, and opening files in a local app.
- **Transfers:** pipelined SFTP with many requests in flight, parallel files, pause/resume/retry, resume from partial files, atomic replace, checksums, a bandwidth limit, and keeping the machine awake while transfers run.
- **Tunnels:** local (`-L`), remote (`-R`) and dynamic SOCKS5 (`-D`) forwards, with presets for common services. They can start with the host, re-register after a reconnect, and only bind to loopback unless you confirm otherwise.
- **Keys**
  - Generate, import (OpenSSH, PEM, PuTTY), export, change passphrase, find keys on disk.
  - Install a key on a server, and rotate a key across every host that uses it.
  - Known hosts, and the system agent.
- **Snippets** with `{{placeholders}}`, run in a terminal or on many hosts at once with per-host results. JSON import and export.
- **Command palette** (Ctrl+K, or Ctrl+Shift+P inside a terminal): hosts with their own actions (→), open tabs, settings pages and every main action.
- **Server stats** over SSH with nothing installed on the server: CPU, memory, disks, network, processes and systemd services.
- **AI coding agents** (Claude Code, Codex, Gemini CLI, Aider, OpenCode) in local terminals: status badges, notifications, a project launcher and image attachments.
- **Sync** (optional): end-to-end encrypted through a folder you already sync. Devices pair with a code or QR and can be revoked; the others switch keys by themselves.
- **Import** from `~/.ssh/config`, `known_hosts`, PuTTY, FileZilla, CSV and Watermelon JSON. Encrypted backups.
- **Profiles:** separate vaults side by side (say, Personal and Work), each with its own master password, hosts and settings. Switching restarts the app, so nothing from one vault stays in memory next to the other.
- **Updates:** every push to `main` is released. The Windows installer and the AppImage download a new version in the background and install it when you close Watermelon, or right away if you restart for it (a toast, or Settings → About). Copies installed from a `.deb` or `.rpm` say that a version is out and link to it.

## Security

- **Isolation:** the Rust core owns every secret. The webview gets IDs and display data only.
- **The secure prompt window:** secrets and trust decisions never go through the main window.
  - Typed there: the master password (unlock, setup, change, and before exporting a private key or removing the recovery key), the recovery key, SSH passwords, passphrases and one-time codes.
  - Shown there, once: the recovery key, with a Copy button that marks the copy as a password (clipboard managers like Klipper skip it; on Windows it stays out of the clipboard history and the cloud clipboard) and clears it later if it is still ours.
  - Decided there: host keys and other trust questions such as agent use. The core checks every answer itself.
  - Each prompt window can read and answer its own prompt and nothing else: its capability allows only that, and every command checks the caller's window against the prompt.
- **Vault:** Argon2id (t=3, p=4, 64 MiB) → XChaCha20-Poly1305, with the header (KDF parameters, salts, the recovery public key) bound into the encryption, so an edited header doesn't open. Changing the password, recovering, and replacing or removing the recovery key make a new data key: an old copy of the file with an old password or recovery key opens only that old copy (one exception, below). Each save binds the vault's two parts (data and sync membership) together, so they can't be mixed with older ones. The vault's keys stay out of swap, and saved passwords and keys are wiped from memory when the vault locks. Files are written atomically with mode 0600. Auto-lock after idle time (only your own input counts), before the computer sleeps and when the screen locks. No core dumps.
- **Forgotten password:**
  - A recovery key (160 random bits and a checksum, shown once at setup) derives a key pair, and every new data key is sealed to its public half. It opens the vault and sets a new master password. Making a new one takes effect only once it has been shown.
  - Recovery keys made by earlier versions keep working, with one caveat until they are replaced (Settings suggests it) or used once: anyone with a copy of the vault file from before the upgrade *and* the master password of that time can also open the current data, however often the password changed since.
  - Without one, "start over" keeps the old vault, still locked, as its own profile, and begins with an empty one. Nothing is deleted.
- **Backups** have their own format and are decrypted in memory. KDF parameters read from any file are bounded before they run.
- **Sync:**
  - Each device has its own signing and encryption keys, kept in its vault. A signed roster lists the members, the group key is sealed to each of them, and every device's file is encrypted with it and signed.
  - A device merges only files signed by current members, and never an older copy than one it already merged. Merged records are validated like local edits.
  - Revoking a device (and, unless you untick it, the devices it added) makes a new group key for the others, which switch to it on their next sync. The revoked device reads nothing written after that, and nothing it writes is merged. A device that knows of a newer key it doesn't have yet shares nothing until it gets it. Change the passwords a revoked device knew once every device shows the new key.
  - Every device announces a device added elsewhere, and lists each device's fingerprint and who added it.
  - Pairing: after the master password, the code and its QR are shown in the prompt window. The new device types the code in its own prompt window, and both show the same comparison code (from the code and both devices' keys) before you add it. Two requests for one code are refused.
  - A forgotten password stays forgotten on every device. The sync folder is read without following links, with size and file-count limits.
- **SSH policy:**
  - Post-quantum key exchange first (`mlkem768x25519-sha256`), strict kex (Terrapin), no SHA-1, compression off.
  - Strict trust-on-first-use: a changed host key blocks the connection, and replacing it means typing the host name (the core checks it). A server that skips every key type trusted for it counts as changed. A new key type for a known server needs an explicit "I compared the fingerprint".
  - A key marked `@revoked` in `~/.ssh/known_hosts` or `/etc/ssh/ssh_known_hosts` never connects, and the vault stops trusting it.
  - Saved passwords only go out by themselves to the account they were saved for (user, address and port), and only when the server's key was trusted before that connection. After an address change, a new host key or a replaced one, you type the password again.
  - At most three public keys per login. With a vault key set, the agent may only offer that same key. RSA signatures never fall back to SHA-1 unless legacy algorithms are on.
  - Agent forwarding goes through a filter: the server may list keys and ask for signatures, nothing else, and each signature is confirmed in the prompt window (or allowed for 10 minutes on that connection).
  - Servers can't open shells, X11 or other channels toward the app. Imported keys with an extreme passphrase cost (KDF rounds or memory) are refused, and so is RSA under 1024 or over 16384 bits.
  - Tunnels: a local client that falls far behind (64 MiB waiting, or a large backlog untouched for five minutes) is cut off instead of stalling the connection, each tunnel takes at most 256 connections, and a tunnel never asks for a password by itself (it stops and says to reconnect). Disconnect stops the host's tunnels.
- **Terminal:**
  - OSC 52 clipboard reads are always refused. Writes ask first, a few at a time, never over another dialog, and stop asking after three refusals.
  - Links show the host they really open (punycode, and a warning for `user@` tricks). Only http(s) opens.
  - Pastes are sanitized. A paste that would run a line (a CR or LF without bracketed paste) always asks first, and multi-line pastes ask as set.
  - File names with control characters are never typed at a prompt. Broadcast sends only what you type, not the terminal's own replies.
- **SFTP:**
  - Server file names are validated before anything is written, locally or on the other server of a server-to-server copy: no `..` or separators, no control, bidi or invisible characters.
  - Linked folders are never followed. Uploads skip links inside folders, and anything that isn't a regular file.
  - Every write goes through a temp file and a rename. Temp files are created exclusively under unguessable names, owner-only and never through a link, and get their mode on the open file.
  - Downloads lose execute bits unless "Keep executable permission" is on.
  - "Open with local app" opens only documents, images, audio and video. It checks the type by name and by content, as the desktop sees it (on Windows, which picks the app by extension, against a fixed list of document and media extensions), and refuses programs and scripts. Copies are deleted at the next lock or start once nothing watches them for saves. Edits that never reached the server are never deleted: they are kept in "Watermelon recovered edits" in Downloads.
  - Saving with sudo writes the file a link points to, never through a link, and refuses folders that other users can change.
  - Recursive delete and permission changes use the server's GNU `rm` and `chmod` when they are there, so swapping a folder for a link mid-way can't redirect them.
- **Imports and backups:**
  - Every imported, restored or synced record is checked first: hex colors only, no control or invisible characters, and no user or address that ssh would read as an option.
  - Host files and other people's backups don't bring startup commands, environment variables, agent forwarding or tunnels that start by themselves. A backup's server keys come in only when you confirm the backup is yours, and never for a server that already has a trusted key.
  - Hosts that reach their server through a proxy that wasn't imported are archived instead of connecting directly. CSV exports are safe to open in a spreadsheet.
- **Updates:**
  - Checking is the only request the app makes by itself: every few hours it fetches `latest.json` from the GitHub releases over HTTPS. Settings → Security switches it off, and development builds never check.
  - Every bundle is signed (minisign, Ed25519) with a key that only the release workflow holds. The app checks the signature against the public key built into it, and that the signature was made for the version announced, once after downloading and again before installing.
  - Nothing installs while you work: a downloaded update waits until you close Watermelon, or until you restart for it, which first asks about open terminals, tunnels, transfers and unsaved files. A `.deb` or `.rpm` install is never updated from the app, because that would mean asking for your system password outside the system's own dialogs.
- **Tauri:** a strict CSP, the isolation pattern, an allowlist of IPC commands per window, and no navigation away from the app's own pages. (`freezePrototype` is off: xterm.js isn't compatible with a frozen `Object.prototype`.)

See [`../FEATURES.md`](../FEATURES.md) for the full specification.

## Development

Requirements: Rust (stable), Node.js, and the Tauri prerequisites: on Linux `webkit2gtk-4.1`, `libsoup3` and `librsvg`; on Windows the Visual Studio C++ Build Tools and WebView2 (built into Windows 10 and 11).

```sh
npm ci --ignore-scripts
npm run tauri dev       # the app, with hot reload
npm run dev             # the UI alone in a browser, against an in-memory mock backend
```

In the browser the mock answers the vault's questions itself (open `/?mockUnlock=manual` to see the lock screen first). The prompt window can be previewed on its own: `http://localhost:1420/prompt.html#demo=unlock` (also `create`, `change`, `recover`, `confirm`, `secret`, `text`, `password`, `keyboardInteractive`, `hostKeyNew`, `hostKeyNewType`, `hostKeyChanged`, `choice`).

Smoke test of the real app (debug builds only, against `scripts/e2e-sshd.sh`): run it with `WATERMELON_SMOKE=1` (plus `WATERMELON_SMOKE_KEY` and `WATERMELON_SMOKE_PORT`). The backend then answers the prompt windows itself, with `WATERMELON_SMOKE_PASSWORD` (default `smoke master password`) as the master password. Use a throwaway profile or data directory. Release builds don't contain this.

Checks:

```sh
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
npx svelte-check --tsconfig ./tsconfig.json
```

End-to-end tests against a real OpenSSH server (local only, port 2222, its own keys under `target/e2e-sshd/`):

```sh
scripts/e2e-sshd.sh &
WM_E2E=1 cargo test -p wm-core --test e2e_ssh
```

Release build (.deb and .rpm; the packages land in `target/release/bundle/`):

```sh
npm run tauri build -- --bundles deb,rpm
```

`npm run tauri build` with no flag also makes an AppImage. For that, the Tauri CLI downloads `linuxdeploy` the first time.

On Windows, `npm run tauri build` makes an installer that installs for the current user, without administrator rights (`target/release/bundle/nsis/`). The Tauri CLI downloads NSIS the first time.

These builds are unsigned for the updater: only releases are signed.

### Releases

[`.github/workflows/release.yml`](.github/workflows/release.yml) runs on every push to `main` (except pushes that only touch docs):

1. It runs the tests on Windows and Linux, and checks the UI on Linux.
2. It builds the Windows installer, the AppImage, the `.deb` and the `.rpm`, and signs them for the updater.
3. It publishes them as one GitHub release with its `latest.json`, the file installed copies ask for.

The version is the major and minor version in the workspace `Cargo.toml` plus the workflow's run number, such as `0.1.57`. Raise the minor version there to start a new series. `Cargo.toml` is the only place that holds the version: `tauri.conf.json` has none.

The updater key:

- Its public half is `plugins.updater.pubkey` in `src-tauri/tauri.conf.json`.
- The private key and its password are repository secrets: `TAURI_SIGNING_PRIVATE_KEY` holds the key file's contents and `TAURI_SIGNING_PRIVATE_KEY_PASSWORD` its password.
- Keep a copy of both offline. Without them no new release can reach the copies already installed: they would have to be reinstalled by hand.

## Layout

- `crates/wm-core`: everything that is not UI. It covers vault, SSH, SFTP, transfers, tunnels, keys, imports, sync and stats, and has no Tauri dependency.
- `src-tauri`: the desktop shell: IPC commands, capabilities, the event bridge and the secure prompt window.
- `src`: the Svelte 5 UI ("Rind" layout).
- `isolation`: the Tauri isolation hook.
- `scripts`: development and release helpers.

## License

MIT
