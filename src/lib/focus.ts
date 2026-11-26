// Dialog focus: on open, focus what the user will most likely use; keep Tab inside the
// dialog; on close, give focus back to what had it (a terminal, a file list row…).

const FOCUSABLE = 'a[href],button:not([disabled]),input:not([disabled]):not([type="hidden"]),select:not([disabled]),textarea:not([disabled]),[tabindex]:not([tabindex="-1"])';

function visible(el: HTMLElement): boolean {
  return !!(el.offsetWidth || el.offsetHeight || el.getClientRects().length);
}

export function trapFocus(node: HTMLElement, opts: { initial?: string | null } = {}) {
  const previous = document.activeElement instanceof HTMLElement ? document.activeElement : null;
  const focusables = () => [...node.querySelectorAll<HTMLElement>(FOCUSABLE)].filter(visible);

  // After the dialog's own code had a chance to focus something (many focus an input
  // with a short timeout), fill in only if focus is still outside.
  const timer = setTimeout(() => {
    if (node.contains(document.activeElement)) return;
    // Never a primary button by default: Enter must not confirm a delete, a paste or a
    // clipboard write by accident. Without a field, the dialog itself takes focus.
    const pick =
      (opts.initial ? node.querySelector<HTMLElement>(opts.initial) : null) ??
      node.querySelector<HTMLElement>('[autofocus], input:not([disabled]):not([type="hidden"]):not([type="checkbox"]), textarea:not([disabled])') ??
      null;
    if (pick) pick.focus();
    else {
      node.tabIndex = -1;
      node.style.outline = 'none';
      node.focus();
    }
  }, 90);

  function onKey(e: KeyboardEvent) {
    if (e.key !== 'Tab') return;
    const list = focusables();
    if (!list.length) return;
    const first = list[0];
    const last = list[list.length - 1];
    const at = document.activeElement;
    if (e.shiftKey && (at === first || !node.contains(at))) {
      last.focus();
      e.preventDefault();
    } else if (!e.shiftKey && (at === last || !node.contains(at))) {
      first.focus();
      e.preventDefault();
    }
  }
  node.addEventListener('keydown', onKey);

  return {
    destroy() {
      clearTimeout(timer);
      node.removeEventListener('keydown', onKey);
      // give focus back unless the user already moved it somewhere meaningful
      if (previous && previous.isConnected) {
        setTimeout(() => {
          const now = document.activeElement;
          if (!now || now === document.body || !now.isConnected) previous.focus({ preventScroll: true });
        }, 0);
      }
    },
  };
}
