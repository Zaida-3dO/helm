// The picker: a trigger plus a listbox popover, optionally searchable. Used for model,
// effort, fonts, devices. Escape closes it through the layer stack (kind "popover"); a search field
// holding text is cleared first (kind "search").
//
// The popover itself is `PickerPopover`, the one look every picker shares: a heading with an `esc`
// key hint, a search field with a magnifier, rows with a highlight track and accent bar, a tick on
// the current value, and a key-hint footer. A control that needs its own trigger (or an extra row
// above the hints) uses `PickerPopover` directly; `Picker` is the plain trigger-plus-popover pairing.
//
// A long list split into sections can let them fold (`openGroups`): each heading becomes a toggle
// the keys can stop on (Enter opens or closes it), a closed section's rows are skipped, and a
// search shows every match whatever is folded. A row can carry something at its right (`trailing`)
// and, for the row that wants it, a line drawn under it as part of the row (`rowExtra`).
//
// A popover that opens above its control is held by its bottom edge, so a list that shrinks while
// searching stays next to the control. A folding list is only as tall as its rows, so opening or
// closing a section changes its height: the list scrolls or the popover moves to keep the clicked
// heading under the pointer (pickerHold.ts), and the popover goes back beside its control once the
// pointer has left it. Where there is no room for that the heading has to move, so while the
// pointer stays where the heading was, a click there still belongs to it: it puts the section back
// as it was instead of picking the row that slid under the pointer, and that row shows nothing to
// click. A click on a row just after the list changed height is ignored for the same reason.

import { Fragment, useEffect, useLayoutEffect, useMemo, useRef, useState, type CSSProperties, type MouseEvent, type ReactNode, type RefObject } from 'react';
import { createPortal } from 'react-dom';
import { Icon } from './controls.tsx';
import { useLayer } from './hooks.ts';
import { foldBand, holdHeading, restsOn, type Band } from './pickerHold.ts';
import { layoutSize, nextIndex, placeBelow, type Rect } from './place.ts';

export interface PickerOption<T extends string> {
  value: T;
  title: ReactNode;
  /** Plain text used for search; defaults to the title when it is a string. */
  text?: string;
  subtitle?: ReactNode;
  disabled?: boolean;
  /** Drawn greyed like a disabled option, yet still clickable (a row that only points elsewhere). */
  muted?: boolean;
  /** A heading drawn before the first of a run of options that share it (the list stays in order). */
  group?: string;
  /** The option's tooltip, for saying why it is disabled. */
  hint?: string;
  /** Drawn at the row's right, before the tick (a status tag, a star). A control in it must stop
   *  its click from reaching the row, which would pick it. */
  trailing?: ReactNode;
}

export interface PickerProps<T extends string> {
  value: T | null;
  options: PickerOption<T>[];
  /** Called with the chosen value and what was typed in the search box. */
  onChange: (v: T, query: string) => void;
  label: string;
  /** The popover's heading; defaults to the label. */
  heading?: string;
  searchable?: boolean;
  searchPlaceholder?: string;
  /** Larger trigger for settings rows (34u instead of 29u). */
  settings?: boolean;
  /**
   * The composer toolbar's trigger: gap 7, max width 230 (180 at 1000 px and below,
   * 150 at 760 px and below), ellipsis. Pair it with `display` for a unified "Model · Effort" label.
   */
  compact?: boolean;
  /** What the trigger shows instead of the chosen option's title. */
  display?: ReactNode;
  /** The trigger's tooltip. */
  title?: string;
  /** An extra row between the list and the key hints (a toggle, say). */
  footer?: ReactNode;
  /** A row after the matches that no search filters out; see `PickerPopoverProps.extraOption`. */
  extraOption?: (query: string, matches: number) => PickerOption<T> | null;
  disabled?: boolean;
  placeholder?: string;
  /** An extra class on the trigger, for a place that needs it smaller or outlined. */
  className?: string;
  /** Called each time the popover opens (a place that lists boards syncs them here). */
  onOpen?: () => void;
  testId?: string;
}

/** Options matching a search (case-insensitive substring on the option's text). */
export function filterOptions<T extends string>(options: PickerOption<T>[], q: string): PickerOption<T>[] {
  const s = q.trim().toLowerCase();
  if (!s) return options;
  return options.filter((o) => (o.text ?? (typeof o.title === 'string' ? o.title : o.value)).toLowerCase().includes(s));
}

export interface PickerPopoverProps<T extends string> {
  /** The control the popover opens from; it is placed below it (above when there is no room). */
  anchor: RefObject<HTMLElement | null>;
  value: T | null;
  options: PickerOption<T>[];
  /** Called with the chosen option's value and the search text; the popover does not close itself. */
  onPick: (v: T, query: string) => void;
  onClose: () => void;
  label: string;
  /** The heading row; it carries an `esc` key hint. */
  heading?: string;
  searchable?: boolean;
  searchPlaceholder?: string;
  /** An extra row between the list and the key hints. */
  footer?: ReactNode;
  /**
   * A row drawn after the matches whatever the search says, for an action such as "New project…".
   * It takes part in keyboard navigation, and when nothing matches it is the selected row. It
   * receives the search text and how many options matched, so it can name what was typed.
   */
  extraOption?: (query: string, matches: number) => PickerOption<T> | null;
  /** An extra key hint between "navigate" and "select". */
  extraHint?: ReactNode;
  testId?: string;
  className?: string;
  /** Line the popover's right edge up with the control's, for a control at the right edge of a dialog. */
  alignEnd?: boolean;
  /** Leave out the key-hint footer: a control that offers its own way to show the keys. */
  hideHints?: boolean;
  /** Drawn in the heading row before the `esc` hint (a control's own key list, say). */
  headingExtra?: ReactNode;
  /**
   * The sections that are open, when the sections fold: each heading becomes a toggle and the
   * rows of a closed one are left out (a search still shows every match). Left out, nothing folds.
   */
  openGroups?: ReadonlySet<string>;
  /** A section heading was toggled, by click or by Enter on it. */
  onToggleGroup?: (group: string) => void;
  /** A line under an open section's heading, or null for none. */
  groupNote?: (group: string) => ReactNode;
  /** Drawn at the right of a section's heading, outside its toggle, so it may hold a control. */
  groupExtra?: (group: string) => ReactNode;
  /** Drawn under a row, as part of it (the effort stops under the current model). */
  rowExtra?: (option: PickerOption<T>) => ReactNode;
  /** The test id each section toggle carries (with `data-group` naming the section). */
  groupTestId?: string;
  /** The popover is placed once when it opens, and again each time this changes (content that
   *  changes its size, which may no longer fit where it was put). A folding list needs none: it
   *  follows its own height. */
  placeKey?: string;
}

/** How long after a section toggle (or the list changing height) a click on a row is ignored. */
const SETTLE_MS = 300;
/** How far the pointer may drift, in pixels, and still count as still. */
const RESTING_PX = 3;
/** How long after the pointer leaves a popover held away from its control it goes back beside it. */
const RETURN_MS = 250;

/** The height a list's rows take, read from its first and last child rather than the list's own
 *  box (which may be held taller than its rows). */
function contentHeight(list: HTMLElement): number {
  const first = list.firstElementChild as HTMLElement | null;
  const last = list.lastElementChild as HTMLElement | null;
  return first && last ? last.offsetTop + last.offsetHeight - first.offsetTop : 0;
}

/** A plain row's height in a list, for estimating the rows of a closed section when choosing the
 *  side the popover opens on. */
function rowHeight(list: HTMLElement): number {
  const rows = [...list.querySelectorAll<HTMLElement>('.ui-picker-option:not(.extra)')].filter((r) => !r.closest('.ui-picker-row.expanded'));
  return rows.length ? Math.max(...rows.map((r) => r.offsetHeight)) : 44;
}

/** How far a list has to scroll to show the first rows of the section under `head`; 0 when they
 *  show already, or the section is closed. */
function hiddenBelow(list: HTMLElement, head: HTMLElement): number {
  let row = head.closest('.ui-picker-group-row')?.nextElementSibling as HTMLElement | null | undefined;
  let bottom = 0;
  for (let n = 0; row && n < 2 && !row.matches('.ui-picker-group-row'); n++) {
    bottom = row.offsetTop + row.offsetHeight;
    row = row.nextElementSibling as HTMLElement | null;
  }
  return Math.max(0, bottom - (list.offsetTop + list.scrollTop + list.clientHeight));
}

interface Point {
  x: number;
  y: number;
}
const near = (a: Point, b: Point) => Math.abs(a.x - b.x) <= RESTING_PX && Math.abs(a.y - b.y) <= RESTING_PX;
const pointOf = (e: MouseEvent): Point => ({ x: e.clientX, y: e.clientY });

/** A place the keys can stop in the list: a section toggle, or a row. */
type Entry<T extends string> = { kind: 'group'; group: string } | { kind: 'option'; o: PickerOption<T> };

const entryKey = <T extends string>(e: Entry<T>) => (e.kind === 'group' ? `g:${e.group}` : `o:${e.o.value}`);

/** The shared picker popover (see the file comment). Mount it while open. */
export function PickerPopover<T extends string>({
  anchor,
  value,
  options,
  onPick,
  onClose,
  label,
  heading,
  searchable,
  searchPlaceholder = 'Search',
  footer,
  extraHint,
  extraOption,
  testId,
  className,
  alignEnd,
  hideHints,
  headingExtra,
  openGroups,
  onToggleGroup,
  groupNote,
  groupExtra,
  rowExtra,
  groupTestId,
  placeKey,
}: PickerPopoverProps<T>) {
  const pop = useRef<HTMLDivElement>(null);
  const list = useRef<HTMLDivElement>(null);
  const search = useRef<HTMLInputElement>(null);
  const [q, setQ] = useState('');
  // Placed above its control, the popover is held by its bottom edge (`bottom` set, `top` not). A
  // folding list has a band beside its control instead, and moves inside it (`gap`).
  const [pos, setPos] = useState<{ left: number; top?: number; bottom?: number; band?: Band } | null>(null);
  const [gap, setGap] = useState(0);
  // Going back beside its control is the one move that is eased.
  const [returning, setReturning] = useState(false);
  const settledAt = useRef(0);
  // The heading just toggled and where it sat on screen, to keep it there. Toggled by key there is
  // no pointer to keep it under (`at` null).
  const toggled = useRef<{ group: string; at: number | null } | null>(null);
  // The heading last clicked, where it sat and where it was clicked, until the pointer leaves it.
  const resting = useRef<{ group: string; box: Rect; click: Point } | null>(null);
  // The popover is marked while a click there belongs to the heading (the rows show no star then).
  const rest = (on: { group: string; box: Rect; click: Point } | null) => {
    resting.current = on;
    pop.current?.toggleAttribute('data-held', on !== null);
  };
  const onHeading = (at: Point) => !!resting.current && restsOn(resting.current.box, resting.current.click, at);
  /** The heading a click or press at this spot belongs to, when it would otherwise reach a row. */
  const heldFor = (e: MouseEvent) => {
    const target = e.target as Element;
    // A heading's own control (the padlock) keeps its click.
    if (!list.current?.contains(target) || (target.closest('.ui-picker-group-row') && !target.closest('.ui-picker-group'))) return null;
    return onHeading(pointOf(e)) ? resting.current : null;
  };
  // Where the pointer was last seen, and whether it is over the popover.
  const pointer = useRef<Point | null>(null);
  const inside = useRef(false);
  // Where the pointer was when the rows last moved under it: rows that arrive under a still
  // pointer do not take the highlight.
  const still = useRef<Point | null>(null);
  // The heights the list was last held at, to tell a change from an ordinary render.
  const shape = useRef('');
  // The first section heading in view and where it sat on screen at the last render or scroll, so
  // rows arriving or leaving (a check changing the Local rows) do not move it.
  const anchored = useRef<{ group: string; at: number } | null>(null);
  const noteAnchor = () => {
    const el = list.current;
    if (!el) return;
    const edge = el.getBoundingClientRect().top;
    for (const head of el.querySelectorAll<HTMLElement>('[data-group]')) {
      const top = head.getBoundingClientRect().top;
      if (top >= edge - 1) {
        anchored.current = { group: head.dataset.group!, at: top };
        return;
      }
    }
    anchored.current = null;
  };
  const matches = useMemo(() => filterOptions(options, q), [options, q]);
  const extra = extraOption?.(q, matches.length) ?? null;
  const shown = useMemo(() => (extra ? [...matches, extra] : matches), [matches, extra]);
  // Sections fold only while nothing is typed: a search shows every match.
  const folding = !!openGroups && !q.trim();
  const isOpen = (group: string | undefined) => !folding || !group || openGroups!.has(group);
  const entries = useMemo(() => {
    const out: Entry<T>[] = [];
    shown.forEach((o, i) => {
      if (folding && o.group && o.group !== shown[i - 1]?.group) out.push({ kind: 'group', group: o.group });
      if (!folding || !o.group || openGroups!.has(o.group)) out.push({ kind: 'option', o });
    });
    return out;
  }, [shown, folding, openGroups]);
  // The highlighted entry, by key rather than position, so folding a section above it keeps it;
  // when it is gone (typing, or its section closed) the first entry is highlighted.
  const [activeKey, setActiveKey] = useState<string | null>(() => (value === null ? null : `o:${value}`));
  const active = Math.max(0, activeKey === null ? 0 : entries.findIndex((e) => entryKey(e) === activeKey));
  const activeEntry = entries[active];
  useLayer('popover', true, onClose);
  useLayer('search', true, () => setQ(''), () => q.length > 0);
  useLayoutEffect(() => {
    const a = anchor.current?.getBoundingClientRect();
    const box = pop.current;
    if (!a || !box) return;
    const size = layoutSize(box);
    const placed = placeBelow(a, size, { width: innerWidth, height: innerHeight }, 4);
    const left = alignEnd ? Math.max(8, a.left + a.width - size.width) : placed.left;
    const el = list.current;
    if (openGroups && el) {
      // The side is chosen for every section open (a closed one's rows estimated from the rows
      // shown), so it never has to change while the popover is open.
      const closed = options.filter((o) => o.group && !openGroups.has(o.group)).length;
      const full = size.height - el.offsetHeight + contentHeight(el) + closed * rowHeight(el);
      setPos((was) => ({ left, band: was?.band ?? foldBand(a, full, innerHeight) }));
    } else setPos(placed.above ? { left, bottom: innerHeight - (placed.top + size.height) } : { left, top: placed.top });
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [placeKey]);
  // A folding list that changed height (a section toggled, rows arriving or leaving, a search):
  // the toggled heading, else the first one in view, stays where it was as far as there is room.
  const band = pos?.band;
  useLayoutEffect(() => {
    const el = list.current;
    const box = pop.current;
    if (!band || !el || !box) return;
    const heads = [...el.querySelectorAll<HTMLElement>('[data-group]')];
    const now = [box.offsetHeight, el.scrollHeight, ...heads.map((h) => h.offsetTop)].join();
    const hold = toggled.current;
    toggled.current = null;
    if (now === shape.current && !hold) return;
    const first = shape.current === '';
    shape.current = now;
    if (first) return;
    if (!q) settledAt.current = Date.now();
    still.current = pointer.current;
    const keep = hold ?? (inside.current ? anchored.current : null);
    const head = keep && heads.find((h) => h.dataset.group === keep.group);
    const next = holdHeading(band, {
      gap,
      scroll: el.scrollTop,
      height: box.offsetHeight,
      maxScroll: el.scrollHeight - el.clientHeight,
      headTop: head ? box.clientTop + head.offsetTop : 0,
      at: head ? keep.at : null,
    });
    if (next.scroll !== el.scrollTop) el.scrollTop = next.scroll;
    // Held at the foot of a list that is full already, a section would open out of sight.
    if (hold && head) el.scrollTop += hiddenBelow(el, head);
    if (next.gap !== gap) {
      setReturning(false);
      setGap(next.gap);
    }
  });
  useLayoutEffect(noteAnchor);
  const leaving = useRef<ReturnType<typeof setTimeout> | undefined>(undefined);
  useEffect(() => () => clearTimeout(leaving.current), []);
  // The popover is hidden until placed, and a hidden field cannot take focus: focus it once shown.
  const shownOnce = pos !== null;
  useLayoutEffect(() => {
    if (shownOnce) (search.current ?? pop.current?.querySelector<HTMLElement>('[role="listbox"]'))?.focus();
  }, [shownOnce]);
  useLayoutEffect(() => {
    pop.current?.querySelector('.ui-picker-option.active, .ui-picker-group.active')?.scrollIntoView?.({ block: 'nearest' });
  }, [active, activeKey]);
  const choices = matches.filter((o) => !o.disabled && !o.muted).length;
  const pick = (o: PickerOption<T> | undefined) => {
    if (o && !o.disabled) onPick(o.value, q);
  };
  /** Open or close a section. `click` is where the pointer clicked it, absent for a key; `at` is
   *  where the heading belongs on screen, when that is not where it is now. */
  const toggle = (group: string, click?: Point, at?: number) => {
    const head = list.current?.querySelector<HTMLElement>(`[data-group="${CSS.escape(group)}"]`);
    const keep = click && head ? (at ?? head.getBoundingClientRect().top) : null;
    toggled.current = { group, at: keep };
    const across = list.current?.getBoundingClientRect();
    rest(click && head && across && keep !== null ? { group, click, box: { left: across.left, width: across.width, top: keep, height: head.getBoundingClientRect().height } } : null);
    if (click) pointer.current = click;
    settledAt.current = Date.now();
    setReturning(false);
    setActiveKey(`g:${group}`);
    onToggleGroup?.(group);
  };
  /** The pointer reached a row or a heading: highlight it, unless it was the list that moved. */
  const hover = (key: string, e: MouseEvent) => {
    pointer.current = pointOf(e);
    if (onHeading(pointer.current)) return;
    if (still.current && near(still.current, pointer.current)) return;
    still.current = null;
    setActiveKey(key);
  };
  const moved = (e: MouseEvent) => {
    const at = pointOf(e);
    pointer.current = at;
    if (onHeading(at)) return;
    if (resting.current) rest(null);
    if (still.current && !near(still.current, at)) {
      // The row that slid under the pointer is highlighted once the pointer itself moves.
      still.current = null;
      const on = (e.target as Element).closest<HTMLElement>('[data-value], [data-group]');
      if (on) setActiveKey(on.dataset.group !== undefined ? `g:${on.dataset.group}` : `o:${on.dataset.value}`);
    }
  };
  const place = (): CSSProperties => {
    if (!pos) return { left: 0, top: 0, visibility: 'hidden' };
    const { left, top, bottom } = pos;
    if (!band) return { left, ...(bottom !== undefined ? { bottom } : { top }) };
    return { left, maxHeight: band.hi - band.lo, ...(band.above ? { bottom: innerHeight - band.hi + gap } : { top: band.lo + gap }) };
  };
  return createPortal(
    <>
      <div className="ui-dismiss clear" onMouseDown={onClose} />
      <div
        ref={pop}
        className={`ui-picker-pop${searchable ? ' searchable' : ''}${pos?.bottom !== undefined || band?.above ? ' above' : ''}${returning ? ' returning' : ''}${className ? ` ${className}` : ''}`}
        data-testid={testId}
        style={place()}
        onMouseEnter={() => {
          inside.current = true;
          clearTimeout(leaving.current);
        }}
        onMouseLeave={() => {
          inside.current = false;
          rest(null);
          clearTimeout(leaving.current);
          if (gap === 0) return;
          leaving.current = setTimeout(() => {
            setReturning(true);
            setGap(0);
          }, RETURN_MS);
        }}
        onMouseMoveCapture={moved}
        onWheelCapture={() => {
          rest(null);
          still.current = null;
        }}
        onMouseDownCapture={(e) => {
          // The press of such a click (below) lands on a row, which would take the focus.
          if (heldFor(e)) e.preventDefault();
        }}
        onClickCapture={(e) => {
          // `detail` is 0 for a click made by a key.
          const r = e.detail === 0 ? null : heldFor(e);
          if (!r) return;
          e.stopPropagation();
          toggle(r.group, pointOf(e), r.box.top);
        }}
        onKeyDown={(e) => {
          if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
            e.preventDefault();
            const next = entries[nextIndex(active, e.key === 'ArrowDown' ? 1 : -1, entries.map((x) => x.kind === 'option' && !!x.o.disabled))];
            if (next) setActiveKey(entryKey(next));
          } else if (e.key === 'Enter') {
            e.preventDefault();
            if (activeEntry?.kind === 'group') toggle(activeEntry.group);
            else pick(activeEntry?.o);
          }
        }}
      >
        {heading && (
          <div className="ui-picker-heading">
            <span>{heading}</span>
            <span className="ui-picker-heading-end">
              {headingExtra}
              <kbd>esc</kbd>
            </span>
          </div>
        )}
        {searchable && (
          <div className="ui-picker-searchbox">
            <span className="ui-picker-search-icon" aria-hidden="true">
              <Icon name="search" size={13} />
            </span>
            <input
              ref={search}
              className="ui-picker-search"
              placeholder={searchPlaceholder}
              aria-label={searchPlaceholder}
              value={q}
              onChange={(e) => {
                setQ(e.target.value);
                rest(null);
                setActiveKey(null);
              }}
            />
          </div>
        )}
        <div
          ref={list}
          className="ui-picker-list"
          role="listbox"
          aria-label={label}
          tabIndex={searchable ? -1 : 0}
          onScroll={noteAnchor}
        >
          {shown.length === 0 && <div className="ui-picker-empty">No matches</div>}
          {shown.map((o, i) => {
            const head = o.group && o.group !== shown[i - 1]?.group ? o.group : null;
            const note = head && folding && isOpen(head) ? groupNote?.(head) : null;
            const atRight = head ? groupExtra?.(head) : null;
            const under = isOpen(o.group) ? rowExtra?.(o) : null;
            const row = (
              <div
                role="option"
                aria-selected={o.value === value}
                aria-disabled={o.disabled || undefined}
                className={`ui-picker-option${activeEntry?.kind === 'option' && activeEntry.o === o ? ' active' : ''}${o === extra ? ' extra' : ''}${o.muted ? ' muted' : ''}`}
                data-value={o.value}
                title={o.hint}
                onMouseEnter={(e) => hover(`o:${o.value}`, e)}
                onClick={() => {
                  if (Date.now() - settledAt.current >= SETTLE_MS) pick(o);
                }}
              >
                <div className="ui-picker-text">
                  <div className="ui-picker-title">{o.title}</div>
                  {o.subtitle && <div className="ui-picker-sub">{o.subtitle}</div>}
                </div>
                {o.trailing}
                {o.value === value && <Icon name="check" />}
              </div>
            );
            return (
              <Fragment key={o.value}>
                {head && (
                  <div className="ui-picker-group-row" role="presentation">
                    {folding ? (
                      <button
                        type="button"
                        tabIndex={-1}
                        className={`ui-picker-group toggle${activeEntry?.kind === 'group' && activeEntry.group === head ? ' active' : ''}`}
                        aria-expanded={isOpen(head)}
                        data-testid={groupTestId}
                        data-group={head}
                        onMouseEnter={(e) => hover(`g:${head}`, e)}
                        // The search box keeps the focus, so typing still searches.
                        onMouseDown={(e) => e.preventDefault()}
                        onClick={(e) => toggle(head, e.detail === 0 ? undefined : pointOf(e))}
                      >
                        <span className={`ui-picker-group-chevron${isOpen(head) ? ' open' : ''}`} aria-hidden="true">
                          <Icon name="chevron-right" size={11} />
                        </span>
                        {head}
                      </button>
                    ) : (
                      <div className="ui-picker-group" role="presentation">
                        {head}
                      </div>
                    )}
                    {atRight}
                  </div>
                )}
                {note && <div className="ui-picker-group-note">{note}</div>}
                {isOpen(o.group) &&
                  (under ? (
                    <div className="ui-picker-row expanded">
                      {row}
                      <div className="ui-picker-row-extra">{under}</div>
                    </div>
                  ) : (
                    row
                  ))}
              </Fragment>
            );
          })}
        </div>
        {footer}
        {!hideHints && (
          <div className="ui-picker-hints">
            <span>
              {choices} {choices === 1 ? 'option' : 'options'} · ↑ ↓ navigate
            </span>
            {extraHint}
            <span>↵ select</span>
          </div>
        )}
      </div>
    </>,
    document.body,
  );
}

export function Picker<T extends string>({
  value,
  options,
  onChange,
  label,
  heading,
  searchable,
  searchPlaceholder,
  settings,
  compact,
  display,
  title,
  footer,
  extraOption,
  disabled,
  placeholder,
  className,
  onOpen,
  testId,
}: PickerProps<T>) {
  const trigger = useRef<HTMLButtonElement>(null);
  const [open, setOpen] = useState(false);
  const show = () => {
    setOpen(true);
    onOpen?.();
  };
  const close = () => {
    setOpen(false);
    trigger.current?.focus();
  };
  const current = options.find((o) => o.value === value);
  return (
    <>
      <button
        ref={trigger}
        type="button"
        className={`ui-picker-trigger${settings ? ' settings' : ''}${compact ? ' compact' : ''}${className ? ` ${className}` : ''}`}
        aria-haspopup="listbox"
        aria-expanded={open}
        aria-label={label}
        title={title}
        disabled={disabled}
        data-testid={testId}
        onClick={() => (open ? setOpen(false) : show())}
        onKeyDown={(e) => {
          if (e.key === 'ArrowDown' && !open && !disabled) {
            e.preventDefault();
            show();
          }
        }}
      >
        <span className="ui-picker-value">{display ?? current?.title ?? placeholder ?? 'Choose…'}</span>
        <span className={`ui-picker-chevron${open ? ' open' : ''}`}>
          <Icon name="chevron-down" size={12} />
        </span>
      </button>
      {open && (
        <PickerPopover
          anchor={trigger}
          value={value}
          options={options}
          label={label}
          heading={heading ?? label}
          searchable={searchable}
          searchPlaceholder={searchPlaceholder}
          alignEnd={settings}
          footer={footer}
          extraOption={extraOption}
          onClose={close}
          onPick={(v, query) => {
            onChange(v, query);
            close();
          }}
        />
      )}
    </>
  );
}
