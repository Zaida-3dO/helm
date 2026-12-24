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
// searching stays next to the control. A folding list keeps one height while nothing is typed (the
// height it needs with every section open, as far as the window allows), so opening or closing a
// section moves nothing on screen: the toggled heading stays under the pointer and the rows scroll
// inside the list. A click on a row that lands just after a toggle is ignored, since it was most
// likely aimed at the heading.

import { Fragment, useLayoutEffect, useMemo, useRef, useState, type ReactNode, type RefObject } from 'react';
import { createPortal } from 'react-dom';
import { Icon } from './controls.tsx';
import { useLayer } from './hooks.ts';
import { layoutSize, nextIndex, placeBelow } from './place.ts';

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
  /** Drawn under a row, as part of it (the effort stops under the current model). */
  rowExtra?: (option: PickerOption<T>) => ReactNode;
  /** The test id each section toggle carries (with `data-group` naming the section). */
  groupTestId?: string;
  /** The popover is placed once when it opens, and again each time this changes (content that
   *  changes its size, which may no longer fit where it was put). */
  placeKey?: string;
}

/** How long after a section toggle (or the list changing height) a click on a row is ignored. */
const SETTLE_MS = 300;

/** The height a list's rows take, read from its first and last child rather than the list's own
 *  box (which may be held taller than its rows). */
function contentHeight(list: HTMLElement): number {
  const first = list.firstElementChild as HTMLElement | null;
  const last = list.lastElementChild as HTMLElement | null;
  return first && last ? last.offsetTop + last.offsetHeight - first.offsetTop : 0;
}

/** A plain row's height in a list, for estimating the rows of a closed section. */
function rowHeight(list: HTMLElement): number {
  const rows = [...list.querySelectorAll<HTMLElement>('.ui-picker-option:not(.extra)')].filter((r) => !r.closest('.ui-picker-row.expanded'));
  return rows.length ? Math.max(...rows.map((r) => r.offsetHeight)) : 44;
}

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
  rowExtra,
  groupTestId,
  placeKey,
}: PickerPopoverProps<T>) {
  const pop = useRef<HTMLDivElement>(null);
  const list = useRef<HTMLDivElement>(null);
  const search = useRef<HTMLInputElement>(null);
  const [q, setQ] = useState('');
  // Placed above its control, the popover is held by its bottom edge (`bottom` set, `top` not).
  const [pos, setPos] = useState<{ left: number; top?: number; bottom?: number } | null>(null);
  // A folding list's held height (see the file comment), and when the list last moved under the
  // pointer.
  const [held, setHeld] = useState<number | null>(null);
  const settledAt = useRef(0);
  // The heading just toggled and where it sat on screen, to keep it there.
  const toggled = useRef<{ group: string; top: number } | null>(null);
  // The first section heading in view and where it sat on screen at the last render or scroll, so
  // rows arriving or leaving (a check changing the Local rows) do not move it.
  const anchored = useRef<{ group: string; top: number } | null>(null);
  const noteAnchor = () => {
    const el = list.current;
    if (!el) return;
    const edge = el.getBoundingClientRect().top;
    for (const head of el.querySelectorAll<HTMLElement>('[data-group]')) {
      const top = head.getBoundingClientRect().top;
      if (top >= edge - 1) {
        anchored.current = { group: head.dataset.group!, top };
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
  // A folding list's height: what its rows need with every section open (a closed section's rows
  // estimated from the rows shown), within the room the window has beside the control. Set when it
  // opens and again when the list gains or loses rows; it only grows while the popover is open.
  useLayoutEffect(() => {
    const el = list.current;
    const a = anchor.current?.getBoundingClientRect();
    if (!openGroups || !el || !pop.current || !a) return;
    const closed = options.filter((o) => o.group && !openGroups.has(o.group)).length;
    const want = contentHeight(el) + closed * rowHeight(el);
    const chrome = pop.current.offsetHeight - el.offsetHeight;
    // The gap to the control and the window's margin, plus a pixel or two for rounding, so the
    // popover still fits on the side it was measured for.
    const room = Math.floor(Math.max(a.top, innerHeight - a.top - a.height)) - 4 - 8 - 2 - chrome;
    const next = Math.max(0, Math.min(want, room));
    setHeld((h) => {
      if (h !== null && next <= h) return h;
      settledAt.current = Date.now();
      return next;
    });
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [options.length]);
  useLayoutEffect(() => {
    const a = anchor.current?.getBoundingClientRect();
    if (a && pop.current) {
      const size = layoutSize(pop.current);
      const placed = placeBelow(a, size, { width: innerWidth, height: innerHeight }, 4);
      const left = alignEnd ? Math.max(8, a.left + a.width - size.width) : placed.left;
      setPos(placed.above ? { left, bottom: innerHeight - (placed.top + size.height) } : { left, top: placed.top });
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [placeKey, held]);
  // The rows changing (or the held height growing to take them) keeps the heading in view where
  // it was, the way opening or closing a section does.
  useLayoutEffect(() => {
    const was = anchored.current;
    const el = list.current;
    if (toggled.current || !was || !el) return;
    const head = el.querySelector<HTMLElement>(`[data-group="${CSS.escape(was.group)}"]`);
    if (head) el.scrollTop += head.getBoundingClientRect().top - was.top;
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [options.length, held]);
  // Opening or closing a section keeps its heading where it was on screen.
  useLayoutEffect(() => {
    const t = toggled.current;
    const el = list.current;
    toggled.current = null;
    const head = t && el?.querySelector<HTMLElement>(`[data-group="${CSS.escape(t.group)}"]`);
    if (t && el && head) el.scrollTop += head.getBoundingClientRect().top - t.top;
  }, [openGroups]);
  useLayoutEffect(noteAnchor);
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
  const toggle = (group: string) => {
    const head = list.current?.querySelector<HTMLElement>(`[data-group="${CSS.escape(group)}"]`);
    if (head) toggled.current = { group, top: head.getBoundingClientRect().top };
    settledAt.current = Date.now();
    onToggleGroup?.(group);
  };
  return createPortal(
    <>
      <div className="ui-dismiss clear" onMouseDown={onClose} />
      <div
        ref={pop}
        className={`ui-picker-pop${searchable ? ' searchable' : ''}${pos?.bottom !== undefined ? ' above' : ''}${className ? ` ${className}` : ''}`}
        data-testid={testId}
        style={{
          left: pos?.left ?? 0,
          ...(pos?.bottom !== undefined ? { bottom: pos.bottom } : { top: pos?.top ?? 0 }),
          visibility: pos ? 'visible' : 'hidden',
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
          style={folding && held !== null ? { height: held } : undefined}
        >
          {shown.length === 0 && <div className="ui-picker-empty">No matches</div>}
          {shown.map((o, i) => {
            const head = o.group && o.group !== shown[i - 1]?.group ? o.group : null;
            const note = head && folding && isOpen(head) ? groupNote?.(head) : null;
            const under = isOpen(o.group) ? rowExtra?.(o) : null;
            const row = (
              <div
                role="option"
                aria-selected={o.value === value}
                aria-disabled={o.disabled || undefined}
                className={`ui-picker-option${activeEntry?.kind === 'option' && activeEntry.o === o ? ' active' : ''}${o === extra ? ' extra' : ''}${o.muted ? ' muted' : ''}`}
                data-value={o.value}
                title={o.hint}
                onMouseEnter={() => setActiveKey(`o:${o.value}`)}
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
                {head &&
                  (folding ? (
                    <button
                      type="button"
                      tabIndex={-1}
                      className={`ui-picker-group toggle${activeEntry?.kind === 'group' && activeEntry.group === head ? ' active' : ''}`}
                      aria-expanded={isOpen(head)}
                      data-testid={groupTestId}
                      data-group={head}
                      onMouseEnter={() => setActiveKey(`g:${head}`)}
                      onClick={() => toggle(head)}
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
                  ))}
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
