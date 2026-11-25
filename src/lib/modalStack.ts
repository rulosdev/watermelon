// Stack of open dialogs, so Escape only closes the topmost one.
let seq = 0;
const stack: number[] = [];

export function pushModal(): number {
  const id = ++seq;
  stack.push(id);
  return id;
}

export function popModal(id: number): void {
  const i = stack.lastIndexOf(id);
  if (i >= 0) stack.splice(i, 1);
}

export function isTopModal(id: number): boolean {
  return stack[stack.length - 1] === id;
}
