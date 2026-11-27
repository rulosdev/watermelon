// Sample prompts for previewing the secure prompt window in a plain browser (vite dev):
// /prompt.html#demo=unlock, …=create, …=change, …=recover, …=confirm, …=secret, …=text,
// …=password, …=keyboardInteractive, …=hostKeyNew, …=hostKeyNewType, …=hostKeyChanged,
// …=choice. Answers are logged to the console. Never loaded inside the desktop app.

import type * as T from './types';
import type { PromptBackend } from '../prompt';

const art = '+--[ED25519 256]--+\n|        .o+=*o   |\n|       . oo*.o   |\n|        +.=.+ .  |\n|       o =.= o   |\n|        S.+ * .  |\n|         o.O = . |\n|          =E* +  |\n|         .o=o+.  |\n|          .o*+   |\n+----[SHA256]-----+';
const fp = 'SHA256:pX9aK3dN7wQe2LrT5yUv8bHn1mZc4sFg6jDk0oPiRtE';

function sample(name: string): T.PromptView {
  const id = 'demo';
  const vault = (kind: T.VaultPromptKind, title: string, message: string): T.PromptView => ({ type: 'vault', promptId: id, kind, title, message, profile: 'Personal', error: null });
  const hostKey = (kind: T.HostKeyPrompt['kind']): T.PromptView => ({
    type: 'hostKey',
    promptId: id,
    hostId: null,
    host: 'build.example.org',
    port: 22,
    algorithm: kind === 'changed' ? 'ecdsa-sha2-nistp256' : 'ssh-ed25519',
    fingerprint: fp,
    randomart: art,
    kind,
    known: kind === 'newType' ? [{ algorithm: 'ecdsa-sha2-nistp256', fingerprint: 'SHA256:7Hq2LmZ0c9VbTnR3wXyA5kPfE8sDg1uJo4iQ6hWtYcM' }] : [],
    savedAlgorithm: kind === 'changed' ? 'ssh-ed25519' : null,
    savedFingerprint: kind === 'changed' ? 'SHA256:7Hq2LmZ0c9VbTnR3wXyA5kPfE8sDg1uJo4iQ6hWtYcM' : null,
    savedAt: kind === 'changed' ? Date.now() - 86400000 * 260 : null,
  });
  const auth = (kind: T.AuthPrompt['kind'], serverMessage: string | null): T.PromptView => ({
    type: 'auth',
    promptId: id,
    kind,
    title: kind === 'keyboardInteractive' ? 'prod-api-01 (deploy@10.0.4.11:22) asks' : 'Password for prod-api-01',
    host: '10.0.4.11',
    user: 'deploy',
    keyName: null,
    instructions: '',
    fields: kind === 'keyboardInteractive' ? [{ label: 'Verification code:', echo: true }] : [{ label: 'Password', echo: false }],
    canRemember: kind === 'password',
    error: null,
    serverMessage,
  });
  switch (name) {
    case 'create':
      return vault('create', 'Create your master password', 'It encrypts your vault on this computer. Nobody can reset it for you, so pick one you will remember.');
    case 'change':
      return vault('change', 'Change the master password', 'From now on the vault opens with the new password. If you forget it, only a recovery key gets you back in.');
    case 'recover':
      return vault('recover', 'Use your recovery key', 'Type the recovery key you saved, then choose a new master password.');
    case 'confirm':
      return vault('confirm', 'Confirm with your master password', 'Save the private key “deploy” to a file.');
    case 'secret':
      return { type: 'secret', promptId: id, title: 'Your recovery key', message: 'If you forget the master password, this key opens the vault and lets you set a new one. It is shown only now, and anyone who has it can open the vault: keep it in a password manager or on paper, away from this computer. It takes effect when you press Done.', secret: 'K7Q2-M4XD-9TRB-WPZ3-H6FN-2CJV-8YAE-5GSD-R4TW', qrSvg: null, ackLabel: 'I saved my recovery key somewhere safe' };
    case 'text':
      return { type: 'text', promptId: id, title: 'Join a sync group', message: 'Type the pairing code shown on your other device.', label: 'Pairing code', placeholder: 'XXXX-XXXX-XXXX-XXXX', secret: false };
    case 'password':
      return auth('password', null);
    case 'keyboardInteractive':
      return auth('keyboardInteractive', 'Duo two-factor login\n\nEnter a passcode or select one of the following options:\n 1. Duo Push to XXX-XXX-1234\n 2. SMS passcodes to XXX-XXX-1234');
    case 'hostKeyNew':
      return hostKey('new');
    case 'hostKeyNewType':
      return hostKey('newType');
    case 'hostKeyChanged':
      return hostKey('changed');
    case 'choice':
      return { type: 'choice', promptId: id, title: 'Allow agent use?', message: 'prod-api-01 wants to sign with your key “deploy” (SHA256:pX9aK3dN…) to log in somewhere else.\n\nOnly allow this if you started that login.', choices: [{ id: 'deny', label: 'Deny', primary: false, danger: false }, { id: 'ten', label: 'Allow for 10 minutes', primary: false, danger: false }, { id: 'once', label: 'Allow once', primary: true, danger: false }], defaultChoice: 'deny', secure: true };
    default:
      return vault('unlock', 'Unlock Watermelon', 'Enter your master password to open the vault.');
  }
}

/** Answers like the core would: a vault prompt refuses the first answer once, to show the
 *  error and the shake. */
export function demoBackend(name: string): PromptBackend {
  let view = sample(name);
  let refused = false;
  let refresh: () => void = () => {};
  // What the core does with an accepted answer: it closes the window.
  const closed = () => {
    document.getElementById('prompt')!.replaceChildren(Object.assign(document.createElement('p'), { className: 'pw-gone', textContent: 'The window would close now. Reload to see it again.' }));
  };
  return {
    async invoke<R>(cmd: string, args: Record<string, unknown>): Promise<R> {
      console.info('[prompt demo]', cmd, cmd === 'prompt_get' ? '' : args);
      if (cmd === 'prompt_get') return view as R;
      if (cmd === 'auth_prompt_respond' && view.type === 'vault' && args.answers && !refused) {
        refused = true;
        setTimeout(() => {
          view = { ...view, error: view.type === 'vault' && view.kind === 'recover' ? "That recovery key doesn't open this vault." : 'Wrong master password. Try again.' } as T.PromptView;
          refresh();
        }, 700);
        return undefined as R;
      }
      if (cmd === 'prompt_host_key_respond' && args.decision === 'replace' && view.type === 'hostKey' && String(args.confirm ?? '').trim().toLowerCase() !== view.host) {
        throw { kind: 'invalid', message: 'Type the host name exactly to replace its key' };
      }
      if (cmd !== 'prompt_copy_secret') setTimeout(closed, 500);
      return undefined as R;
    },
    async close() {
      closed();
    },
    async setSize() {},
    onRefresh(f) {
      refresh = f;
    },
    onCloseRequested() {},
  };
}
