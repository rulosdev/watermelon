// The secure prompt window (prompt.html). Secrets and trust decisions are handled here,
// never in the main window: passwords and passphrases, the vault's own questions (unlock,
// create, change, recover, confirm), secrets shown once (a recovery key, a pairing code),
// host keys and secure choices. The window can only read its own prompt and answer it
// (capabilities/prompt.json; every command also checks this window's label).
//
// Everything goes into the page with textContent or attributes: nothing from a server,
// a file or the vault is ever parsed as HTML.
//
// Opened in a plain browser (vite dev) it previews its states with sample prompts, for
// example /prompt.html#demo=hostKeyChanged (see lib/promptDemo.ts).

import './app.css';
import './prompt.css';
import type * as T from './lib/types';
import { strength } from './lib/strength';
import { coreText, fmtRelative, has, setLanguage, t, tParts, type Params, type Tag } from './lib/i18n.svelte';

type View = T.PromptView;

/** What the window needs from the app (or from the demo in a plain browser). */
export interface PromptBackend {
  invoke<R>(cmd: string, args: Record<string, unknown>): Promise<R>;
  close(): Promise<void>;
  setSize(width: number, height: number): Promise<void>;
  /** The core asked again with this prompt id (a wrong password): fetch it again. */
  onRefresh(f: () => void): void;
  /** The user closes the window; `prevent` keeps it open. */
  onCloseRequested(f: (prevent: () => void) => Promise<void>): void;
}

const isTauri = typeof window !== 'undefined' && '__TAURI_INTERNALS__' in window;
const params = new URLSearchParams(location.hash.slice(1));
const promptId = params.get('id') ?? '';
const root = document.getElementById('prompt')!;

/** Clicks and Enter are ignored this long after a question appears, so a click meant for
 *  something else (or a double click) can't answer it. */
const GUARD_MS = 600;

let backend: PromptBackend;
let view: View | null = null;
/** The current question got its answer (or the window is closing). */
let answered = false;
let armedAt = 0;
/** Applies a repeated question (a wrong password) in place; false when it needs a new page. */
let update: ((v: View) => boolean) | null = null;
/** The window was closed while its answer was being checked: if the core asks again, the
 *  answer to that is "cancel" and the window closes, instead of coming back. */
let cancelOnRefresh = false;

// ------------------------------------------------------------------ look

/** Same tokens as the main window: accent, text on the accent, dark/light, motion. */
function applyLook() {
  const html = document.documentElement;
  const hex = (v: string | null) => (v && /^#[0-9a-fA-F]{3,8}$/.test(v) ? v : null);
  const accent = hex(params.get('accent'));
  if (accent) html.style.setProperty('--accent', accent);
  const fg = hex(params.get('fg'));
  if (fg) html.style.setProperty('--accent-fg', fg);
  const theme = params.get('theme');
  const systemLight = window.matchMedia('(prefers-color-scheme: light)');
  const apply = () => html.classList.toggle('light', theme === 'light' || (theme === 'system' && systemLight.matches));
  apply();
  if (theme === 'system') systemLight.addEventListener('change', apply);
  // "system" leaves it to the OS setting (app.css)
  const motion = params.get('motion');
  if (motion === 'reduced' || motion === 'full') html.dataset.motion = motion;
}

function reducedMotion(): boolean {
  const m = document.documentElement.dataset.motion;
  if (m) return m === 'reduced';
  return window.matchMedia('(prefers-reduced-motion: reduce)').matches;
}

function shake(node: Element) {
  if (reducedMotion()) return;
  node.animate(
    [{ transform: 'translateX(0)' }, { transform: 'translateX(-7px)' }, { transform: 'translateX(6px)' }, { transform: 'translateX(-4px)' }, { transform: 'translateX(2px)' }, { transform: 'translateX(0)' }],
    { duration: 380, easing: 'cubic-bezier(0.36, 0.07, 0.19, 0.97)' },
  );
}

// ------------------------------------------------------------------ building blocks

type Child = Node | string | null | undefined | false;

/** An element with attributes (`text` sets textContent) and children; strings become text nodes. */
function h<K extends keyof HTMLElementTagNameMap>(tag: K, attrs: Record<string, string | boolean | undefined> = {}, ...children: Child[]): HTMLElementTagNameMap[K] {
  const e = document.createElement(tag);
  for (const [k, v] of Object.entries(attrs)) {
    if (v === undefined || v === false) continue;
    if (k === 'text') e.textContent = String(v);
    else e.setAttribute(k, v === true ? '' : v);
  }
  for (const c of children) if (c !== null && c !== undefined && c !== false) e.append(c);
  return e;
}

/** A translated sentence as nodes: inline tags come only from the translation file, and
 *  params always go in as text. `cls` gives a tag its class. */
function tNodes(key: string, params?: Params, cls: Partial<Record<Tag, string>> = {}): Child[] {
  return tParts(key, params).map((part) => (part.tag ? h(part.tag, { class: cls[part.tag], text: part.text }) : part.text));
}

// Stroke icons (24×24), drawn as paths only.
const ICONS = {
  lock: ['M7 11h10a2 2 0 0 1 2 2v6a2 2 0 0 1-2 2H7a2 2 0 0 1-2-2v-6a2 2 0 0 1 2-2z', 'M8 11V8a4 4 0 0 1 8 0v3'],
  key: ['M4 15a4 4 0 1 0 8 0a4 4 0 1 0-8 0', 'M11 12l9-9M17 6l3 3M14.5 8.5l2 2'],
  shield: ['M12 3l8 3v6c0 5-3.5 8-8 9-4.5-1-8-4-8-9V6z', 'M9 12l2 2 4-4'],
  shieldAlert: ['M12 3l8 3v6c0 5-3.5 8-8 9-4.5-1-8-4-8-9V6z', 'M12 8v5M12 16h.01'],
  keyboard: ['M4 6h16a2 2 0 0 1 2 2v8a2 2 0 0 1-2 2H4a2 2 0 0 1-2-2V8a2 2 0 0 1 2-2z', 'M6 10h.01M10 10h.01M14 10h.01M18 10h.01M7 14h10'],
  alert: ['M12 3l10 18H2z', 'M12 10v5M12 18h.01'],
  check: ['M5 12.5l4.5 4.5L19 7'],
  copy: ['M10 8h8a2 2 0 0 1 2 2v8a2 2 0 0 1-2 2h-8a2 2 0 0 1-2-2v-8a2 2 0 0 1 2-2z', 'M16 8V6a2 2 0 0 0-2-2H6a2 2 0 0 0-2 2v8a2 2 0 0 0 2 2h2'],
  info: ['M3 12a9 9 0 1 0 18 0a9 9 0 1 0-18 0', 'M12 11v6M12 7.5h.01'],
  message: ['M4 5h16v11H9l-5 4z', 'M8 9h8M8 12h5'],
  unlock: ['M7 11h10a2 2 0 0 1 2 2v6a2 2 0 0 1-2 2H7a2 2 0 0 1-2-2v-6a2 2 0 0 1 2-2z', 'M8 11V8a4 4 0 0 1 7.6-1.7'],
  bell: ['M6 16v-5a6 6 0 0 1 12 0v5l2 2H4z', 'M10 20.5a2 2 0 0 0 4 0'],
} as const;
type IconName = keyof typeof ICONS;

function icon(name: IconName, size = 18): SVGSVGElement {
  const ns = 'http://www.w3.org/2000/svg';
  const svg = document.createElementNS(ns, 'svg');
  for (const [k, v] of Object.entries({ viewBox: '0 0 24 24', width: String(size), height: String(size), fill: 'none', stroke: 'currentColor', 'stroke-width': '1.8', 'stroke-linecap': 'round', 'stroke-linejoin': 'round', 'aria-hidden': 'true' })) svg.setAttribute(k, v);
  for (const d of ICONS[name]) {
    const p = document.createElementNS(ns, 'path');
    p.setAttribute('d', d);
    svg.appendChild(p);
  }
  return svg;
}

/** The page of one question: a header, a body and a footer with the buttons. */
function frame(o: { icon: IconName; title: string; sub?: string | null; profile?: string | null; danger?: boolean; width: number; form?: boolean }) {
  const card = h(o.form ? 'form' : 'main', { class: `pw${o.danger ? ' danger' : ''}`, 'aria-labelledby': 'pw-title', novalidate: o.form });
  card.dataset.width = String(o.width);
  const head = h(
    'header',
    { class: 'pw-head' },
    h('span', { class: 'pw-ico' }, icon(o.icon, 19)),
    h('div', { class: 'pw-titles' }, h('h1', { id: 'pw-title', text: o.title }), o.sub ? h('small', { text: o.sub }) : null),
    o.profile ? h('span', { class: 'pw-prof', title: t('prompt.profile') }, h('span', { class: 'av', text: o.profile.slice(0, 1).toUpperCase() }), h('span', { class: 'ellipsis', text: o.profile })) : null,
  );
  const body = h('div', { class: 'pw-body' });
  const foot = h('footer', { class: 'pw-foot' });
  card.append(head, body, foot);
  return { card, body, foot };
}

function errorBox(): { el: HTMLElement; set(msg: string | null): void } {
  const text = h('span');
  const el = h('div', { class: 'pw-err hidden', role: 'alert' }, icon('alert', 15), text);
  return {
    el,
    set(msg) {
      text.textContent = msg ?? '';
      el.classList.toggle('hidden', !msg);
    },
  };
}

/** A tick box drawn like the app's (a button, so Space and Enter toggle it). */
function toggle(label: string, onchange: (on: boolean) => void): HTMLButtonElement {
  const b = h('button', { type: 'button', class: 'pw-toggle', 'aria-pressed': 'false' }, h('span', { class: 'check' }), h('span', { text: label }));
  b.onclick = () => {
    const on = b.getAttribute('aria-pressed') !== 'true';
    b.setAttribute('aria-pressed', String(on));
    b.querySelector('.check')!.classList.toggle('on', on);
    onchange(on);
  };
  return b;
}

function button(label: string, cls: string, attrs: Record<string, string | boolean | undefined> = {}, ico?: IconName): HTMLButtonElement {
  return h('button', { type: 'button', class: `btn ${cls}`.trim(), ...attrs }, ico ? icon(ico, 14) : null, h('span', { text: label }));
}

/** "SHA256:" and the hash in groups of four, easier to compare by eye. Copying it still
 *  gives the fingerprint as one word (the gaps are margins, not spaces). */
function fingerprint(fp: string, cls = ''): HTMLElement {
  const code = h('code', { class: `pw-fp selectable ${cls}`.trim() });
  const i = fp.indexOf(':');
  const [prefix, hash] = i > 0 ? [fp.slice(0, i + 1), fp.slice(i + 1)] : ['', fp];
  if (prefix) code.append(h('span', { class: 'pfx', text: prefix }));
  for (const g of hash.match(/.{1,4}/g) ?? []) code.append(h('span', { text: g }));
  return code;
}

function capsHint(): HTMLElement {
  const el = h('span', { class: 'pw-caps hidden', 'aria-live': 'polite' }, icon('alert', 12), t('prompt.capsLock'));
  const check = (e: KeyboardEvent) => el.classList.toggle('hidden', !e.getModifierState?.('CapsLock'));
  window.addEventListener('keydown', check);
  window.addEventListener('keyup', check);
  return el;
}

function strengthMeter(input: HTMLInputElement): HTMLElement {
  const bars = [1, 2, 3, 4].map(() => h('i'));
  const label = h('span', { class: 'hint', 'aria-live': 'polite' });
  const idle = t('prompt.strength.idle');
  const paint = () => {
    const s = strength(input.value);
    bars.forEach((b, n) => (b.className = s.score > n ? `on s${s.score}` : ''));
    label.replaceChildren(...(s.label ? [h('b', { class: `sl s${s.score}`, text: s.label }), s.hint ? ` · ${s.hint}` : ''] : [idle]));
  };
  input.addEventListener('input', paint);
  paint();
  return h('div', { class: 'pw-meter-wrap' }, h('div', { class: 'meter', 'aria-hidden': 'true' }, ...bars), label);
}

// ------------------------------------------------------------------ answering

/** An error from the core in the window's language: by its kind, as in the main window
 *  (lib/api.ts errorMessage); kinds with their own specific text keep it. */
function errorText(e: unknown): string {
  if (!(e && typeof e === 'object' && 'message' in e)) return String(e);
  const err = e as T.WmError;
  const key = `errors.${err.kind}`;
  if (err.kind && has(key)) {
    if (!/\{detail\}/.test(t(key, {}))) return t(key);
    if (err.detail) return t(key, { detail: err.detail });
  }
  return String(err.message);
}

/** Arms the click guard for a question that just appeared. */
function arm() {
  armedAt = performance.now() + GUARD_MS;
  root.classList.add('arming');
  setTimeout(() => root.classList.remove('arming'), GUARD_MS);
}

function armed(e?: Event): boolean {
  if (performance.now() >= armedAt) return true;
  e?.preventDefault();
  return false;
}

/** The safe answer: cancel, Reject, the default choice, "not saved". */
async function answerDefault() {
  if (answered || !view) return;
  answered = true;
  const v = view;
  const args =
    v.type === 'secret'
      ? (['prompt_secret_respond', { promptId, acknowledged: false }] as const)
      : v.type === 'hostKey'
        ? (['prompt_host_key_respond', { promptId, decision: 'reject', confirm: null, acknowledged: false }] as const)
        : v.type === 'choice'
          ? (['prompt_choice_respond', { promptId, choice: v.defaultChoice }] as const)
          : (['auth_prompt_respond', { promptId, answers: null, remember: false }] as const);
  await backend.invoke(args[0], args[1]).catch(() => {});
}

async function cancelAndClose() {
  await answerDefault();
  await backend.close().catch(() => {});
}

/** Sends an answer, then closes the window. On a refusal (the core checks every answer)
 *  the window stays and says why. */
async function send(cmd: string, args: Record<string, unknown>, onError: (msg: string) => void) {
  if (answered) return;
  answered = true;
  try {
    await backend.invoke(cmd, { promptId, ...args });
  } catch (e) {
    answered = false;
    onError(errorText(e));
    void fit();
    return;
  }
  await backend.close().catch(() => {});
}

// ------------------------------------------------------------------ the vault's questions

type FieldSpec = { label: string; role: 'current' | 'new' | 'repeat' | 'key'; big?: boolean };
/** Built when asked (not at import), so the text is in the window's language. */
function vaultSpecs(): Record<T.VaultPromptKind, { icon: IconName; fields: FieldSpec[]; submit: string; busy: string; width: number }> {
  return {
    unlock: { icon: 'lock', fields: [{ label: t('prompt.vault.masterPassword'), role: 'current', big: true }], submit: t('prompt.vault.unlock'), busy: t('prompt.vault.unlocking'), width: 420 },
    confirm: { icon: 'shield', fields: [{ label: t('prompt.vault.masterPassword'), role: 'current', big: true }], submit: t('prompt.vault.confirm'), busy: t('prompt.vault.checking'), width: 420 },
    create: { icon: 'lock', fields: [{ label: t('prompt.vault.masterPassword'), role: 'new' }, { label: t('prompt.vault.repeat'), role: 'repeat' }], submit: t('prompt.vault.create'), busy: t('prompt.vault.creating'), width: 460 },
    change: {
      icon: 'lock',
      fields: [{ label: t('prompt.vault.currentPassword'), role: 'current' }, { label: t('prompt.vault.newPassword'), role: 'new' }, { label: t('prompt.vault.repeatNew'), role: 'repeat' }],
      submit: t('prompt.vault.change'),
      busy: t('prompt.vault.changing'),
      width: 470,
    },
    recover: {
      icon: 'key',
      fields: [{ label: t('prompt.vault.recoveryKey'), role: 'key' }, { label: t('prompt.vault.newMasterPassword'), role: 'new' }, { label: t('prompt.vault.repeat'), role: 'repeat' }],
      submit: t('prompt.vault.recover'),
      busy: t('prompt.vault.recovering'),
      width: 470,
    },
  };
}

/** A field of the core's text in the window's language (see coreText). */
function ct(view: { tr?: T.CoreTexts }, field: string, english: string): string;
function ct(view: { tr?: T.CoreTexts }, field: string, english: string | null): string | null;
function ct(view: { tr?: T.CoreTexts }, field: string, english: string | null): string | null {
  return english === null ? null : coreText(english, view.tr?.[field]);
}

function renderVault(v: T.VaultPrompt): HTMLElement {
  const specs = vaultSpecs();
  const spec = specs[v.kind] ?? specs.unlock;
  const { card, body, foot } = frame({ icon: spec.icon, title: ct(v, 'title', v.title), profile: v.profile, width: spec.width, form: true });
  if (v.message) body.append(h('p', { class: 'pw-msg', text: ct(v, 'message', v.message) }));
  const inputs: HTMLInputElement[] = [];
  const byRole = (r: FieldSpec['role']) => inputs.find((i) => i.dataset.role === r);
  let mismatch: HTMLElement | null = null;
  spec.fields.forEach((f, n) => {
    const id = `f${n}`;
    const key = f.role === 'key';
    const input = h('input', {
      id,
      class: `input${f.big ? ' pw-big' : ''}${key ? ' mono pw-rk' : ''}`,
      type: key ? 'text' : 'password',
      autocomplete: key ? 'off' : f.role === 'current' ? 'current-password' : 'new-password',
      spellcheck: 'false',
      autocapitalize: key ? 'characters' : 'off',
      // New keys have 9 groups (the last one is a checksum); keys made before have 8.
      placeholder: key ? 'XXXX-XXXX-XXXX-XXXX-XXXX-XXXX-XXXX-XXXX-XXXX' : undefined,
    });
    input.dataset.role = f.role;
    inputs.push(input);
    const field = h('div', { class: 'field' }, h('label', { for: id, text: f.label }), input);
    if (f.role === 'new') field.append(strengthMeter(input));
    if (f.role === 'repeat') {
      mismatch = h('span', { class: 'err hidden', text: t('prompt.vault.mismatch') });
      field.append(mismatch);
    }
    body.append(field);
  });
  body.append(capsHint());
  const err = errorBox();
  body.append(err.el);
  err.set(ct(v, 'error', v.error));

  const submit = h('button', { type: 'submit', class: 'btn pri' }, icon(v.kind === 'unlock' || v.kind === 'recover' ? 'unlock' : 'check', 14), h('span', { text: spec.submit }));
  const cancel = button(t('common.actions.cancel'), '');
  cancel.onclick = () => void cancelAndClose();
  // The lock screen's own link sits under this window; the main window then offers the
  // recovery key or starting over.
  if (v.kind === 'unlock') {
    const forgot = button(t('prompt.vault.forgot'), 'ghost pw-link');
    forgot.onclick = (e) => {
      if (!armed(e) || answered) return;
      void send('prompt_forgot_password', {}, (msg) => err.set(msg));
    };
    foot.append(forgot);
  }
  foot.append(h('span', { class: 'grow' }), cancel, submit);

  const valid = () => {
    const cur = byRole('current')?.value ?? '';
    const key = byRole('key')?.value ?? '';
    const next = byRole('new')?.value ?? '';
    const again = byRole('repeat')?.value ?? '';
    const hasNew = !!byRole('new');
    mismatch?.classList.toggle('hidden', !again || again === next);
    if (byRole('current') && !cur) return false;
    if (byRole('key') && !key.trim()) return false;
    if (hasNew && ([...next].length < 8 || next !== again)) return false;
    return true;
  };
  const refreshValid = () => {
    if (!answered) submit.disabled = !valid();
  };
  for (const i of inputs) i.addEventListener('input', refreshValid);
  refreshValid();

  const setBusy = (busy: boolean) => {
    for (const i of inputs) i.disabled = busy;
    cancel.disabled = busy;
    submit.disabled = busy || !valid();
    submit.replaceChildren(busy ? h('span', { class: 'spinner' }) : icon(v.kind === 'unlock' || v.kind === 'recover' ? 'unlock' : 'check', 14), h('span', { text: busy ? spec.busy : spec.submit }));
  };

  card.addEventListener('submit', async (e) => {
    e.preventDefault();
    if (answered || !armed(e) || !valid()) return;
    const values = inputs.map((i) => i.value);
    // Passwords leave the page right away; the recovery key stays for a retry (it is long
    // to type again, and a typo in it is the usual mistake).
    for (const i of inputs) if (i.dataset.role !== 'key') i.value = '';
    answered = true;
    err.set(null);
    setBusy(true);
    try {
      await backend.invoke('auth_prompt_respond', { promptId, answers: values, remember: false });
    } catch (ex) {
      answered = false;
      setBusy(false);
      err.set(errorText(ex));
    }
    // Now the core either closes this window or asks again (see `update`).
  });

  /** The field the error is about (by its key; the English text for a core without
   *  keys), else the first empty one. */
  const focusFirst = (view: T.VaultPrompt) => {
    const error = view.error;
    const key = view.tr?.error?.key ?? '';
    const aboutKey = /recoveryKey/i.test(key) || (!key && !!error && /recovery key/i.test(error));
    const aboutCurrent = /enterCurrent|currentWrong/.test(key) || (!key && !!error && /current/i.test(error));
    const pick = (aboutKey ? byRole('key') : null) ?? (aboutCurrent ? byRole('current') : null) ?? inputs.find((i) => !i.value) ?? inputs[0];
    setTimeout(() => {
      pick?.focus();
      if (pick?.dataset.role === 'key') pick.select();
    }, 30);
  };
  focusFirst(v);

  update = (nv) => {
    if (nv.type !== 'vault' || nv.kind !== v.kind) return false;
    setBusy(false);
    err.set(ct(nv, 'error', nv.error));
    if (nv.error) shake(card);
    refreshValid();
    focusFirst(nv);
    arm();
    void fit();
    return true;
  };
  return card;
}

// ------------------------------------------------------------------ passwords, passphrases, codes

const AUTH_ICON: Record<string, IconName> = { password: 'lock', passphrase: 'key', newPassphrase: 'key', sudo: 'shield', keyboardInteractive: 'keyboard', backupPassword: 'lock' };

function renderAuth(p: T.AuthPrompt): HTMLElement {
  // A keyboard-interactive title already names the account and the server.
  const sub = p.kind === 'keyboardInteractive' ? null : p.user && p.host ? `${p.user} @ ${p.host}` : (p.host ?? p.keyName ?? null);
  const { card, body, foot } = frame({ icon: AUTH_ICON[p.kind] ?? 'lock', title: ct(p, 'title', p.title), sub, width: 440, form: true });
  if (p.instructions) body.append(h('p', { class: 'pw-msg', text: ct(p, 'instructions', p.instructions) }));
  // Whatever the server wrote stays inside this box, marked as its words, never as ours.
  // Keyboard-interactive questions are the server's too (it can label a field "Watermelon
  // master password"), so their fields go in the box, captioned as asked by the server.
  const ki = p.kind === 'keyboardInteractive';
  let fieldHost: HTMLElement = body;
  if (p.serverMessage || ki) {
    const box = h('section', { class: 'pw-server', 'aria-label': t('prompt.auth.serverMessage') }, h('h2', {}, icon('message', 12), t('prompt.auth.serverMessage')));
    if (p.serverMessage) box.append(h('p', { class: 'selectable', text: p.serverMessage }));
    body.append(box);
    if (ki) fieldHost = box;
  }
  const inputs: HTMLInputElement[] = [];
  p.fields.forEach((f, n) => {
    const id = `f${n}`;
    const input = h('input', { id, class: 'input', type: f.echo ? 'text' : 'password', autocomplete: 'off', spellcheck: 'false', autocapitalize: 'off' });
    inputs.push(input);
    // keyboard-interactive labels are the server's: never keyed, shown as they are
    const text = ct(p, `field.${n}`, f.label).replace(/:\s*$/, '');
    const label = ki ? h('label', { for: id, class: 'pw-asked' }, h('span', { class: 'by', text: t('prompt.auth.askedByServer') }), h('span', { class: 'q', text })) : h('label', { for: id, text });
    fieldHost.append(h('div', { class: 'field' }, label, input));
  });
  if (inputs.some((i) => i.type === 'password')) body.append(capsHint());
  let remember = false;
  if (p.canRemember) body.append(toggle(t('prompt.auth.remember'), (on) => (remember = on)));
  const err = errorBox();
  body.append(err.el);
  err.set(ct(p, 'error', p.error));
  const submit = h('button', { type: 'submit', class: 'btn pri' }, h('span', { text: p.kind === 'newPassphrase' ? t('prompt.auth.setPassphrase') : t('common.actions.continue') }));
  const cancel = button(t('common.actions.cancel'), '');
  cancel.onclick = () => void cancelAndClose();
  foot.append(h('span', { class: 'grow' }), cancel, submit);
  // Never send a blank password (a held Enter would, and fail2ban counts it).
  const hidden = inputs.filter((i) => i.type === 'password');
  const ready = () => !hidden.length || hidden.some((i) => i.value !== '');
  const refresh = () => (submit.disabled = !ready());
  for (const i of inputs) i.addEventListener('input', refresh);
  refresh();
  card.addEventListener('submit', (e) => {
    e.preventDefault();
    if (!armed(e) || !ready()) return;
    const values = inputs.map((i) => i.value);
    for (const i of inputs) i.value = '';
    void send('auth_prompt_respond', { answers: values, remember }, (msg) => err.set(msg));
  });
  setTimeout(() => inputs[0]?.focus(), 30);
  return card;
}

function renderText(tv: T.TextView): HTMLElement {
  const { card, body, foot } = frame({ icon: tv.secret ? 'lock' : 'key', title: ct(tv, 'title', tv.title), width: 440, form: true });
  if (tv.message) body.append(h('p', { class: 'pw-msg', text: ct(tv, 'message', tv.message) }));
  const input = h('input', { id: 'f0', class: 'input mono', type: tv.secret ? 'password' : 'text', autocomplete: 'off', spellcheck: 'false', autocapitalize: 'off', placeholder: ct(tv, 'placeholder', tv.placeholder) || undefined });
  body.append(h('div', { class: 'field' }, h('label', { for: 'f0', text: ct(tv, 'label', tv.label) }), input));
  const err = errorBox();
  body.append(err.el);
  const submit = h('button', { type: 'submit', class: 'btn pri', disabled: true }, h('span', { text: t('common.actions.continue') }));
  const cancel = button(t('common.actions.cancel'), '');
  cancel.onclick = () => void cancelAndClose();
  foot.append(h('span', { class: 'grow' }), cancel, submit);
  input.addEventListener('input', () => (submit.disabled = !input.value.trim()));
  card.addEventListener('submit', (e) => {
    e.preventDefault();
    if (!armed(e) || !input.value.trim()) return;
    const value = input.value;
    input.value = '';
    void send('auth_prompt_respond', { answers: [value], remember: false }, (msg) => err.set(msg));
  });
  setTimeout(() => input.focus(), 30);
  return card;
}

// ------------------------------------------------------------------ a secret, shown once

function renderSecret(s: T.SecretShown): HTMLElement {
  const title = ct(s, 'title', s.title);
  const { card, body, foot } = frame({ icon: 'key', title, width: 540 });
  if (s.message) body.append(h('p', { class: 'pw-msg', text: ct(s, 'message', s.message) }));
  const parts = s.secret.split(/[\s-]+/).filter(Boolean);
  const groups = parts.length > 1 ? parts : (s.secret.match(/.{1,4}/g) ?? [s.secret]);
  // Not selectable: a selection copied with Ctrl+C would go through the ordinary clipboard,
  // which clipboard managers keep. Ctrl+C here uses Copy instead.
  const code = h('div', { class: 'pw-code', 'aria-label': title, role: 'group' });
  const n = groups.length;
  code.style.setProperty('--cols', String(n % 4 === 0 ? 4 : n % 3 === 0 ? 3 : Math.min(4, n)));
  for (const g of groups) code.append(h('span', { text: g }));
  body.append(code);

  const hint = h('span', { class: 'hint', text: t('prompt.secret.hint') });
  const copy = button(t('common.actions.copy'), 'sm', {}, 'copy');
  let copiedTimer = 0;
  copy.onclick = async (e) => {
    if (!armed(e)) return;
    try {
      await backend.invoke('prompt_copy_secret', { promptId });
      copy.replaceChildren(icon('check', 13), h('span', { text: t('common.state.copied') }));
      hint.textContent = t('prompt.secret.copiedHint');
      clearTimeout(copiedTimer);
      copiedTimer = window.setTimeout(() => copy.replaceChildren(icon('copy', 13), h('span', { text: t('common.actions.copy') })), 2200);
    } catch (ex) {
      hint.textContent = t('prompt.secret.copyFailed', { error: errorText(ex) });
    }
  };
  body.append(h('div', { class: 'row pw-acts' }, copy, hint));
  window.addEventListener('keydown', (e) => {
    if (view?.type === 'secret' && (e.ctrlKey || e.metaKey) && e.key.toLowerCase() === 'c' && !String(window.getSelection() ?? '')) {
      e.preventDefault();
      copy.click();
    }
  });

  // The QR code is an image: an SVG drawn by the core, shown through <img>, where it can't
  // run anything or load anything.
  if (s.qrSvg) {
    const img = h('img', { alt: t('prompt.secret.qrAlt', { title: title.toLowerCase() }), src: `data:image/svg+xml;charset=utf-8,${encodeURIComponent(s.qrSvg)}` });
    body.append(h('div', { class: 'pw-qr' }, img));
  }

  const done = h('button', { type: 'button', class: 'btn pri', disabled: !!s.ackLabel }, icon('check', 14), h('span', { text: t('common.actions.done') }));
  if (s.ackLabel) body.append(toggle(ct(s, 'ack', s.ackLabel), (on) => (done.disabled = !on)));
  const err = errorBox();
  body.append(err.el);
  done.onclick = (e) => {
    if (!armed(e)) return;
    void send('prompt_secret_respond', { acknowledged: true }, (msg) => err.set(msg));
  };
  foot.append(h('span', { class: 'grow' }), done);
  setTimeout(() => copy.focus(), 30);
  return card;
}

// ------------------------------------------------------------------ host keys

/** "today", "yesterday", "5 days ago", "3 months ago"… in the window's language. */
function ago(ms: number): string {
  const days = Math.floor((Date.now() - ms) / 86_400_000);
  if (days < 1) return fmtRelative(0, 'day');
  if (days < 60) return fmtRelative(-days, 'day');
  const months = Math.round(days / 30);
  return months < 24 ? fmtRelative(-months, 'month') : fmtRelative(-Math.round(days / 365), 'year');
}

function kv(...rows: [string, Node | string][]): HTMLElement {
  const grid = h('div', { class: 'pw-kv' });
  for (const [k, v] of rows) grid.append(h('span', { text: k }), typeof v === 'string' ? h('b', { text: v }) : v);
  return grid;
}

function keyLine(algorithm: string, fp: string, cls = ''): HTMLElement {
  return h('div', { class: `pw-key ${cls}`.trim() }, h('span', { class: 'alg', text: algorithm }), fingerprint(fp));
}

function renderHostKey(p: T.HostKeyPrompt): HTMLElement {
  const target = `${p.host}${p.port !== 22 ? `:${p.port}` : ''}`;
  const err = errorBox();
  const decide = (decision: 'trust' | 'reject' | 'replace', extra: Record<string, unknown> = {}) => (e: Event) => {
    if (!armed(e)) return;
    void send('prompt_host_key_respond', { decision, confirm: null, acknowledged: false, ...extra }, (msg) => err.set(msg));
  };
  const art = p.randomart ? h('pre', { class: 'art pw-art', 'aria-label': t('prompt.hostKey.picture'), text: p.randomart }) : null;

  if (p.kind === 'new') {
    const { card, body, foot } = frame({ icon: 'shield', title: t('prompt.hostKey.first.title'), sub: target, width: 520 });
    body.append(
      h('p', { class: 'pw-msg', text: t('prompt.hostKey.first.message') }),
      kv([t('prompt.hostKey.server'), h('code', { class: 'selectable', text: target })], [t('prompt.hostKey.keyType'), p.algorithm], [t('prompt.hostKey.fingerprint'), fingerprint(p.fingerprint)]),
      art ?? '',
      err.el,
    );
    const reject = button(t('common.actions.cancel'), '');
    const trust = button(t('prompt.hostKey.first.trust'), 'pri', {}, 'check');
    reject.onclick = decide('reject');
    trust.onclick = decide('trust');
    foot.append(h('span', { class: 'grow' }), reject, trust);
    setTimeout(() => reject.focus(), 30);
    return card;
  }

  if (p.kind === 'newType') {
    // Not a first connection: an attacker could offer a key type we haven't saved, so
    // this asks for a deliberate check (enforced by the core too).
    const { card, body, foot } = frame({ icon: 'shieldAlert', title: t('prompt.hostKey.newType.title'), sub: target, width: 560 });
    const known = h('div', { class: 'pw-keys' }, ...(p.known ?? []).map((k) => keyLine(k.algorithm, k.fingerprint)));
    const trust = button(t('prompt.hostKey.newType.trust'), 'pri', { disabled: true }, 'check');
    body.append(
      h('p', { class: 'pw-msg', text: t('prompt.hostKey.newType.message', { target, algorithm: p.algorithm }) }),
      h('div', { class: 'pw-sect' }, h('span', { class: 'label', text: t('prompt.hostKey.saved') }), known),
      h('div', { class: 'pw-sect' }, h('span', { class: 'label', text: t('prompt.hostKey.new') }), keyLine(p.algorithm, p.fingerprint, 'bad')),
      art ?? '',
      toggle(t('prompt.hostKey.newType.compared'), (on) => (trust.disabled = !on)),
      err.el,
    );
    const reject = button(t('common.actions.cancel'), '');
    reject.onclick = decide('reject');
    trust.onclick = decide('trust', { acknowledged: true });
    foot.append(h('span', { class: 'grow' }), reject, trust);
    setTimeout(() => reject.focus(), 30);
    return card;
  }

  // changed: blocked unless the user deliberately replaces it, typing the host name
  const { card, body, foot } = frame({ icon: 'shieldAlert', title: t('prompt.hostKey.changed.title'), sub: t('prompt.hostKey.changed.sub', { target }), danger: true, width: 560 });
  const typed = h('input', { id: 'hk-confirm', class: 'input mono', autocomplete: 'off', spellcheck: 'false', autocapitalize: 'off' });
  const replaceField = h('div', { class: 'field hidden' }, h('label', { for: 'hk-confirm' }, ...tNodes('prompt.hostKey.changed.typeHost', { host: p.host }, { b: 'mono' })), typed);
  body.append(
    h('p', { class: 'pw-msg', text: p.savedAt ? t('prompt.hostKey.changed.message', { target, when: ago(p.savedAt) }) : t('prompt.hostKey.changed.messageNoDate', { target }) }),
    h('div', { class: 'pw-sect' }, h('span', { class: 'label', text: t('prompt.hostKey.saved') }), keyLine(p.savedAlgorithm ?? '', p.savedFingerprint ?? '')),
    h('div', { class: 'pw-sect' }, h('span', { class: 'label', text: t('prompt.hostKey.received') }), keyLine(p.algorithm, p.fingerprint, 'bad')),
    h('div', { class: 'banner warn' }, icon('bell', 15), h('span', { text: t('prompt.hostKey.changed.askAdmin') })),
    replaceField,
    err.el,
  );
  const reveal = button(t('prompt.hostKey.changed.reveal'), 'ghost');
  const replace = button(t('prompt.hostKey.changed.replace'), 'danger', { disabled: true });
  const keep = button(t('prompt.hostKey.changed.keep'), 'pri', {}, 'lock');
  replace.classList.add('hidden');
  const matches = () => typed.value.trim().toLowerCase() === p.host.trim().toLowerCase();
  typed.addEventListener('input', () => (replace.disabled = !matches()));
  typed.addEventListener('keydown', (e) => {
    if (e.key === 'Enter' && matches()) replace.click();
  });
  reveal.onclick = (e) => {
    if (!armed(e)) return;
    reveal.classList.add('hidden');
    replace.classList.remove('hidden');
    replaceField.classList.remove('hidden');
    void fit();
    setTimeout(() => typed.focus(), 30);
  };
  replace.onclick = (e) => {
    if (!matches()) return;
    decide('replace', { confirm: typed.value })(e);
  };
  keep.onclick = decide('reject');
  foot.append(reveal, replace, h('span', { class: 'grow' }), keep);
  setTimeout(() => keep.focus(), 30);
  return card;
}

// ------------------------------------------------------------------ secure choices

function renderChoice(c: T.ChoicePrompt): HTMLElement {
  const { card, body, foot } = frame({ icon: 'shieldAlert', title: ct(c, 'title', c.title), width: 480 });
  const err = errorBox();
  body.append(h('p', { class: 'pw-msg pw-pre selectable', text: ct(c, 'message', c.message) }), err.el);
  let focus: HTMLButtonElement | null = null;
  c.choices.forEach((ch, i) => {
    if (i === 1) foot.append(h('span', { class: 'grow' }));
    const b = button(ct(c, `choice.${ch.id}`, ch.label), `${ch.primary ? 'pri' : ''} ${ch.danger && !ch.primary ? 'danger' : ''}`);
    b.onclick = (e) => {
      if (!armed(e)) return;
      void send('prompt_choice_respond', { choice: ch.id }, (msg) => err.set(msg));
    };
    if (ch.id === c.defaultChoice) focus = b;
    foot.append(b);
  });
  setTimeout(() => (focus ?? foot.querySelector('button'))?.focus(), 30);
  return card;
}

// ------------------------------------------------------------------ the page

/** Fits the window to the question: its width, and the height of what it shows. */
async function fit() {
  const card = root.firstElementChild as HTMLElement | null;
  if (!card) return;
  await new Promise((r) => requestAnimationFrame(r));
  const width = Number(card.dataset.width) || window.innerWidth;
  card.style.minHeight = '0';
  const height = Math.min(Math.max(Math.ceil(card.scrollHeight), 200), Math.floor(screen.availHeight * 0.9));
  card.style.minHeight = '';
  if (Math.abs(height - window.innerHeight) > 4 || Math.abs(width - window.innerWidth) > 4) await backend.setSize(width, height).catch(() => {});
}

function render(v: View) {
  update = null;
  const card =
    v.type === 'vault' ? renderVault(v) : v.type === 'auth' ? renderAuth(v) : v.type === 'text' ? renderText(v) : v.type === 'secret' ? renderSecret(v) : v.type === 'hostKey' ? renderHostKey(v) : renderChoice(v);
  card.dataset.kind = v.type;
  root.replaceChildren(card);
  arm();
  void fit();
}

function gone() {
  view = null;
  root.replaceChildren(h('p', { class: 'pw-gone', text: t('prompt.gone') }));
  setTimeout(() => void backend.close().catch(() => {}), 1500);
}

async function load(again: boolean) {
  let v: View;
  try {
    v = await backend.invoke<View>('prompt_get', { promptId });
  } catch {
    // Asked again but already gone: the core closes this window itself.
    if (!again) gone();
    return;
  }
  view = v;
  answered = false;
  if (again && cancelOnRefresh) {
    await cancelAndClose();
    return;
  }
  if (again && update?.(v)) return;
  render(v);
}

async function start() {
  // The app's language setting ("system", "en" or "es"); fixed for the window's life.
  setLanguage(params.get('lang'));
  applyLook();
  if (isTauri) {
    const { invoke } = await import('@tauri-apps/api/core');
    const { getCurrentWindow } = await import('@tauri-apps/api/window');
    const { LogicalSize } = await import('@tauri-apps/api/dpi');
    const win = getCurrentWindow();
    backend = {
      invoke: (cmd, args) => invoke(cmd, args),
      close: () => win.close(),
      setSize: (w, hgt) => win.setSize(new LogicalSize(w, hgt)),
      onRefresh: (f) => void win.listen('wm-prompt-refresh', () => f()),
      onCloseRequested: (f) => void win.onCloseRequested((e) => f(() => e.preventDefault())),
    };
  } else {
    backend = (await import('./lib/promptDemo')).demoBackend(params.get('demo') ?? 'unlock');
  }
  // Closing the window is the safe answer (cancel, Reject…). While an answer is being
  // checked there is no question to answer: the window stays until the core either closes
  // it or asks again, and then the answer is "cancel".
  backend.onCloseRequested(async (prevent) => {
    if (answered && view?.type === 'vault') {
      prevent();
      cancelOnRefresh = true;
      return;
    }
    await answerDefault();
  });
  backend.onRefresh(() => void load(true));
  window.addEventListener('keydown', (e) => {
    // A secret shown once isn't dismissed by a stray Escape; its window's close button does.
    if (e.key === 'Escape' && view && view.type !== 'secret' && !answered) {
      e.preventDefault();
      void cancelAndClose();
    }
  });
  await load(false);
}

void start();
