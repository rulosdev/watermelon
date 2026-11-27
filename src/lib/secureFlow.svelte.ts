// A conversation in the secure prompt window started from the main window (unlock, create
// the vault, a recovery key, the master password…). The main window never sees what is
// typed there; it only knows that the window is open, can bring it forward, and hears how
// it ended.

import { api } from './api';
import { store } from './state.svelte';

export class SecureFlow<K extends string> {
  /** What is open in the prompt window, if this flow started it. */
  active = $state<K | null>(null);
  private seq = 0;

  /** `kinds`: the prompt kinds (see PromptNotice) this flow's window can show, to find it. */
  constructor(private kinds: readonly string[]) {}

  /**
   * Runs `call`, which resolves when the prompt-window conversation is over. Only the
   * latest run counts: when a newer one has started (the core then cancels the older),
   * the older one's ending is ignored. Resolves with the result, or undefined after an
   * error (`onError` gets it, `cancelled` included).
   */
  async run<T>(what: K, call: () => Promise<T>, onError: (e: unknown) => void): Promise<T | undefined> {
    const my = ++this.seq;
    this.active = what;
    try {
      const r = await call();
      return my === this.seq ? r : undefined;
    } catch (e) {
      if (my === this.seq) onError(e);
      return undefined;
    } finally {
      if (my === this.seq) this.active = null;
    }
  }

  /** Brings the window forward. If its question is gone (the window was lost), starts
   *  over with `restart` after a moment (a wrong password is checked in between). */
  async show(restart: () => void) {
    const my = this.seq;
    const find = () => [...store.securePending].reverse().find((p) => this.kinds.includes(p.kind)) ?? store.securePending.at(-1);
    const tryFocus = async () => {
      const p = find();
      return !!p && (await api.promptFocus(p.promptId).catch(() => false));
    };
    if (await tryFocus()) return;
    await new Promise((r) => setTimeout(r, 1200));
    if (my === this.seq && this.active && !(await tryFocus())) restart();
  }
}
