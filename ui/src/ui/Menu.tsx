// The context menu: a transparent dismiss layer, then the menu at the
// pointer (or under a trigger). Arrow keys move, Enter or Space chooses, Escape closes through the
// layer stack (kind "menu"). One submenu level opens on hover or ArrowRight.
// Dismissal is grammar, not decoration: any press outside the menu closes it through native
// capture-phase listeners — before anything else can act and whatever else stops along the way —
// so a menu can never sit open after its first outside press; Escape closes it through the layer
// stack; losing window focus closes it too, so one can never float over unrelated work. The
// full-screen transparent layer sits under the menu while it is open so the press starts there —
// over a dialog it also keeps the dialog behind from taking the press at all.

import { Fragment, useEffect, useId, useLayoutEffect, useRef, useState, type ReactNode } from 'react';
import { createPortal } from 'react-dom';
import { Icon } from './controls.tsx';
import { useLayer } from './hooks.ts';
import { keys } from './keys.ts';
import { layoutSize, menuRuns, nextIndex, placeAtPoint } from './place.ts';

export interface MenuItem {
  id: string;
  /** The item's words; a heading carries them in `heading` instead. */
  label?: ReactNode;
  icon?: ReactNode;
  /** A chord hint, shown right-aligned. Prefer `command`, which can never go stale. */
  shortcut?: string;
  /** A key-registry command id: the hint shows its live chord (and nothing when it is unbound). */
  command?: string;
  disabled?: boolean;
  danger?: boolean;
  /** A separator above this item. */
  separator?: boolean;
  /** A ticked item (radio or checkbox entries). */
  checked?: boolean;
  /** A quiet label over a run of items: the menu reads as groups, not one list. */
  heading?: string;
  submenu?: MenuItem[];
  onSelect?: () => void;
}

export interface ContextMenuProps {
  x: number;
  y: number;
  items: MenuItem[];
  onClose: () => void;
  label?: string;
  testId?: string;
  /** Opened over a dialog: the menu and its dismiss layer sit above the dialog's backdrop. */
  overDialog?: boolean;
}

export function ContextMenu({ x, y, items, onClose, label, testId, overDialog }: ContextMenuProps) {
  const el = useRef<HTMLDivElement>(null);
  const uid = useId();
  const [pos, setPos] = useState({ left: x, top: y });
  const [active, setActive] = useState(-1);
  const [sub, setSub] = useState<number | null>(null);
  // Native capture-phase listeners, not React ones: they see every press before anything below can
  // swallow or re-route it, and closing at pointerdown makes dismissal the first thing that press
  // does, always. Asked on each render: onClose may be a fresh closure.
  const close = useRef(onClose);
  close.current = onClose;
  useEffect(() => {
    const outside = (e: Event) => {
      const t = e.target as Node | null;
      if (t && el.current?.contains(t)) return;
      close.current();
    };
    const onBlur = () => close.current();
    document.addEventListener('pointerdown', outside, true);
    document.addEventListener('contextmenu', outside, true);
    window.addEventListener('blur', onBlur);
    return () => {
      document.removeEventListener('pointerdown', outside, true);
      document.removeEventListener('contextmenu', outside, true);
      window.removeEventListener('blur', onBlur);
    };
  }, []);
  useLayer('menu', true, () => {
    if (sub !== null) setSub(null);
    else onClose();
  });
  useLayoutEffect(() => {
    if (el.current) setPos(placeAtPoint(x, y, layoutSize(el.current), { width: innerWidth, height: innerHeight }));
    el.current?.focus();
  }, [x, y]);
  const choose = (it: MenuItem, i: number) => {
    if (it.disabled) return;
    if (it.submenu) {
      setSub(i);
      return;
    }
    onClose();
    it.onSelect?.();
  };
  // A submenu sits outside the scrolling part, so it is not cut off there: level with its item, and
  // no lower than the window.
  const placeSub = (node: HTMLDivElement | null) => {
    const menu = el.current?.getBoundingClientRect();
    const slot = node?.parentElement?.getBoundingClientRect();
    if (!node || !menu || !slot) return;
    node.style.top = `${Math.min(slot.top - 5, innerHeight - 8 - node.offsetHeight) - menu.top}px`;
  };
  const disabled = items.map((i) => !!(i.disabled || i.heading !== undefined));
  const hint = (it: MenuItem) => (it.command !== undefined ? keys.chordFor(it.command) : it.shortcut);
  const runs = menuRuns(items);
  const slot = (it: MenuItem, i: number) => (
    <div key={it.id} className="ui-menu-slot">
      {it.separator && <div className="ui-menu-sep" role="separator" />}
      <button
        type="button"
        role={it.checked !== undefined ? 'menuitemcheckbox' : 'menuitem'}
        aria-checked={it.checked}
        aria-haspopup={it.submenu ? 'menu' : undefined}
        aria-expanded={it.submenu ? sub === i : undefined}
        className={`ui-menu-item${i === active ? ' active' : ''}${it.danger ? ' ui-danger' : ''}${sub === i ? ' open' : ''}`}
        disabled={it.disabled}
        data-item={it.id}
        onMouseEnter={() => {
          setActive(i);
          if (it.submenu) setSub(i);
          else if (sub !== null) setSub(null);
        }}
        onClick={() => choose(it, i)}
      >
        <span className="ui-menu-icon">{it.checked ? <Icon name="check" /> : it.icon}</span>
        <span className="ui-menu-label">{it.label}</span>
        {hint(it) && <kbd>{hint(it)}</kbd>}
        {it.submenu && <Icon name="chevron-right" size={12} />}
      </button>
      {it.submenu && sub === i && (
        <div ref={placeSub} className="ui-menu ui-submenu" role="menu">
          {it.submenu.map((s) => (
            <button
              key={s.id}
              type="button"
              role={s.checked !== undefined ? 'menuitemradio' : 'menuitem'}
              aria-checked={s.checked}
              className={`ui-menu-item${s.danger ? ' ui-danger' : ''}`}
              disabled={s.disabled}
              data-item={s.id}
              onClick={() => {
                onClose();
                s.onSelect?.();
              }}
            >
              <span className="ui-menu-icon">{s.checked ? <Icon name="check" /> : s.icon}</span>
              <span className="ui-menu-label">{s.label}</span>
            </button>
          ))}
        </div>
      )}
    </div>
  );
  return createPortal(
    <>
      <div className={`ui-dismiss${overDialog ? ' over-dialog' : ''}`} />
      <div
        ref={el}
        className={`ui-menu${overDialog ? ' over-dialog' : ''}`}
        role="menu"
        aria-label={label}
        tabIndex={-1}
        data-testid={testId}
        style={{ left: pos.left, top: pos.top }}
        onKeyDown={(e) => {
          if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
            e.preventDefault();
            const next = nextIndex(active, e.key === 'ArrowDown' ? 1 : -1, disabled);
            setActive(next);
            el.current?.querySelector(`[data-item="${CSS.escape(items[next]?.id ?? '')}"]`)?.scrollIntoView({ block: 'nearest' });
          } else if ((e.key === 'Enter' || e.key === ' ') && active >= 0) {
            e.preventDefault();
            const it = items[active];
            if (it) choose(it, active);
          } else if (e.key === 'ArrowRight' && active >= 0 && items[active]?.submenu) {
            e.preventDefault();
            setSub(active);
          } else if (e.key === 'ArrowLeft' && sub !== null) {
            e.preventDefault();
            setSub(null);
          }
        }}
      >
        <div className="ui-menu-scroll" onScroll={() => setSub(null)}>
          {runs.map((run, ri) =>
            run.head ? (
              <div key={run.head.id} role="group" aria-labelledby={`${uid}-g${ri}`} className="ui-menu-group">
                {run.head.separator && <div className="ui-menu-sep" role="separator" />}
                <div id={`${uid}-g${ri}`} className="ui-menu-heading">{run.head.heading}</div>
                {run.items.map(({ it, i }) => slot(it, i))}
              </div>
            ) : (
              <Fragment key={`run-${ri}`}>{run.items.map(({ it, i }) => slot(it, i))}</Fragment>
            ),
          )}
        </div>
      </div>
    </>,
    document.body,
  );
}
