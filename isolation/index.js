// Tauri isolation hook: every IPC message from the webview passes through here, in a
// sandboxed iframe with its own origin. It only checks the message's shape and that the
// command name is made of plain characters; it does not know which commands exist. What
// a window may call is decided in the Rust core by its capability
// (src-tauri/capabilities/*.json), which is the allowlist.
window.__TAURI_ISOLATION_HOOK__ = (payload) => {
  if (!payload || typeof payload !== 'object' || typeof payload.cmd !== 'string') {
    throw new Error('blocked malformed IPC message');
  }
  if (payload.cmd.length > 120 || !/^[a-zA-Z0-9_:|.\/-]+$/.test(payload.cmd)) {
    throw new Error('blocked IPC command name');
  }
  return payload;
};
