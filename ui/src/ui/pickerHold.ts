// Where a picker whose sections fold sits while it changes height. Pure, so it is tested without a
// window; Picker.tsx measures and applies it.
//
// The popover is only as tall as its rows, so opening or closing a section changes its height. It
// stays on the side of its control it opened on, inside a band of the window. What moves is chosen
// so the heading under the pointer stays there: the list scrolls when it can, and otherwise the
// popover itself moves, which may leave a gap between it and its control. Where neither has the
// room (the lowest section opening in a popover that already touches the control under it), the
// heading moves by the least the new rows need.

import type { Rect } from './place.ts';

/** The part of the window a folding popover may use: beside its control, on one side of it. */
export interface Band {
  above: boolean;
  /** The highest its top edge may be, and the lowest its bottom edge may be. */
  lo: number;
  hi: number;
}

const MARGIN = 8;

/**
 * The side a folding popover opens on, kept for as long as it is open: below its control when it
 * fits there with every section open (`full` is that height), else the side with more room.
 */
export function foldBand(anchor: Rect, full: number, viewportHeight: number, gap = 4): Band {
  const below = { above: false, lo: anchor.top + anchor.height + gap, hi: viewportHeight - MARGIN };
  const above = { above: true, lo: MARGIN, hi: anchor.top - gap };
  const room = below.hi - below.lo;
  return full > room && above.hi - above.lo > room ? above : below;
}

/**
 * Whether the pointer still rests on the heading it clicked: inside the box that heading filled, or
 * within a few pixels of the click (which may have been on the box's edge). A hand drifts that much
 * between two clicks, and where the heading had to move, a row now lies under it.
 */
export function restsOn(box: Rect, click: { x: number; y: number }, at: { x: number; y: number }, slack = 3): boolean {
  const inBox = at.x >= box.left && at.x <= box.left + box.width && at.y >= box.top && at.y <= box.top + box.height;
  return inBox || (Math.abs(at.x - click.x) <= slack && Math.abs(at.y - click.y) <= slack);
}

export interface Held {
  /** The space between the popover and its control, beyond the usual few pixels. */
  gap: number;
  /** The list's scroll position. */
  scroll: number;
}

const clamp = (n: number, lo: number, hi: number) => Math.min(Math.max(n, lo), Math.max(lo, hi));

/**
 * The gap and scroll that keep a heading at `at` on screen after the popover changed height, or
 * come as near as the band allows. `headTop` is where the heading sits from the popover's top edge
 * with the list scrolled to its start. With nothing to hold (`at` null) the popover returns to its
 * control and the scroll stays.
 */
export function holdHeading(
  band: Band,
  now: Held & { height: number; maxScroll: number; headTop: number; at: number | null },
): Held {
  const { height, maxScroll, headTop, at } = now;
  const scroll = clamp(now.scroll, 0, maxScroll);
  if (at === null) return { gap: 0, scroll };
  const spare = Math.max(0, band.hi - band.lo - height);
  const gap = clamp(now.gap, 0, spare);
  const top = band.above ? band.hi - gap - height : band.lo + gap;
  const scrolled = clamp(top + headTop - at, 0, maxScroll);
  // How far below its place the heading still is: the popover moves up by that much.
  const off = top + headTop - scrolled - at;
  // Sizes are whole pixels while positions are not: less than one is not a move.
  if (Math.abs(off) < 1) return { gap, scroll: scrolled };
  return { gap: clamp(band.above ? gap + off : gap - off, 0, spare), scroll: scrolled };
}
