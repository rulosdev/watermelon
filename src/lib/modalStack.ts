// Stack of open dialogs, so Escape only closes the topmost one and global shortcuts stay
// quiet while one is open. A dialog inside a hidden tab (display:none) doesn't count: it
// can't be seen or answered until its tab is shown again.

interface Entry {
  id: number;
  /** The dialog's root element, when it lives inside a tab that can be hidden. */
  el?: () => HTMLElement | null | undefined;
}

let seq = 0;
const stack: Entry[] = [];

function shown(e: Entry): boolean {
  if (!e.el) return true;
  const el = e.el();
  return !el || el.getClientRects().length > 0;
}

export function pushModal(el?: () => HTMLElement | null | undefined): number {
  const id = ++seq;
  stack.push({ id, el });
  return id;
}

export function popModal(id: number): void {
  const i = stack.findIndex((e) => e.id === id);
  if (i >= 0) stack.splice(i, 1);
}

export function isTopModal(id: number): boolean {
  const visible = stack.filter(shown);
  return visible[visible.length - 1]?.id === id;
}

/** Any dialog open where the user can see it? */
export function anyModalOpen(): boolean {
  return stack.some(shown);
}
