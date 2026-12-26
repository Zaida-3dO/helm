// A message as a bubble. One the person sent from here is just the bubble; any other has a line
// above it with who sent it and when. The side, the colour and the icon say what kind of sender it
// is (sender.ts); the hover text says it in words.

import { Fragment, useEffect, useState, useSyncExternalStore, type ComponentType, type MouseEvent, type ReactNode } from 'react';
import type { MessageRow } from '../api/types.ts';
import { dateTimeText, endSummary, nextRunWords, statusText, timingText } from '../schedules/model.ts';
import { scheduleStoreFor } from '../schedules/store.ts';
import { chatHref } from '../markdown/links.ts';
import { panelStore } from '../panel/registry.ts';
import { useShell } from '../shell/context.ts';
import { AnchoredDialog, Button } from '../ui/index.ts';
import { IconArrowUpRight, IconBell, IconChat, IconMic, IconMonitor, IconPage, IconPaperPlane, IconPeople, IconRemind, IconSpeaker, type IconProps } from '../ui/icons.tsx';
import type { sentRef } from './cards.ts';
import { Glyph } from './icons.tsx';
import { Markdown } from './Markdown.tsx';
import type { RowContext } from './Rows.tsx';
import { messageTimeFull, messageTimeLabel, messageTimeShort } from './rowMeta.ts';
import { helmLine, isLong, type Sender, type SenderKind } from './sender.ts';

const ICON: Record<SenderKind | 'sent', ComponentType<IconProps>> = {
  telegram: IconPaperPlane,
  voice: IconMic,
  speaker: IconSpeaker,
  pc: IconMonitor,
  page: IconPage,
  person: IconPeople,
  chat: IconChat,
  schedule: IconRemind,
  helm: IconBell,
  sent: IconArrowUpRight,
};

/** Whether a card is open: kept on the chat where the view tracks it (the same on every PC, and it survives the row scrolling away), else here. */
function useCardOpen(ctx: RowContext, rowId: number): [boolean, () => void] {
  const [local, setLocal] = useState(false);
  const open = ctx.openCards ? ctx.openCards.has(rowId) : local;
  return [open, () => (ctx.setCardOpen ? ctx.setCardOpen(rowId, !open) : setLocal(!open))];
}

const openChat = (ctx: RowContext, chatId: string) => ctx.onLink({ kind: 'chat', href: chatHref(chatId) });

function Line({ kind, tip, timestamp, children, after }: { kind: SenderKind | 'sent'; tip: string; timestamp: number; children: ReactNode; after?: string }) {
  const Icon = ICON[kind];
  const timed = timestamp > 0;
  return (
    <div className="sender-line" data-testid="sender-line" data-from={kind} title={timed ? `${tip} · ${messageTimeFull(timestamp)}` : tip}>
      <Icon size={14} />
      {children}
      {timed && <span className="num">{messageTimeShort(timestamp, Date.now())}</span>}
      {after && <span data-testid="sender-next-run">· {after}</span>}
    </div>
  );
}

function Name({ onClick, children }: { onClick: (at: DOMRect) => void; children: ReactNode }) {
  return (
    <button type="button" className="sender-name" data-testid="sender-name" onClick={(e) => onClick(e.currentTarget.getBoundingClientRect())}>
      {children}
    </button>
  );
}

/** A schedule's line: when it runs next, and its details behind its name. */
function ScheduleLine({ sender, timestamp, ctx }: { sender: Sender; timestamp: number; ctx: RowContext }) {
  const shell = useShell();
  const store = scheduleStoreFor(shell.api, shell.bus);
  useEffect(() => store.start(), [store]);
  const list = useSyncExternalStore(store.subscribe, () => store.list);
  // A chat on another PC runs that PC's schedules, which this list does not hold.
  const schedule = ctx.remoteDevice ? undefined : list?.schedules.find((s) => s.id === sender.scheduleId);
  const [anchor, setAnchor] = useState<DOMRect | null>(null);
  const close = () => setAnchor(null);
  const by = sender.madeBy;
  const next = schedule ? nextRunWords(schedule, Date.now()) : '';
  const facts: [string, ReactNode][] = [];
  if (schedule) {
    facts.push(['Runs', timingText(schedule.definition.timing)]);
    facts.push(['Next', schedule.state === 'active' && schedule.nextRunAt !== null ? dateTimeText(schedule.nextRunAt) : statusText(schedule, Date.now())]);
    const ends = endSummary(schedule.definition, schedule.runCount);
    if (ends) facts.push(['Ends', ends.replace(/^Ends /, '')]);
  }
  if (by) {
    const go = () => {
      close();
      openChat(ctx, by.chatId);
    };
    facts.push([
      'Made by',
      <button key="by" type="button" className="sender-name" onClick={go}>
        {by.title}
      </button>,
    ]);
  }
  return (
    <>
      <Line kind="schedule" tip={sender.tip} timestamp={timestamp} after={next}>
        {facts.length > 0 ? <Name onClick={setAnchor}>{sender.name}</Name> : <b>{sender.name}</b>}
      </Line>
      {anchor && (
        <AnchoredDialog
          title={sender.name}
          anchor={anchor}
          onClose={close}
          testId="schedule-card"
          footer={
            <Button
              variant="secondary"
              onClick={() => {
                close();
                panelStore.openPlace('schedules');
              }}
            >
              Open schedules
            </Button>
          }
        >
          <dl className="schedule-facts">
            {facts.map(([k, v]) => (
              <Fragment key={k}>
                <dt>{k}</dt>
                <dd>{v}</dd>
              </Fragment>
            ))}
          </dl>
        </AnchoredDialog>
      )}
    </>
  );
}

/** Who sent a message, from where and when. */
export function SenderLine({ sender, timestamp, ctx }: { sender: Sender; timestamp: number; ctx: RowContext }) {
  const chatId = sender.chatId;
  if (sender.kind === 'schedule') return <ScheduleLine sender={sender} timestamp={timestamp} ctx={ctx} />;
  return (
    <Line kind={sender.kind} tip={sender.tip} timestamp={timestamp}>
      {chatId ? <Name onClick={() => openChat(ctx, chatId)}>{sender.name}</Name> : <b>{sender.name}</b>}
      {sender.rest && <span>{sender.rest}</span>}
      {sender.place && <b>{sender.place}</b>}
    </Line>
  );
}

/** The words of a message: a long one shows its start, or `short`, until "Show all". */
function Words({ text, short, row, ctx }: { text: string; short?: string; row: MessageRow; ctx: RowContext }) {
  const [open, toggle] = useCardOpen(ctx, row.id);
  const long = isLong(text) || !!short;
  return (
    <>
      <div className={long && !open && !short ? 'bubble-cut' : undefined}>
        <Markdown text={!open && short ? short : text} onLink={(t) => ctx.onLink(t, row.chatId)} />
      </div>
      {long && (
        <button type="button" className="bubble-more" data-testid="bubble-more" aria-expanded={open} onClick={toggle}>
          {open ? 'Show less' : 'Show all'}
        </button>
      )}
    </>
  );
}

/** A message someone else wrote, or one a page wrote for the person. */
export function SaidBubble({ row, sender, ctx }: { row: MessageRow; sender: Sender; ctx: RowContext }) {
  const overview = sender.kind === 'page' ? (row.details?.pageOverview ?? '').trim() : '';
  return (
    <div className="bubble" data-testid="said-bubble" title={messageTimeLabel(row.timestamp, Date.now())}>
      <Words text={sender.text} {...(overview && isLong(sender.text) ? { short: overview } : {})} row={row} ctx={ctx} />
    </div>
  );
}

/** A message this chat sent to another: its name and a click on the bubble open that chat. */
export function SentBubble({ sent, row, ctx }: { sent: NonNullable<ReturnType<typeof sentRef>>; row: MessageRow; ctx: RowContext }) {
  const open = (e: MouseEvent) => {
    if ((e.target as Element).closest('a, button') || getSelection()?.toString()) return;
    openChat(ctx, sent.chatId);
  };
  return (
    <div className="said-by-me" data-tone="second" data-testid="sent-message">
      <Line kind="sent" tip="This chat sent it" timestamp={row.timestamp}>
        <span>Sent to</span>
        <Name onClick={() => openChat(ctx, sent.chatId)}>{sent.title}</Name>
      </Line>
      <div className="bubble is-link" data-testid="said-bubble" onClick={open}>
        <Words text={sent.text} row={row} ctx={ctx} />
      </div>
    </div>
  );
}

/** What the line of a nudge leaves for the full text: the question it stands in for. */
const lineWords = (text: string) => text.replace(/\s*\(You were about to ask:[\s\S]*$/, '');

/**
 * Helm's notes to the agent as one quiet line: the start of the newest, and how many share it. A
 * click opens the full text of each.
 */
export function HelmLine({ rows, ctx }: { rows: MessageRow[]; ctx: RowContext }) {
  const newest = rows[rows.length - 1]!;
  // Kept under the first note, so the line stays open when another one joins it.
  const [open, toggle] = useCardOpen(ctx, rows[0]!.id);
  return (
    <div className={`helm-line${open ? ' open' : ''}`} data-testid="helm-line" data-count={rows.length}>
      <button type="button" className="helm-line-head" data-testid="helm-line-toggle" onClick={toggle} aria-expanded={open}>
        <Glyph name="chevron" size={11} className="helm-line-chevron" />
        <span className="helm-line-text">Helm: {lineWords(helmLine(newest) ?? newest.text)}</span>
        {rows.length > 1 && <span title={`Helm sent ${rows.length} of these in a row`}>×{rows.length}</span>}
      </button>
      {open && (
        <div className="helm-line-body" data-testid="helm-line-body">
          {rows.map((r) => (
            <div key={r.id} className="helm-line-message" title={messageTimeLabel(r.timestamp, Date.now())}>
              <Markdown text={helmLine(r) ?? r.text} onLink={(t) => ctx.onLink(t, r.chatId)} />
            </div>
          ))}
        </div>
      )}
    </div>
  );
}
