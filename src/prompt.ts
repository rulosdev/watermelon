// The secure prompt window. It can only read its own prompt and answer it
// (see src-tauri/capabilities/prompt.json). Passwords typed here never reach the main UI.
import './app.css';
import { invoke } from '@tauri-apps/api/core';
import { getCurrentWindow } from '@tauri-apps/api/window';
import type { AuthPrompt } from './lib/types';

const params = new URLSearchParams(location.hash.slice(1));
const promptId = params.get('id') ?? location.hash.slice(1);
const accent = params.get('accent');
if (accent && /^#[0-9a-fA-F]{3,8}$/.test(accent)) document.documentElement.style.setProperty('--accent', accent);
// Text on the accent (white or near-black, computed by the app like the main window does).
const accentFg = params.get('fg');
if (accentFg && /^#[0-9a-fA-F]{3,8}$/.test(accentFg)) document.documentElement.style.setProperty('--accent-fg', accentFg);
// "dark" | "light" | "system", from the appearance setting.
const theme = params.get('theme');
const systemLight = window.matchMedia('(prefers-color-scheme: light)');
const applyTheme = () => document.documentElement.classList.toggle('light', theme === 'light' || (theme === 'system' && systemLight.matches));
applyTheme();
if (theme === 'system') systemLight.addEventListener('change', applyTheme);

const root = document.getElementById('prompt')!;

function el<K extends keyof HTMLElementTagNameMap>(tag: K, attrs: Record<string, string> = {}, text?: string): HTMLElementTagNameMap[K] {
  const e = document.createElement(tag);
  for (const [k, v] of Object.entries(attrs)) e.setAttribute(k, v);
  if (text !== undefined) e.textContent = text;
  return e;
}

let answered = false;

async function answer(answers: string[] | null, remember: boolean) {
  if (answered) return;
  answered = true;
  try {
    await invoke('auth_prompt_respond', { promptId, answers, remember });
  } finally {
    await getCurrentWindow().close().catch(() => {});
  }
}

const ICON: Record<string, string> = {
  password: 'M5 11h14v10H5zM8 11V8a4 4 0 0 1 8 0v3',
  passphrase: 'M8 15a4 4 0 1 0 0-.01M11 12l9-9M17 6l3 3',
  sudo: 'M12 3l8 3v6c0 5-3.5 8-8 9-4.5-1-8-4-8-9V6z',
};

function render(p: AuthPrompt) {
  root.innerHTML = '';
  const form = el('form', { class: 'pw-form' });
  const head = el('div', { class: 'pw-head' });
  const svg = document.createElementNS('http://www.w3.org/2000/svg', 'svg');
  svg.setAttribute('viewBox', '0 0 24 24');
  svg.setAttribute('width', '22');
  svg.setAttribute('height', '22');
  const path = document.createElementNS('http://www.w3.org/2000/svg', 'path');
  path.setAttribute('d', ICON[p.kind] ?? ICON.password);
  path.setAttribute('fill', 'none');
  path.setAttribute('stroke', 'currentColor');
  path.setAttribute('stroke-width', '1.8');
  path.setAttribute('stroke-linecap', 'round');
  path.setAttribute('stroke-linejoin', 'round');
  svg.appendChild(path);
  head.appendChild(svg);
  const titles = el('div');
  titles.appendChild(el('b', {}, p.title));
  const sub = [p.user && p.host ? `${p.user} @ ${p.host}` : p.host ?? p.keyName ?? ''].filter(Boolean).join('');
  if (sub) titles.appendChild(el('small', {}, sub));
  head.appendChild(titles);
  form.appendChild(head);
  if (p.instructions) form.appendChild(el('p', { class: 'pw-ins' }, p.instructions));
  const inputs: HTMLInputElement[] = [];
  p.fields.forEach((f, i) => {
    const id = `f${i}`;
    const wrap = el('div', { class: 'field' });
    wrap.appendChild(el('label', { for: id }, f.label.replace(/:\s*$/, '')));
    const input = el('input', { id, class: 'input', type: f.echo ? 'text' : 'password', autocomplete: 'off', spellcheck: 'false' });
    inputs.push(input);
    wrap.appendChild(input);
    form.appendChild(wrap);
  });
  let remember: HTMLInputElement | null = null;
  if (p.canRemember) {
    const lab = el('label', { class: 'pw-rem' });
    remember = el('input', { type: 'checkbox' });
    lab.appendChild(remember);
    lab.appendChild(document.createTextNode(' Remember in the vault'));
    form.appendChild(lab);
  }
  if (p.error) form.appendChild(el('div', { class: 'pw-err' }, p.error));
  const foot = el('div', { class: 'pw-foot' });
  const cancel = el('button', { type: 'button', class: 'btn' }, 'Cancel');
  const ok = el('button', { type: 'submit', class: 'btn pri' }, p.kind === 'newPassphrase' ? 'Set passphrase' : 'Continue');
  foot.appendChild(el('span', { class: 'grow' }));
  foot.appendChild(cancel);
  foot.appendChild(ok);
  form.appendChild(foot);
  root.appendChild(form);
  cancel.onclick = () => answer(null, false);
  form.onsubmit = (e) => {
    e.preventDefault();
    const values = inputs.map((i) => i.value);
    inputs.forEach((i) => (i.value = ''));
    answer(values, remember?.checked ?? false);
  };
  window.addEventListener('keydown', (e) => {
    if (e.key === 'Escape') answer(null, false);
  });
  setTimeout(() => inputs[0]?.focus(), 30);
}

const style = document.createElement('style');
style.textContent = `
  .pw-form { padding: 20px 22px; display: flex; flex-direction: column; gap: 12px; min-height: 100vh; }
  .pw-head { display: flex; gap: 12px; align-items: center; color: var(--accent); }
  .pw-head b { display: block; color: var(--fg); font-size: 14px; }
  .pw-head small { display: block; color: var(--muted); font-size: 12px; }
  .pw-ins { color: var(--muted); font-size: 12.5px; }
  .pw-rem { display: flex; gap: 8px; align-items: center; color: var(--muted); font-size: 12.5px; }
  .pw-err { color: var(--danger); font-size: 12.5px; }
  .pw-foot { display: flex; gap: 8px; margin-top: auto; }
`;
document.head.appendChild(style);

invoke<AuthPrompt>('auth_prompt_get', { promptId })
  .then(render)
  .catch(() => {
    root.textContent = 'This prompt is no longer active.';
    setTimeout(() => getCurrentWindow().close(), 1500);
  });

// Closing the window counts as cancelling.
getCurrentWindow().onCloseRequested(async () => {
  if (!answered) {
    answered = true;
    await invoke('auth_prompt_respond', { promptId, answers: null, remember: false }).catch(() => {});
  }
});
