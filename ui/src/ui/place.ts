// Placement for anchored surfaces. Pure, so it is tested.

export interface Rect {
  left: number;
  top: number;
  width: number;
  height: number;
}

export interface Placed {
  left: number;
  top: number;
  /** True when it flipped above the anchor. */
  above: boolean;
}

const MARGIN = 8;

/**
 * Viewport-space measurements (getBoundingClientRect, clientX, innerWidth) are in the CSS pixels a
 * fixed element's left and top are written in: Settings → General → Zoom zooms the web view itself
 * (`window_zoom`), not the page, so no compensation is needed.
 */

/**
 * A surface's own size for placing it: its layout box in CSS pixels. Unlike getBoundingClientRect
 * this ignores the entrance animation's scale (a menu opening at 95% x 90% would otherwise measure
 * small and fail to flip at the window edge).
 */
export function layoutSize(el: HTMLElement): { width: number; height: number } {
  return { width: el.offsetWidth, height: el.offsetHeight };
}

/**
 * Below the anchor's left edge with `gap` px; flip above when it would overflow the bottom and
 * fits above; clamp 8 px from the window sides (and top/bottom as a last resort).
 */
export function placeBelow(anchor: Rect, size: { width: number; height: number }, viewport: { width: number; height: number }, gap = 6): Placed {
  let top = anchor.top + anchor.height + gap;
  let above = false;
  if (top + size.height > viewport.height - MARGIN && anchor.top - gap - size.height >= MARGIN) {
    top = anchor.top - gap - size.height;
    above = true;
  }
  top = Math.max(MARGIN, Math.min(top, viewport.height - MARGIN - size.height));
  const left = Math.max(MARGIN, Math.min(anchor.left, viewport.width - MARGIN - size.width));
  return { left, top, above };
}

/** A context menu at a point: flips left/up when it would leave the window. */
export function placeAtPoint(x: number, y: number, size: { width: number; height: number }, viewport: { width: number; height: number }): Placed {
  let left = x;
  let top = y;
  if (left + size.width > viewport.width - MARGIN) left = Math.max(MARGIN, x - size.width);
  let above = false;
  if (top + size.height > viewport.height - MARGIN) {
    top = Math.max(MARGIN, y - size.height);
    above = true;
  }
  return { left, top, above };
}

/** The part of an element the focus rule needs, so the rule is testable without a DOM. */
export interface FocusRoot<T> {
  querySelector(selector: string): T | null;
}

/** Where focus lands when a dialog opens: its [autofocus] element, else the first field, else the first focusable control. */
export function firstFocusTarget<T>(root: FocusRoot<T> | null | undefined, focusable: string): T | null {
  if (!root) return null;
  return (
    root.querySelector('[autofocus], [data-autofocus]') ??
    root.querySelector('input:not([disabled]), select, textarea') ??
    root.querySelector(focusable)
  );
}

/** Next enabled index for arrow-key navigation in a list, wrapping. -1 when none is enabled. */
export function nextIndex(current: number, step: 1 | -1, disabled: boolean[]): number {
  const n = disabled.length;
  if (n === 0) return -1;
  for (let k = 1; k <= n; k++) {
    const i = (((current + step * k) % n) + n) % n;
    if (!disabled[i]) return i;
  }
  return -1;
}

/**
 * A menu's items as the runs it draws. A heading opens a group of the items under it, up to the next
 * heading, and is not an item itself; what comes before any heading is a plain run. `i` is the
 * item's place in the whole list, which the arrow keys go by.
 */
export function menuRuns<T extends { heading?: string }>(items: readonly T[]): { head?: T; items: { it: T; i: number }[] }[] {
  const runs: { head?: T; items: { it: T; i: number }[] }[] = [];
  items.forEach((it, i) => {
    if (it.heading !== undefined) runs.push({ head: it, items: [] });
    else if (runs.length === 0) runs.push({ items: [{ it, i }] });
    else runs[runs.length - 1]!.items.push({ it, i });
  });
  return runs;
}
