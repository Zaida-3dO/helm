// The parts every list, place and card is built from: the tile, the list item, the card, the badge,
// the place header, the empty, loading and failed states, the switch, the progress bar and the form
// field. Styles: ui/parts.css. A screen picks a tone (or a project's colour) and never a hex value.

import { useId, useState, type CSSProperties, type ReactNode } from 'react';
import { Button } from './controls.tsx';
import { IconArrowLeft, IconMaximize, IconMinimize, IconMore, IconWarning, IconX } from './icons.tsx';
import { ContextMenu, type MenuItem } from './Menu.tsx';

/**
 * What a colour says: `accent` you or something that needs you, `second` another agent, `timer` a
 * schedule, `ok` done, `warn` may be stuck or on hold, `danger` failed, `plain` everything else.
 */
export type Tone = 'accent' | 'second' | 'timer' | 'ok' | 'warn' | 'danger' | 'plain';

/** Either a tone or a project's colour (a palette name such as `green`, or the user's own hex). */
export interface Toned {
  tone?: Tone;
  colour?: string | null;
}

/** The CSS colour of a project's stored colour. */
export const projectColour = (c: string): string => (c.startsWith('#') ? c : `var(--project-${c})`);

/** The attributes that give an element its `--t`, `--t-bg` and `--t-line`. */
export function toned({ tone, colour }: Toned): { 'data-tone'?: string; style?: CSSProperties } {
  if (colour) return { 'data-tone': 'project', style: { '--t': projectColour(colour) } as CSSProperties };
  return tone ? { 'data-tone': tone } : {};
}

/** The tinted square an item, a header or an empty state starts with. */
export function Tile({ icon, size = 'md', ...t }: { icon: ReactNode; size?: 'sm' | 'md' | 'lg' | 'xl' } & Toned) {
  return (
    <span className="ui-mark-tile" data-size={size} aria-hidden="true" {...toned(t)}>
      {icon}
    </span>
  );
}

/** A count. Solid accent only for what needs the user; `soft` is a tinted count, `plain` a grey one. */
export function Badge({ children, kind = 'plain', label, testId }: { children: ReactNode; kind?: 'needs' | 'soft' | 'plain'; label?: string; testId?: string }) {
  return (
    <span className="ui-badge" data-kind={kind} role={label ? 'img' : undefined} aria-label={label} title={label} data-testid={testId}>
      {children}
    </span>
  );
}

export interface ItemAction {
  id: string;
  icon: ReactNode;
  /** The tooltip and the screen reader's name. */
  label: string;
  onClick: () => void;
  danger?: boolean;
  disabled?: boolean;
  pressed?: boolean;
  testId?: string;
}

export interface ItemProps {
  title: ReactNode;
  /** The full title, when it may be cut. */
  titleText?: string;
  sub?: ReactNode;
  /** Let the second line run to two. */
  twoLines?: boolean;
  /** A tile, a mark or a picture. */
  lead?: ReactNode;
  /** The time or the state, at the right end while the actions are hidden. */
  meta?: ReactNode;
  /** At most two, the main one first; anything else, and everything that deletes, goes in `more`. */
  actions?: ItemAction[];
  /** The "More" menu's entries, asked for when it opens. */
  more?: () => MenuItem[];
  /** A control that stays at the right end always, where the actions show and hide (a switch). */
  end?: ReactNode;
  /** Opens the item. Without it the item is not a button. */
  onOpen?: () => void;
  selected?: boolean;
  /** Switched off or on hold: greyed, still readable. */
  off?: boolean;
  /** The coloured mark on the left edge: flagged items only. */
  mark?: Tone;
  /** Anything under the second line (a progress bar, answer buttons). */
  children?: ReactNode;
  testId?: string;
  /** Any `data-*` attributes the item carries. */
  data?: Record<string, string | undefined>;
}

/** The one list item. The whole of it opens the thing; its actions sit at the right, over the time. */
export function Item({ title, titleText, sub, twoLines, lead, meta, actions = [], more, end, onOpen, selected, off, mark, children, testId, data }: ItemProps) {
  const text = <span className="ui-item-title">{title}</span>;
  return (
    <div className="ui-item" data-testid={testId} data-off={off || undefined} data-marked={mark ? '' : undefined} data-selected={selected || undefined} {...toned({ tone: mark })} {...data}>
      {lead}
      <div className="ui-item-text">
        {onOpen ? (
          <button type="button" className="ui-item-open" onClick={onOpen} title={titleText} aria-current={selected || undefined}>
            {text}
          </button>
        ) : (
          <div className="ui-item-open" title={titleText}>
            {text}
          </div>
        )}
        {sub && <div className={`ui-item-sub${twoLines ? ' two' : ''}`}>{sub}</div>}
        {children}
      </div>
      <div className="ui-item-end">
        {meta && <span className={`ui-item-meta tabular${actions.length > 0 || more ? ' gives-way' : ''}`}>{meta}</span>}
        {(actions.length > 0 || more) && (
          <span className="ui-item-actions">
            {actions.map((a) => (
              <Button key={a.id} variant="icon" className={a.danger ? 'ui-btn-icon-danger' : undefined} label={a.label} pressed={a.pressed} disabled={a.disabled} data-testid={a.testId} onClick={a.onClick}>
                {a.icon}
              </Button>
            ))}
            {more && <MoreButton items={more} />}
          </span>
        )}
        {end && <span className="ui-item-end-extra">{end}</span>}
      </div>
    </div>
  );
}

/** The "More" icon and its menu. The place for whatever is not worth an icon of its own. */
export function MoreButton({ items, label = 'More', testId }: { items: () => MenuItem[]; label?: string; testId?: string }) {
  const [at, setAt] = useState<{ x: number; y: number; items: MenuItem[] } | null>(null);
  return (
    <>
      <Button
        variant="icon"
        label={label}
        aria-haspopup="menu"
        aria-expanded={at !== null}
        data-testid={testId}
        onClick={(e) => {
          const r = e.currentTarget.getBoundingClientRect();
          setAt({ x: r.right, y: r.bottom + 4, items: items() });
        }}
      >
        <IconMore size={15} />
      </Button>
      {at && <ContextMenu x={at.x} y={at.y} items={at.items} label={label} onClose={() => setAt(null)} />}
    </>
  );
}

/** A run of items with 6 px between them and no lines. */
export function ItemList({ children, label, testId }: { children: ReactNode; label?: string; testId?: string }) {
  return (
    <div className="ui-items" role={label ? 'group' : undefined} aria-label={label} data-testid={testId}>
      {children}
    </div>
  );
}

/** The heading over a group of items, with its count. `kind` picks the badge's look: solid accent
 *  only for a group that needs the user, a tint for the rest. */
export function GroupHead({ children, count, kind, end }: { children: ReactNode; count?: number; kind?: 'needs' | 'soft' | 'plain'; end?: ReactNode }) {
  return (
    <div className="ui-group">
      <h3>{children}</h3>
      {count !== undefined && <Badge kind={kind}>{count}</Badge>}
      {end && <span className="ui-group-end">{end}</span>}
    </div>
  );
}

/** For something with its own picture or progress: a project, a page, an album. Otherwise use an Item. */
export function Card({ children, onOpen, label, testId }: { children: ReactNode; onOpen?: () => void; label?: string; testId?: string }) {
  return onOpen ? (
    <button type="button" className="ui-card" onClick={onOpen} aria-label={label} data-testid={testId}>
      {children}
    </button>
  ) : (
    <div className="ui-card" data-testid={testId}>
      {children}
    </div>
  );
}

export interface PlaceHeaderProps extends Toned {
  title: ReactNode;
  icon?: ReactNode;
  /** Goes one level up, inside the place. Takes the icon's position. */
  onBack?: () => void;
  count?: number;
  /** At most two controls of the place's own. */
  children?: ReactNode;
  full?: boolean;
  onFull?: () => void;
  onClose?: () => void;
  /** After the close button: the window's own buttons while the place is the top bar. */
  end?: ReactNode;
}

/** The one header of a place that opens beside the chat. In full screen it is the window's top bar. */
export function PlaceHeader({ title, icon, onBack, count, children, full, onFull, onClose, end, tone = 'accent', colour }: PlaceHeaderProps) {
  return (
    <header className="ui-place-head" data-testid="place-head" data-full={full || undefined}>
      {onBack ? (
        <Button variant="icon" label="Back" data-testid="place-back" onClick={onBack}>
          <IconArrowLeft size={15} />
        </Button>
      ) : (
        icon && <Tile icon={icon} size="sm" tone={tone} colour={colour} />
      )}
      <h2>{title}</h2>
      {count !== undefined && count > 0 && <Badge>{count}</Badge>}
      <span className="ui-place-drag" data-tauri-drag-region={full ? '' : undefined} />
      {children}
      {onFull && (
        <Button variant="icon" label={full ? 'Beside the chat' : 'Full screen'} data-testid="place-full" onClick={onFull}>
          {full ? <IconMinimize size={15} /> : <IconMaximize size={15} />}
        </Button>
      )}
      {onClose && (
        <Button variant="icon" label="Close" data-testid="place-close" onClick={onClose}>
          <IconX size={15} />
        </Button>
      )}
      {end}
    </header>
  );
}

/** Nothing here yet: what it is, one line on how to fill it, one button. */
export function EmptyState({ icon, title, children, action, tone = 'accent', testId }: { icon: ReactNode; title: string; children?: ReactNode; action?: ReactNode; tone?: Tone; testId?: string }) {
  return (
    <div className="ui-empty" data-testid={testId}>
      <Tile icon={icon} size="xl" tone={tone} />
      <h3>{title}</h3>
      {children && <p>{children}</p>}
      {action}
    </div>
  );
}

/** A read under way: the shapes of the items that are coming. */
export function LoadingItems({ rows = 3 }: { rows?: number }) {
  return (
    <div className="ui-items" role="status" aria-label="Loading">
      {Array.from({ length: rows }, (_, i) => (
        <div key={i} className="ui-item ui-item-ghost" aria-hidden="true">
          <span className="ui-mark-tile" />
          <div className="ui-item-text">
            <span className="ui-ghost-line" />
            <span className="ui-ghost-line short" />
          </div>
        </div>
      ))}
    </div>
  );
}

/** A read that failed: never drawn as empty. */
export function LoadFailed({ what, why, onRetry }: { what: string; why?: ReactNode; onRetry: () => void }) {
  return (
    <EmptyState icon={<IconWarning size={22} />} tone="danger" title={`${what} could not be read`} action={<Button onClick={onRetry}>Try again</Button>} testId="load-failed">
      {why}
    </EmptyState>
  );
}

/**
 * On or off, applied at once. Tick boxes are for picking several things out of a list. `label` is
 * never drawn: it is the screen reader's name and the tooltip. The words on screen are the
 * SettingRow's title, or `text` for a switch that shares its line with other controls.
 */
export function Switch({ checked, onChange, label, text, disabled, testId }: { checked: boolean; onChange: (on: boolean) => void; label: string; text?: string; disabled?: boolean; testId?: string }) {
  const button = (
    <button type="button" role="switch" className="ui-switch" aria-checked={checked} aria-label={label} title={label} disabled={disabled} data-testid={testId} onClick={() => onChange(!checked)}>
      <span />
    </button>
  );
  return text === undefined ? (
    button
  ) : (
    <label className="ui-switch-line">
      {button}
      {text}
    </label>
  );
}

/** How far something has got. Put the numbers beside it. */
export function Progress({ value, max = 100, label, ...t }: { value: number; max?: number; label: string } & Toned) {
  const share = max > 0 ? Math.min(1, Math.max(0, value / max)) : 0;
  const { style, ...rest } = toned(t.tone || t.colour ? t : { tone: 'accent' });
  return (
    <div className="ui-progress" role="progressbar" aria-label={label} aria-valuemin={0} aria-valuemax={max} aria-valuenow={value} style={style} {...rest}>
      <span style={{ width: `${share * 100}%` }} />
    </div>
  );
}

/** A form field: its label above, the control, then a hint or what is wrong and what to do about it. */
export function Field({ label, hint, error, children }: { label: string; hint?: ReactNode; error?: ReactNode; children: (ids: { id: string; 'aria-describedby'?: string; 'aria-invalid'?: boolean }) => ReactNode }) {
  const id = useId();
  const note = error ?? hint;
  return (
    <div className="ui-field">
      <label htmlFor={id}>{label}</label>
      {children({ id, 'aria-describedby': note ? `${id}-note` : undefined, 'aria-invalid': error ? true : undefined })}
      {note && (
        <span id={`${id}-note`} className="ui-field-note" role={error ? 'alert' : undefined} data-error={error ? '' : undefined}>
          {note}
        </span>
      )}
    </div>
  );
}
