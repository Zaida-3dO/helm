// The ask card's frame and parts: the coloured head with what kind of card it is, the question, the
// numbered options, the "Something else…" line and the foot with its buttons. Questions, approvals,
// plans and the decisions Helm took for the user are all drawn with these.

import type { ButtonHTMLAttributes, HTMLAttributes, ReactNode, Ref } from 'react';
import { Button } from '../ui/index.ts';
import { IconHelp, IconHourglass, IconMinus, IconPlan, IconSend, IconShield, IconX } from '../ui/icons.tsx';
import { handleLink } from '../panel/links.ts';
import { chatHref } from '../markdown/links.ts';
import { KIND_LABEL, type AskKind, type From } from './model.ts';
import './ask.css';

export function AskIcon({ kind, expired, size = 15 }: { kind: AskKind; expired?: boolean; size?: number }) {
  const Icon = expired ? IconHourglass : kind === 'question' ? IconHelp : kind === 'plan' ? IconPlan : IconShield;
  return <Icon size={size} />;
}

export interface AskFrameProps extends Omit<HTMLAttributes<HTMLDivElement>, 'title'> {
  kind: AskKind;
  /** The head's own words instead of the kind's ("Expired at 11:20"). */
  label?: string;
  /** What stands beside the kind: "1 of 2", "expires in 24 min". */
  meta?: ReactNode;
  title: ReactNode;
  /** The chat that asked, where it is not the open one. */
  by?: From;
  expired?: boolean;
  /** The minus: the card waits in the bottom row. */
  onPutAway?: () => void;
  /** The cross on an expired card: it is gone for good. */
  onClear?: () => void;
  foot?: ReactNode;
  children?: ReactNode;
  boxRef?: Ref<HTMLDivElement>;
}

export function AskFrame({ kind, label, meta, title, by, expired, onPutAway, onClear, foot, children, boxRef, className, ...rest }: AskFrameProps) {
  return (
    <div ref={boxRef} role="group" aria-label={KIND_LABEL[kind]} tabIndex={-1} className={`ask${className ? ` ${className}` : ''}`} data-kind={kind} data-expired={expired || undefined} {...rest}>
      <header className="ask-head">
        <strong>
          <AskIcon kind={kind} expired={expired} />
          {label ?? KIND_LABEL[kind]}
        </strong>
        {meta && <span className="tabular">{meta}</span>}
        {onPutAway && (
          <Button variant="icon" label="Put it away for now" data-testid="ask-put-away" onClick={onPutAway}>
            <IconMinus size={15} />
          </Button>
        )}
        {onClear && (
          <Button variant="icon" label="Clear" data-testid="ask-clear" onClick={onClear}>
            <IconX size={15} />
          </Button>
        )}
      </header>
      <div className="ask-body">
        {by && (
          <div className="ask-by">
            Asked by{' '}
            <button type="button" className="ask-by-chat" data-testid="ask-by" data-chat-id={by.chatId} title="Open that chat" onClick={() => void handleLink({ kind: 'chat', href: chatHref(by.chatId) }, { chatId: by.chatId })}>
              {by.title}
            </button>
          </div>
        )}
        <div className="ask-title" dir="auto">
          {title}
        </div>
        {children}
      </div>
      {foot && <footer className="ask-foot">{foot}</footer>}
    </div>
  );
}

/** The one line that says why: the word in the second colour, then the reason. */
export function AskWhy({ label = 'Reason:', tip, children }: { label?: string; tip?: string; children: ReactNode }) {
  return (
    <div className="ask-why" title={tip} dir="auto">
      <b>{label}</b> {children}
    </div>
  );
}

export interface AskOptionProps extends ButtonHTMLAttributes<HTMLButtonElement> {
  n: number;
  label: string;
  desc?: string;
  /** What speaks for and against it, in one line. */
  points?: string;
  /** Why it is the one to take, under it. */
  why?: string;
  /** What is said of it at its right end: Recommended, Your answer. */
  chip?: string | null;
  slotRef?: Ref<HTMLButtonElement>;
}

export function AskOption({ n, label, desc, points, why, chip, slotRef, className, ...rest }: AskOptionProps) {
  return (
    <button type="button" ref={slotRef} className={`ask-option${className ? ` ${className}` : ''}`} {...rest}>
      <kbd aria-hidden="true">{n < 9 ? n + 1 : ''}</kbd>
      <span className="ask-option-text">
        <span className="ask-option-label">{label}</span>
        {desc && <span className="ask-option-desc">{desc}</span>}
        {points && <span className="ask-option-desc">{points}</span>}
        {why && (
          <span className="ask-option-why" title={why}>
            <b>Why:</b> {why}
          </span>
        )}
      </span>
      {chip && <span className="ask-option-chip">{chip}</span>}
    </button>
  );
}

/** "Something else…": the user's own answer, sent with Enter or the arrow. */
export function AskOther({ value, onChange, onSend, secret, disabled, inputId, sendId }: { value: string; onChange: (v: string) => void; onSend: () => void; secret?: boolean; disabled?: boolean; inputId: string; sendId: string }) {
  const ready = value.trim() !== '' && !disabled;
  return (
    <form
      className="ask-other"
      onSubmit={(e) => {
        e.preventDefault();
        if (ready) onSend();
      }}
    >
      <input className="ui-input" value={value} onChange={(e) => onChange(e.target.value)} placeholder="Something else…" type={secret ? 'password' : 'text'} data-testid={inputId} aria-label="Your own answer" />
      {ready && (
        <Button type="submit" variant="primary" label="Send this answer" data-testid={sendId} data-option="(other)">
          <IconSend size={14} />
        </Button>
      )}
    </form>
  );
}
