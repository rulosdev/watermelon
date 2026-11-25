// Motion helpers. Entrances are CSS keyframes (app.css), so they cost nothing to wire up and
// follow the same timing tokens. Exits and layout moves need Svelte, so they live here.
// Everything collapses to zero when motion is reduced (Settings → Appearance, or the OS).

import { flip as svelteFlip } from 'svelte/animate';
import { cubicOut, expoOut } from 'svelte/easing';
import type { AnimationConfig } from 'svelte/animate';
import type { TransitionConfig } from 'svelte/transition';

/** Same values as --t-fast / --t-base / --t-slow in app.css. */
export const T = { fast: 120, base: 180, slow: 260 } as const;

export function reducedMotion(): boolean {
  if (typeof document === 'undefined') return false;
  const m = document.documentElement.dataset.motion;
  if (m) return m === 'reduced';
  return window.matchMedia?.('(prefers-reduced-motion: reduce)').matches ?? false;
}

const ms = (d: number) => (reducedMotion() ? 0 : d);

// Exit transitions run t from 1 to 0. With an "out" easing applied to that, the element
// leaves quickly and the last frames settle, which reads as a clean accelerate-away.

/** Plain fade. */
export function fadeOut(_: Element, { duration = T.fast }: { duration?: number } = {}): TransitionConfig {
  return { duration: ms(duration), easing: cubicOut, css: (t) => `opacity: ${t}` };
}

/** Dialogs: sink back a little while fading. */
export function popOut(_: Element, { duration = T.fast, y = 6, scale = 0.98 }: { duration?: number; y?: number; scale?: number } = {}): TransitionConfig {
  return {
    duration: ms(duration),
    easing: cubicOut,
    css: (t, u) => `opacity: ${t}; transform: translateY(${u * y}px) scale(${1 - u * (1 - scale)})`,
  };
}

/** Panels that came from above (palette, menus): lift back up. */
export function liftOut(_: Element, { duration = T.fast, y = -4, scale = 0.985 }: { duration?: number; y?: number; scale?: number } = {}): TransitionConfig {
  return {
    duration: ms(duration),
    easing: cubicOut,
    css: (t, u) => `opacity: ${t}; transform: translateY(${u * y}px) scale(${1 - u * (1 - scale)})`,
  };
}

/** Side panels and toasts: slide toward their edge. */
export function slideOut(_: Element, { duration = T.base, x = 18 }: { duration?: number; x?: number } = {}): TransitionConfig {
  return { duration: ms(duration), easing: cubicOut, css: (t, u) => `opacity: ${t}; transform: translateX(${u * x}px)` };
}

/** Height reveal for tree branches and expanders, both ways. Opacity trails the height so
 *  content never shows clipped at full strength. */
export function reveal(node: Element, { duration = T.base }: { duration?: number } = {}): TransitionConfig {
  const style = getComputedStyle(node);
  const h = (node as HTMLElement).offsetHeight;
  const pt = parseFloat(style.paddingTop);
  const pb = parseFloat(style.paddingBottom);
  return {
    duration: ms(duration),
    easing: expoOut,
    css: (t) =>
      `overflow: hidden; height: ${t * h}px; padding-top: ${t * pt}px; padding-bottom: ${t * pb}px; opacity: ${Math.min(1, t * 1.6)}`,
  };
}

// Entrances for things inside tabs. Hidden tabs are display:none, and showing one again
// restarts every CSS animation inside it; Svelte intros only run when the element appears.

/** Side panels: come in from the right. */
export function slideIn(_: Element, { duration = T.slow, x = 18 }: { duration?: number; x?: number } = {}): TransitionConfig {
  return { duration: ms(duration), easing: expoOut, css: (t, u) => `opacity: ${t}; transform: translateX(${u * x}px)` };
}

/** List items that just arrived (a new transfer, a finished one moving to history). */
export function riseIn(_: Element, { duration = T.slow, y = 6 }: { duration?: number; y?: number } = {}): TransitionConfig {
  return { duration: ms(duration), easing: expoOut, css: (t, u) => `opacity: ${t}; transform: translateY(${u * y}px)` };
}

/** Floating bars: drop in from above. */
export function dropIn(_: Element, { duration = T.base, y = -6 }: { duration?: number; y?: number } = {}): TransitionConfig {
  return { duration: ms(duration), easing: expoOut, css: (t, u) => `opacity: ${t}; transform: translateY(${u * y}px)` };
}

/** Marks a freshly created tab view for a moment, so its page content gets an entrance
 *  (CSS: .view.fresh .page > *) the first time it shows, and never again on tab switches. */
export function fresh(node: HTMLElement, forMs = 450) {
  node.classList.add('fresh');
  const t = setTimeout(() => node.classList.remove('fresh'), forMs);
  return { destroy: () => clearTimeout(t) };
}

/** Settles new content in place (settings pages, swapped panels). */
export function rise(els: Iterable<Element>, { duration = T.slow, y = 6, stagger = 0 }: { duration?: number; y?: number; stagger?: number } = {}): void {
  if (reducedMotion()) return;
  let i = 0;
  for (const el of els) {
    el.animate([{ opacity: 0, transform: `translateY(${y}px)` }, { opacity: 1, transform: 'none' }], {
      duration,
      delay: i++ * stagger,
      easing: 'cubic-bezier(0.16, 1, 0.3, 1)',
      fill: 'backwards',
    });
  }
}

/** Reordering inside keyed lists (tabs, toasts). */
export function flip(node: Element, fromTo: { from: DOMRect; to: DOMRect }, { duration = T.slow }: { duration?: number } = {}): AnimationConfig {
  return svelteFlip(node, fromTo, { duration: ms(duration), easing: expoOut });
}

/** A short horizontal shake, for a rejected password. */
export function shake(el: Element | null | undefined): void {
  if (!el || reducedMotion() || !('animate' in el)) return;
  el.animate(
    [
      { transform: 'translateX(0)' },
      { transform: 'translateX(-7px)' },
      { transform: 'translateX(6px)' },
      { transform: 'translateX(-4px)' },
      { transform: 'translateX(2px)' },
      { transform: 'translateX(0)' },
    ],
    { duration: 380, easing: 'cubic-bezier(0.36, 0.07, 0.19, 0.97)' },
  );
}
