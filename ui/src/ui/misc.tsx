// Pill tabs, the custom tooltip and the notice box.

import { isValidElement, useRef, useState, type ReactNode } from 'react';
import { createPortal } from 'react-dom';
import { Button } from './controls.tsx';
import { IconInfo, IconWarning, IconX } from './icons.tsx';
import { Tile, type Tone } from './parts.tsx';
import { nextIndex } from './place.ts';

export interface Tab<T extends string> {
  id: T;
  label: ReactNode;
  /** How many are behind the tab, plainly after its name. */
  count?: number;
  disabled?: boolean;
}

/** Pill tabs (settings, inspector): arrow keys move between tabs. */
export function PillTabs<T extends string>({ tabs, value, onChange, label, testId }: { tabs: Tab<T>[]; value: T; onChange: (id: T) => void; label: string; testId?: string }) {
  const i = tabs.findIndex((t) => t.id === value);
  return (
    <div
      className="ui-tabs"
      role="tablist"
      aria-label={label}
      data-testid={testId}
      onKeyDown={(e) => {
        if (e.key !== 'ArrowRight' && e.key !== 'ArrowLeft') return;
        e.preventDefault();
        const n = nextIndex(i, e.key === 'ArrowRight' ? 1 : -1, tabs.map((t) => !!t.disabled));
        const t = tabs[n];
        if (t) onChange(t.id);
      }}
    >
      {tabs.map((t) => (
        <button
          key={t.id}
          type="button"
          role="tab"
          className="ui-tab"
          aria-selected={t.id === value}
          tabIndex={t.id === value ? 0 : -1}
          disabled={t.disabled}
          data-tab={t.id}
          onClick={() => onChange(t.id)}
        >
          {t.label}
          {t.count !== undefined && t.count > 0 && <span className="ui-tab-count">{t.count}</span>}
        </button>
      ))}
    </div>
  );
}

/** A custom tooltip for the few places that need more than the native `title`. */
export function Tooltip({ text, children, delayMs = 400 }: { text: ReactNode; children: ReactNode; delayMs?: number }) {
  const host = useRef<HTMLSpanElement>(null);
  const timer = useRef<ReturnType<typeof setTimeout> | undefined>(undefined);
  const [at, setAt] = useState<{ x: number; y: number } | null>(null);
  const show = () => {
    clearTimeout(timer.current);
    timer.current = setTimeout(() => {
      const r = host.current?.getBoundingClientRect();
      if (r) setAt({ x: r.left + r.width / 2, y: r.top });
    }, delayMs);
  };
  const hide = () => {
    clearTimeout(timer.current);
    setAt(null);
  };
  // An info mark has nothing of its own to focus and its words are nowhere else: the host takes the
  // focus and the name. `data-tip` is what the settings search reads.
  const help = isValidElement(children) && children.type === IconInfo;
  const words = typeof text === 'string' ? text : undefined;
  return (
    <span
      ref={host}
      className="ui-tooltip-host"
      tabIndex={help ? 0 : undefined}
      role={help ? 'img' : undefined}
      aria-label={help ? words : undefined}
      data-tip={words}
      onMouseEnter={show}
      onMouseLeave={hide}
      onFocus={show}
      onBlur={hide}
    >
      {children}
      {at &&
        createPortal(
          <span className="ui-tooltip" role="tooltip" style={{ left: at.x, top: at.y }}>
            {text}
          </span>,
          document.body,
        )}
    </span>
  );
}

export interface ToastProps {
  tone?: Tone;
  icon?: ReactNode;
  /** The bold line: name the thing. */
  children: ReactNode;
  /** One muted line under it. */
  detail?: ReactNode;
  /** Pressing the bold line, when there is somewhere to go. */
  onOpen?: () => void;
  action?: { label: string; hint?: string; onClick: () => void };
  onDismiss?: () => void;
  testId?: string;
  kind?: string;
}

/** The notice box: always opaque, a tone, a bold line, at most one button. */
export function Toast({ tone = 'plain', icon, children, detail, onOpen, action, onDismiss, testId = 'toast', kind }: ToastProps) {
  return (
    <div className="ui-toast" role={tone === 'danger' ? 'alert' : 'status'} data-testid={testId} data-kind={kind} data-tone={tone}>
      <Tile icon={icon ?? (tone === 'danger' ? <IconWarning size={16} /> : <IconInfo size={16} />)} />
      <div className="ui-toast-body">
        {onOpen ? (
          <button type="button" className="ui-toast-text" onClick={onOpen}>
            {children}
          </button>
        ) : (
          <div className="ui-toast-text">{children}</div>
        )}
        {detail && <div className="ui-toast-detail">{detail}</div>}
      </div>
      {action && (
        <Button small className="ui-toast-action" title={action.hint} onClick={action.onClick}>
          {action.label}
        </Button>
      )}
      {onDismiss && (
        <Button variant="icon" className="ui-toast-x" label="Dismiss" onClick={onDismiss}>
          <IconX size={15} />
        </Button>
      )}
    </div>
  );
}
