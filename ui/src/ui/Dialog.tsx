// Dialogs: the centred dialog and the anchored (popover-form) dialog.
//
// - Focus: on open it goes to the first [autofocus] element, else the first field, else the first
//   button; Tab is trapped; on close focus returns to what had it before.
// - Escape comes through the layer stack (kind "dialog"); a busy dialog ignores Escape and the
//   backdrop.
// - A press directly on the backdrop dismisses.

import { useEffect, useLayoutEffect, useRef, useState, type ReactNode } from 'react';
import { createPortal } from 'react-dom';
import { Icon } from './controls.tsx';
import { useLayer } from './hooks.ts';
import { firstFocusTarget, layoutSize, placeBelow, type Rect } from './place.ts';

const FOCUSABLE =
  'button:not([disabled]), input:not([disabled]), select:not([disabled]), textarea:not([disabled]), [href], [tabindex]:not([tabindex="-1"])';

/** `ready` is false while the dialog is still hidden awaiting its position: a hidden element cannot take focus. */
function useFocusTrap(panel: React.RefObject<HTMLElement | null>, ready = true) {
  useEffect(() => {
    if (!ready) return;
    const before = document.activeElement as HTMLElement | null;
    const el = panel.current;
    firstFocusTarget<HTMLElement>(el, FOCUSABLE)?.focus();
    const onKey = (e: KeyboardEvent) => {
      if (e.key !== 'Tab' || !el) return;
      // The rows of a listbox are not Tab stops: the combobox input moves through them with the
      // arrow keys, and a palette can hold many rows (search, go to file).
      const items = [...el.querySelectorAll<HTMLElement>(FOCUSABLE)].filter((x) => x.offsetParent !== null && !x.closest('[role="listbox"]'));
      if (items.length === 0) return;
      const i = items.indexOf(document.activeElement as HTMLElement);
      const next = e.shiftKey ? (i <= 0 ? items.length - 1 : i - 1) : i === items.length - 1 ? 0 : i + 1;
      e.preventDefault();
      items[next]?.focus();
    };
    el?.addEventListener('keydown', onKey);
    return () => {
      el?.removeEventListener('keydown', onKey);
      if (before && document.contains(before)) before.focus();
    };
  }, [panel, ready]);
}

export interface DialogProps {
  title: string;
  onClose: () => void;
  /** 620 px instead of 430 px. */
  wide?: boolean;
  /** The search and go-to-file look: 640 wide, 72 px from the top. */
  palette?: boolean;
  /** While busy, Escape and the backdrop do nothing. */
  busy?: boolean;
  intro?: ReactNode;
  footer?: ReactNode;
  headerActions?: ReactNode;
  /** Give the body the same side inset as the header and footer (for a dialog whose content has none of its own). */
  padded?: boolean;
  testId?: string;
  /** Extra classes on the dialog panel, for a dialog that sizes itself (an image viewer). */
  className?: string;
  /** Keys pressed anywhere in the dialog (for in-dialog navigation such as stepping through images). */
  onKeyDown?: (e: React.KeyboardEvent<HTMLDivElement>) => void;
  children?: ReactNode;
}

export function Dialog({ title, onClose, wide, palette, busy, intro, footer, headerActions, padded, testId, className, onKeyDown, children }: DialogProps) {
  const panel = useRef<HTMLDivElement>(null);
  useFocusTrap(panel);
  useLayer('dialog', true, () => {
    if (busy) return true; // swallowed: a busy dialog ignores Escape
    onClose();
  });
  return createPortal(
    <div
      className={`ui-backdrop${palette ? ' palette' : ''}`}
      onMouseDown={(e) => {
        if (e.target === e.currentTarget && !busy) onClose();
      }}
    >
      <div
        ref={panel}
        className={`ui-dialog${wide ? ' wide' : ''}${palette ? ' palette' : ''}${className ? ` ${className}` : ''}`}
        role="dialog"
        aria-modal="true"
        aria-label={title}
        aria-busy={busy || undefined}
        data-testid={testId}
        onKeyDown={onKeyDown}
      >
        <header className="ui-dialog-head">
          <h2>{title}</h2>
          <div className="ui-dialog-head-actions">
            {headerActions}
            <button type="button" className="ui-btn ui-btn-icon" aria-label="Close dialog" title="Close" onClick={onClose} disabled={busy}>
              <Icon name="x" size={17} />
            </button>
          </div>
        </header>
        {intro && <div className="ui-dialog-intro">{intro}</div>}
        <div className={`ui-dialog-body${padded ? ' padded' : ''}`}>{children}</div>
        {footer && <footer className="ui-dialog-foot">{footer}</footer>}
      </div>
    </div>,
    document.body,
  );
}

export interface AnchoredDialogProps extends Omit<DialogProps, 'wide'> {
  /** The control it opens from (or the context menu it replaces). */
  anchor: Rect;
}

/** The anchored form: 344 px, no visible backdrop, placed by its trigger. */
export function AnchoredDialog({ title, onClose, busy, anchor, intro, footer, testId, children }: AnchoredDialogProps) {
  const panel = useRef<HTMLDivElement>(null);
  const [pos, setPos] = useState<{ left: number; top: number } | null>(null);
  useFocusTrap(panel, pos !== null);
  useLayer('dialog', true, () => {
    if (busy) return true;
    onClose();
  });
  useLayoutEffect(() => {
    const el = panel.current;
    if (!el) return;
    setPos(placeBelow(anchor, layoutSize(el), { width: innerWidth, height: innerHeight }));
  }, [anchor]);
  return createPortal(
    <div
      className="ui-backdrop clear"
      onMouseDown={(e) => {
        if (e.target === e.currentTarget && !busy) onClose();
      }}
    >
      <div
        ref={panel}
        className="ui-dialog anchored"
        role="dialog"
        aria-modal="true"
        aria-label={title}
        data-testid={testId}
        style={{ left: pos?.left ?? anchor.left, top: pos?.top ?? anchor.top + anchor.height + 6, visibility: pos ? 'visible' : 'hidden' }}
      >
        <header className="ui-dialog-head">
          <h2>{title}</h2>
        </header>
        {intro && <div className="ui-dialog-intro">{intro}</div>}
        <div className="ui-dialog-body padded">{children}</div>
        {footer && <footer className="ui-dialog-foot end">{footer}</footer>}
      </div>
    </div>,
    document.body,
  );
}
