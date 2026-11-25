// Loaded before the app: if anything stops the UI from starting, show the error
// instead of an empty window.
function show(msg: string) {
  if (document.getElementById('app')?.childElementCount) return;
  let el = document.getElementById('boot-error');
  if (!el) {
    el = document.createElement('pre');
    el.id = 'boot-error';
    el.style.cssText = 'position:fixed;inset:24px;z-index:9999;margin:0;padding:16px;overflow:auto;white-space:pre-wrap;font:12px/1.5 monospace;color:#ffb4b4;background:#1b1013;border:1px solid #6b2230;border-radius:8px';
    document.body.appendChild(el);
  }
  el.textContent += msg + '\n';
}
window.addEventListener('error', (e) => show(`Error: ${e.message} (${e.filename}:${e.lineno}:${e.colno})\n${e.error?.stack ?? ''}`));
window.addEventListener('unhandledrejection', (e) => show(`Unhandled: ${String(e.reason?.stack ?? e.reason)}`));
export {};
