// The card a sender line opens: what the thing is, when, what it was told to do, and the buttons
// for it. Hover shows it and a click keeps it open. It is no modal: no focus trap, no backdrop —
// Escape, a click away from the lines, or the pointer leaving (while not pinned) closes it.
//
// One card at a time: whichever line was hovered or clicked last owns it, so a card never stacks
// on another and moving from one line to the next replaces it.

import { Fragment, useCallback, useEffect, useLayoutEffect, useRef, useState, useSyncExternalStore, type ReactNode } from 'react';
import { createPortal } from 'react-dom';
import { useLayer } from '../ui/hooks.ts';
import { layoutSize, placeBelow, type Rect } from '../ui/place.ts';

/** The waits, as the timeline's preview card uses them: a short hover opens, a short leave closes. */
const OPEN_MS = 220;
const CLOSE_MS = 180;

export interface LineCardState {
  /** The line that owns the card (its row's id), so a replacement tells the old one apart. */
  key: string;
  /** The line's box when the card opened, in window coordinates. */
  anchor: Rect;
  /** A click pinned it: it stays until Escape, a click away, or its own button. */
  pinned: boolean;
}

let current: LineCardState | null = null;
const listeners = new Set<() => void>();
const emit = (): void => {
  for (const l of [...listeners]) l();
};

/** Open or replace the card. A hover previews it; a click pins it. Hovering a line whose card is
 *  already pinned keeps the pin. */
export function showCard(key: string, anchor: Rect, pinned: boolean): void {
  if (current?.key === key && current.pinned) return;
  current = { key, anchor, pinned };
  emit();
}

/** Close the card, unless another line has replaced it. `onLeave` is the pointer merely leaving:
 *  a pinned card stays until Escape, a click away or its own button. */
export function hideCard(key: string, onLeave = false): void {
  if (current?.key !== key) return;
  if (onLeave && current.pinned) return;
  current = null;
  emit();
}

/** This line's view of the one card: its state while this line owns it, null otherwise. */
export function useOpenCard(key: string): LineCardState | null {
  return useSyncExternalStore(
    (l) => {
      listeners.add(l);
      return () => {
        listeners.delete(l);
      };
    },
    () => (current?.key === key ? current : null),
  );
}

export const rectOf = (el: HTMLElement): Rect => {
  const r = el.getBoundingClientRect();
  return { left: r.left, top: r.top, width: r.width, height: r.height };
};

/** One line's card controls: hover to preview, click to pin, and the timers that keep a moving
 *  pointer from flicking the card shut. The card closes when the line unmounts, too. */
export function useLineCard(key: string) {
  const card = useOpenCard(key);
  const timer = useRef(0);
  const hover = useCallback(
    (rect: Rect) => {
      window.clearTimeout(timer.current);
      timer.current = window.setTimeout(() => showCard(key, rect, false), OPEN_MS);
    },
    [key],
  );
  const leave = useCallback(() => {
    window.clearTimeout(timer.current);
    timer.current = window.setTimeout(() => hideCard(key, true), CLOSE_MS);
  }, [key]);
  const pin = useCallback(
    (rect: Rect) => {
      window.clearTimeout(timer.current);
      showCard(key, rect, true);
    },
    [key],
  );
  const dismiss = useCallback(() => {
    window.clearTimeout(timer.current);
    hideCard(key);
  }, [key]);
  /** The card's own pointer entering: cancels a pending close. */
  const hold = useCallback(() => window.clearTimeout(timer.current), []);
  useEffect(
    () => () => {
      window.clearTimeout(timer.current);
      hideCard(key);
    },
    [key],
  );
  return { card, hover, leave, pin, dismiss, hold };
}

export function SenderCard({ anchor, onHold, onLeave, onDismiss, testId, title, subtitle, footer, children }: {
  anchor: Rect;
  /** The pointer entered the card: cancel a pending close. */
  onHold: () => void;
  /** The pointer left the card: close it unless pinned. */
  onLeave: () => void;
  onDismiss: () => void;
  testId: string;
  title: string;
  /** A muted line under the title (where a message was sent from). */
  subtitle?: ReactNode;
  footer?: ReactNode;
  children: ReactNode;
}) {
  const panel = useRef<HTMLDivElement>(null);
  const [pos, setPos] = useState<{ left: number; top: number } | null>(null);
  useLayoutEffect(() => {
    const el = panel.current;
    if (!el) return;
    setPos(placeBelow(anchor, layoutSize(el), { width: innerWidth, height: innerHeight }));
  }, [anchor]);
  // Escape comes through the one layer stack, as every surface it can close does.
  useLayer('popover', true, onDismiss);
  useEffect(() => {
    const down = (e: MouseEvent) => {
      const t = e.target as Element;
      // A click on the card itself, or on a line that owns a card, is that line's business: it
      // pins its own card (replacing this one) or opens what it opens. Everywhere else closes
      // this one.
      if (panel.current?.contains(t) || t.closest?.('.sender-line[data-card="true"], .helm-line[data-card="true"]')) return;
      onDismiss();
    };
    document.addEventListener('mousedown', down);
    return () => document.removeEventListener('mousedown', down);
  }, [onDismiss]);
  return createPortal(
    <div
      ref={panel}
      className="sender-card"
      data-testid={testId}
      role="dialog"
      aria-label={title}
      style={{ left: pos?.left ?? anchor.left, top: pos?.top ?? anchor.top + anchor.height + 6, visibility: pos ? 'visible' : 'hidden' }}
      onMouseEnter={onHold}
      onMouseLeave={onLeave}
    >
      <header className="sender-card-head">
        <h2>{title}</h2>
        {subtitle && <div className="sender-card-sub">{subtitle}</div>}
      </header>
      <div className="sender-card-body">{children}</div>
      {footer && <footer className="sender-card-foot">{footer}</footer>}
    </div>,
    document.body,
  );
}

/** The label-and-value lines of a card. */
export function FactList({ facts }: { facts: [string, ReactNode][] }) {
  return (
    <dl className="card-facts">
      {facts.map(([k, v]) => (
        <Fragment key={k}>
          <dt>{k}</dt>
          <dd>{v}</dd>
        </Fragment>
      ))}
    </dl>
  );
}