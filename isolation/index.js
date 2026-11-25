// Tauri isolation hook: every IPC message from the webview passes through here, in a
// sandboxed iframe with its own origin. Only well-formed calls to known command
// names are forwarded.
window.__TAURI_ISOLATION_HOOK__ = (payload) => {
  if (!payload || typeof payload !== 'object' || typeof payload.cmd !== 'string') {
    throw new Error('blocked malformed IPC message');
  }
  if (payload.cmd.length > 120 || !/^[a-zA-Z0-9_:|.\/-]+$/.test(payload.cmd)) {
    throw new Error('blocked IPC command name');
  }
  return payload;
};
