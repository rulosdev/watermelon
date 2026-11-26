# Watermelon

A fast, private SSH and SFTP client. Terminals and files side by side, an encrypted vault, strict host keys, tunnels and a pipelined transfer engine. No account, no telemetry.

Linux first; built with Rust and [Tauri 2](https://v2.tauri.app) so macOS, Windows and mobile can follow.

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
- **Sync** (optional): end-to-end encrypted through a folder you already sync. Devices pair with a QR or code and can be revoked.
- **Import** from `~/.ssh/config`, `known_hosts`, PuTTY, FileZilla, CSV and Watermelon JSON. Encrypted backups.
- **Profiles:** separate vaults side by side (say, Personal and Work), each with its own master password, hosts and settings. Switching restarts the app, so nothing from one vault stays in memory next to the other.

## Security

- **Isolation:** the Rust core owns every secret. The webview gets IDs and display data only.
- **Passwords and passphrases** are typed in a separate prompt window. Its capability lets it read and answer its own prompt and nothing else.
- **Vault:** Argon2id (t=3, p=4, 64 MiB) → XChaCha20-Poly1305. Files are written atomically with mode 0600. Auto-lock, and no core dumps.
- **Forgotten password:**
  - A recovery key (160 random bits, shown once at setup) wraps the same data key a second time. It opens the vault and sets a new master password.
  - Without one, "start over" keeps the old vault, still locked, as its own profile, and begins with an empty one. Nothing is deleted.
- **SSH policy:**
  - Post-quantum key exchange first (`mlkem768x25519-sha256`), strict kex (Terrapin), no SHA-1, compression off.
  - Strict trust-on-first-use: a changed host key blocks the connection, and replacing it means typing the host name.
- **Terminal:** OSC 52 clipboard reads are always refused and writes ask first. OSC 8 links show their real target, and only http(s) opens. Pastes are sanitized and multi-line pastes ask first.
- **SFTP:**
  - Server file names are validated before anything is written locally.
  - Linked folders are never followed.
  - Every write goes through a temp file and a rename.
- **Tauri:** a strict CSP, the isolation pattern, and an allowlist of IPC commands per window. (`freezePrototype` is off: xterm.js isn't compatible with a frozen `Object.prototype`.)

See [`../FEATURES.md`](../FEATURES.md) for the full specification.

## Development

Requirements: Rust (stable), Node.js, and the Tauri Linux prerequisites (`webkit2gtk-4.1`, `libsoup3`, `librsvg`).

```sh
npm ci --ignore-scripts
npm run tauri dev       # the app, with hot reload
npm run dev             # the UI alone in a browser, against an in-memory mock backend
```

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

## Layout

- `crates/wm-core`: everything that is not UI. It covers vault, SSH, SFTP, transfers, tunnels, keys, imports, sync and stats, and has no Tauri dependency.
- `src-tauri`: the desktop shell: IPC commands, capabilities, the event bridge and the secure prompt window.
- `src`: the Svelte 5 UI ("Rind" layout).
- `isolation`: the Tauri isolation hook.
- `scripts`: development helpers.

## License

MIT
