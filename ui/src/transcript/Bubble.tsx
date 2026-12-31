// A message as a bubble. One the person sent from the PC they are reading on is just the bubble;
// any other has a line at its foot, shown on hover, with who sent it or where from. The side, the colour and the icon say what kind of sender it is
// (sender.ts); the hover text says it in words. The time sits in the row's hover actions. Helm's own words are quiet lines instead: no bubble.

import { useEffect, useState, useSyncExternalStore, type ComponentType, type MouseEvent, type ReactNode } from 'react';
import type { MessageRow, TelegramSent } from '../api/types.ts';
import type { Run } from '../schedules/api.ts';
import { dateTimeText, nextRunWords, scheduleCardFacts } from '../schedules/model.ts';
import { scheduleStoreFor } from '../schedules/store.ts';
import { chatHref } from '../markdown/links.ts';
import { panelStore } from '../panel/registry.ts';
import { useShell } from '../shell/context.ts';
import { Button } from '../ui/index.ts';
import type { Rect } from '../ui/place.ts';
import { IconBell, IconChat, IconMic, IconMonitor, IconPage, IconPaperPlane, IconPeople, IconRemind, IconSpeaker, type IconProps } from '../ui/icons.tsx';
import type { sentRef } from './cards.ts';
import { Glyph } from './icons.tsx';
import { Markdown } from './Markdown.tsx';
import { MessageRefs } from './MessageRefs.tsx';
import type { RowContext } from './Rows.tsx';
import { messageTimeFull, messageTimeLabel } from './rowMeta.ts';
import { helmLine, isLong, summaryOf, type Sender, type SenderKind } from './sender.ts';
import { FactList, SenderCard, rectOf, useLineCard } from './SenderCard.tsx';
import { stripMarkdown } from './thinking.ts';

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
  sent: IconChat,
};

/** Whether a card is open: kept on the chat where the view tracks it (the same on every PC, and it survives the row scrolling away), else here. */
function useCardOpen(ctx: RowContext, rowId: number): [boolean, () => void] {
  const [local, setLocal] = useState(false);
  const open = ctx.openCards ? ctx.openCards.has(rowId) : local;
  return [open, () => (ctx.setCardOpen ? ctx.setCardOpen(rowId, !open) : setLocal(!open))];
}

const openChat = (ctx: RowContext, chatId: string) => ctx.onLink({ kind: 'chat', href: chatHref(chatId) });

function Line({
  kind,
  tip,
  timestamp,
  children,
  after,
  onHoverIn,
  onHoverOut,
  onPin,
  ownsCard,
  silent,
}: {
  kind: SenderKind | 'sent';
  tip: string;
  timestamp: number;
  children: ReactNode;
  after?: string;
  /** The pointer entered the line: preview its card. */
  onHoverIn?: (rect: Rect) => void;
  onHoverOut?: () => void;
  /** A click on the line itself (not on a button or a link): keep its card open. */
  onPin?: (rect: Rect) => void;
  /** This line owns a card: a click on it is this line's own business (pin or open), not a
   *  dismissal of whatever card is open. */
  ownsCard?: boolean;
  /** The card is open: the hover text would pop over it, so the line stays silent. */
  silent?: boolean;
}) {
  const Icon = ICON[kind];
  const known = timestamp > 0;
  return (
    <div
      className="sender-line"
      data-testid="sender-line"
      data-from={kind}
      data-card={ownsCard ? 'true' : undefined}
      title={silent ? undefined : known ? `${tip} · ${messageTimeFull(timestamp)}` : tip}
      onMouseEnter={onHoverIn ? (e) => onHoverIn(rectOf(e.currentTarget)) : undefined}
      onMouseLeave={onHoverOut}
      onClick={
        onPin
          ? (e) => {
              if ((e.target as Element).closest('button, a')) return;
              onPin(rectOf(e.currentTarget));
            }
          : undefined
      }
    >
      <Icon size={14} />
      {children}
      {after && <span data-testid="sender-next-run">· {after}</span>}
    </div>
  );
}

function Name({ onClick, children }: { onClick: (e: MouseEvent<HTMLButtonElement>) => void; children: ReactNode }) {
  return (
    <button type="button" className="sender-name" data-testid="sender-name" onClick={onClick}>
      {children}
    </button>
  );
}

/** A schedule's line: when it runs next, and its card behind its name — hover shows it, a click
 *  keeps it open. The card stands on the message alone when the schedule is not on this PC's list
 *  (another PC's chat, or a message that names none). */
function ScheduleLine({ sender, timestamp, ctx, rowId }: { sender: Sender; timestamp: number; ctx: RowContext; rowId: number }) {
  const shell = useShell();
  const store = scheduleStoreFor(shell.api, shell.bus);
  useEffect(() => store.start(), [store]);
  const list = useSyncExternalStore(store.subscribe, () => store.list);
  // A chat on another PC runs that PC's schedules, which this list does not hold.
  const schedule = ctx.remoteDevice ? undefined : list?.schedules.find((s) => s.id === sender.scheduleId);
  const card = useLineCard(String(rowId));
  const [lastRun, setLastRun] = useState<Run | null>(null);
  const [pauseError, setPauseError] = useState<string | null>(null);
  const [pausing, setPausing] = useState(false);
  // The newest run, read while the card is open; closed, it is read again on the next open.
  const openId = card.card ? (schedule?.id ?? '') : '';
  useEffect(() => {
    if (!openId) {
      setLastRun(null);
      return;
    }
    let on = true;
    store
      .runs(openId)
      .then((out) => {
        if (on) setLastRun(out.runs[0] ?? null);
      })
      .catch(() => {
        if (on) setLastRun(null);
      });
    return () => {
      on = false;
    };
  }, [openId, store]);
  const next = schedule ? nextRunWords(schedule, Date.now()) : '';
  const { facts, note } = scheduleCardFacts({ schedule, timestamp, lastRun, remoteDevice: ctx.remoteDevice, now: Date.now() });
  const by = sender.madeBy;
  const rows: [string, ReactNode][] = facts.map((f) => [f.label, f.value]);
  if (by) {
    rows.push([
      'Made by',
      <button
        key="by"
        type="button"
        className="sender-name"
        onClick={() => {
          card.dismiss();
          openChat(ctx, by.chatId);
        }}
      >
        {by.title}
      </button>,
    ]);
  }
  const pausable = schedule !== undefined && (schedule.state === 'active' || schedule.state === 'paused');
  const togglePause = async () => {
    if (!schedule || pausing) return;
    setPausing(true);
    setPauseError(null);
    try {
      await store.update({ scheduleId: schedule.id, revision: schedule.revision, paused: schedule.state === 'active' });
    } catch (e) {
      setPauseError(String((e as Error)?.message ?? e));
    } finally {
      setPausing(false);
    }
  };
  return (
    <>
      <Line
        kind="schedule"
        tip={sender.tip}
        timestamp={timestamp}
        after={next}
        onHoverIn={card.hover}
        onHoverOut={card.leave}
        onPin={card.pin}
        ownsCard
        silent={card.card !== null}
      >
        <Name onClick={(e) => card.pin(rectOf(e.currentTarget))}>{sender.name}</Name>
      </Line>
      {card.card && (
        <SenderCard
          anchor={card.card.anchor}
          testId="schedule-card"
          title={sender.name}
          onHold={card.hold}
          onLeave={card.leave}
          onDismiss={card.dismiss}
          footer={
            <>
              {pausable && (
                <Button variant="secondary" busy={pausing} onClick={() => void togglePause()}>
                  {schedule?.state === 'active' ? 'Pause' : 'Resume'}
                </Button>
              )}
              <Button
                variant="secondary"
                onClick={() => {
                  card.dismiss();
                  panelStore.openPlace('schedules');
                }}
              >
                Open schedules
              </Button>
            </>
          }
        >
          <FactList facts={rows} />
          {note && <div className="sender-card-note">{note}</div>}
          <div className="sender-card-text">
            <Markdown text={sender.text} onLink={(t) => ctx.onLink(t, ctx.chatId)} />
          </div>
          {pauseError && <div className="sender-card-error">{pauseError}</div>}
        </SenderCard>
      )}
    </>
  );
}

/** A message someone else wrote: the line, and the card with who, when and the whole text. */
function CarriedLine({ sender, timestamp, ctx, rowId }: { sender: Sender; timestamp: number; ctx: RowContext; rowId: number }) {
  const card = useLineCard(String(rowId));
  const chatId = sender.chatId;
  return (
    <>
      <Line
        kind={sender.kind}
        tip={sender.tip}
        timestamp={timestamp}
        onHoverIn={card.hover}
        onHoverOut={card.leave}
        onPin={card.pin}
        ownsCard
        silent={card.card !== null}
      >
        {sender.kind === 'chat' && <span>From</span>}
        {chatId ? <Name onClick={() => openChat(ctx, chatId)}>{sender.name}</Name> : <b>{sender.name}</b>}
        {sender.rest && <span>{sender.rest}</span>}
      </Line>
      {card.card && (
        <SenderCard
          anchor={card.card.anchor}
          testId="sender-card"
          title={sender.name}
          subtitle={sender.rest || undefined}
          onHold={card.hold}
          onLeave={card.leave}
          onDismiss={card.dismiss}
          footer={
            chatId ? (
              <Button
                variant="secondary"
                onClick={() => {
                  card.dismiss();
                  openChat(ctx, chatId);
                }}
              >
                Open chat
              </Button>
            ) : undefined
          }
        >
          <FactList facts={[['When', dateTimeText(timestamp)]]} />
          <div className="sender-card-text">
            <Markdown text={sender.text} onLink={(t) => ctx.onLink(t, ctx.chatId)} />
          </div>
        </SenderCard>
      )}
    </>
  );
}

/** Who sent a message, and from where. */
export function SenderLine({ sender, timestamp, ctx, rowId }: { sender: Sender; timestamp: number; ctx: RowContext; rowId: number }) {
  const chatId = sender.chatId;
  if (sender.kind === 'schedule') return <ScheduleLine sender={sender} timestamp={timestamp} ctx={ctx} rowId={rowId} />;
  // Another chat's or a household member's message carries a card: who, when, the whole text.
  if (sender.side === 'them' && (sender.kind === 'chat' || sender.kind === 'person')) {
    return <CarriedLine sender={sender} timestamp={timestamp} ctx={ctx} rowId={rowId} />;
  }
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
      <div
        className={long && !open && !short ? 'bubble-cut' : undefined}
        data-testid={!open && short ? 'bubble-summary' : undefined}
      >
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

/** A message someone else wrote, or one a page wrote for the person. A carried message from
 * another chat is summarised by its first sentence until "Show all", so a report reads as its
 * one line and not as its wall of technical text. */
export function SaidBubble({ row, sender, ctx }: { row: MessageRow; sender: Sender; ctx: RowContext }) {
  const overview = sender.kind === 'page' ? (row.details?.pageOverview ?? '').trim() : '';
  const short = overview || (sender.kind === 'chat' ? (summaryOf(sender.text) ?? undefined) : undefined);
  return (
    <div className="bubble" data-testid="said-bubble" title={messageTimeLabel(row.timestamp, Date.now())}>
      <Words text={sender.text} {...(short && isLong(sender.text) ? { short } : {})} row={row} ctx={ctx} />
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
      <div className="said-stack">
        <div className="bubble is-link" data-testid="said-bubble" onClick={open}>
          <Words text={sent.text} row={row} ctx={ctx} />
        </div>
        <div className="said-foot">
          <Line kind="sent" tip="This chat sent it there" timestamp={row.timestamp}>
            <span>To</span>
            <Name onClick={() => openChat(ctx, sent.chatId)}>{sent.title}</Name>
          </Line>
        </div>
      </div>
    </div>
  );
}

/** A message that went to the person's phone on Telegram, as their Telegram chat shows it: the
 * whole text as it was written for Telegram — its bold, italics and folded quotes render here —
 * the sending chat's title a link back to it, and the file as a chip. Rows written before the
 * message was carried whole show the old muted line instead. */
export function TelegramSentBubble({ sent, row, ctx }: { sent: TelegramSent; row: MessageRow; ctx: RowContext }) {
  const fromChat = sent.fromChat;
  const refs = sent.file
    ? [{ kind: 'file', name: sent.file.name, target: sent.file.path }]
    : undefined;
  return (
    <div className="said-stack">
      <Line kind="telegram" tip="Sent to the person's phone on Telegram" timestamp={row.timestamp}>
        <span>Sent to you on Telegram by</span>
        {fromChat ? (
          <Name onClick={() => openChat(ctx, fromChat)}>{sent.from}</Name>
        ) : (
          <b>{sent.from}</b>
        )}
      </Line>
      <div className="bubble" data-testid="telegram-sent-bubble" title={messageTimeLabel(row.timestamp, Date.now())}>
        <Markdown text={sent.text} onLink={(t) => ctx.onLink(t, row.chatId)} />
        <MessageRefs refs={refs} />
      </div>
    </div>
  );
}

/**
 * One quiet line in the flow with its text behind it: a mark in the timeline, not a message. A
 * click opens the text in the flow. With a `card`, hover shows it as a preview only while folded:
 * the click belongs to the text below, so there is nothing for a click to pin, and it takes the
 * preview away.
 */
function QuietLine({
  rowId,
  ctx,
  testId,
  count,
  head,
  body,
  card,
}: {
  /** The row the line is open or folded under. */
  rowId: number;
  ctx: RowContext;
  testId: string;
  count?: number;
  head: ReactNode;
  body: ReactNode;
  card?: { title: string; text: ReactNode; footer?: (dismiss: () => void) => ReactNode };
}) {
  const [open, toggle] = useCardOpen(ctx, rowId);
  const line = useLineCard(String(rowId));
  return (
    <div
      className={`helm-line${open ? ' open' : ''}`}
      data-testid={testId}
      data-count={count}
      data-card={card ? 'true' : undefined}
      onMouseEnter={card && !open ? (e) => line.hover(rectOf(e.currentTarget)) : undefined}
      onMouseLeave={card ? line.leave : undefined}
    >
      <button
        type="button"
        className="helm-line-head"
        data-testid={`${testId}-toggle`}
        onClick={() => {
          line.dismiss();
          toggle();
        }}
        aria-expanded={open}
      >
        <Glyph name="chevron" size={11} className="helm-line-chevron" />
        {head}
      </button>
      {open && (
        <div className="helm-line-body" data-testid={`${testId}-body`}>
          {body}
        </div>
      )}
      {card && line.card && (
        <SenderCard anchor={line.card.anchor} testId="sender-card" title={card.title} onHold={line.hold} onLeave={line.leave} onDismiss={line.dismiss} footer={card.footer?.(line.dismiss)}>
          <div className="sender-card-text helm-card-notes">{card.text}</div>
        </SenderCard>
      )}
    </div>
  );
}

/** What the line of a nudge leaves for the full text: the question it stands in for. */
const lineWords = (text: string) => text.replace(/\s*\(You were about to ask:[\s\S]*$/, '');

/** Helm's notes to the agent as one quiet line: the start of the newest, and how many share it. The
 *  text behind it is each note in full; the card also says when each arrived. */
export function HelmLine({ rows, ctx }: { rows: MessageRow[]; ctx: RowContext }) {
  const newest = rows[rows.length - 1]!;
  const watched = newest.details?.waitChat;
  const words = (r: MessageRow) => <Markdown text={helmLine(r) ?? r.text} onLink={(t) => ctx.onLink(t, r.chatId)} />;
  return (
    <QuietLine
      // Kept under the first note, so the line stays open when another one joins it.
      rowId={rows[0]!.id}
      ctx={ctx}
      testId="helm-line"
      count={rows.length}
      head={
        <>
          <span className="helm-line-text">Helm: {lineWords(helmLine(newest) ?? newest.text)}</span>
          {rows.length > 1 && <span title={`Helm sent ${rows.length} of these in a row`}>×{rows.length}</span>}
        </>
      }
      body={rows.map((r) => (
        <div key={r.id} className="helm-line-message" title={messageTimeLabel(r.timestamp, Date.now())}>
          {words(r)}
        </div>
      ))}
      card={{
        title: 'Helm',
        text: rows.map((r) => (
          <div key={r.id} className="helm-card-note">
            {words(r)}
            <div className="sender-card-when">{messageTimeLabel(r.timestamp, Date.now())}</div>
          </div>
        )),
        footer: watched
          ? (dismiss) => (
              <Button
                variant="secondary"
                onClick={() => {
                  dismiss();
                  openChat(ctx, watched.chatId);
                }}
              >
                Open {watched.title}
              </Button>
            )
          : undefined,
      }}
    />
  );
}

/** A roll-over's own words as one quiet line: the request that asks the old chat for its hand-off,
 *  and the brief that opens the new session. */
export function RolloverLine({ row, ctx }: { row: MessageRow; ctx: RowContext }) {
  return (
    <QuietLine
      rowId={row.id}
      ctx={ctx}
      testId="rollover-collapse"
      head={<span className="helm-line-text">Rollover message · {summaryOf(stripMarkdown(row.text))}</span>}
      body={<Markdown text={row.text} onLink={(t) => ctx.onLink(t, row.chatId)} />}
    />
  );
}

/** The roll-over notice: one sentence under a rule that marks where the roll-over began. The dotted
 *  underline says it has more: hover shows a card with the sizes and why, and a click keeps it open.
 *  A size that says never, or a window nobody knows, leaves its line out. */
export function RolloverNotice({ row }: { row: MessageRow }) {
  const line = useLineCard(String(row.id));
  const roll = row.details?.roll;
  const tokens = (n: number) => `${n.toLocaleString()} tokens`;
  const facts: [string, ReactNode][] = roll
    ? [
        ['Context reached', tokens(roll.tokens)],
        ...(roll.at != null ? [['Rolls over at', tokens(roll.at)] as [string, ReactNode]] : []),
        ...(roll.window != null ? [['Model can hold', tokens(roll.window)] as [string, ReactNode]] : []),
      ]
    : [];
  return (
    <>
      <button
        type="button"
        className="rollover-text"
        data-testid="rollover-notice-text"
        data-card="true"
        onMouseEnter={(e) => line.hover(rectOf(e.currentTarget))}
        onMouseLeave={line.leave}
        onClick={(e) => line.pin(rectOf(e.currentTarget))}
      >
        {row.text}
      </button>
      {line.card && (
        <SenderCard anchor={line.card.anchor} testId="rollover-card" title="Why this chat rolled over" onHold={line.hold} onLeave={line.leave} onDismiss={line.dismiss}>
          <FactList facts={facts} />
          <div className="sender-card-note">
            Every turn re-reads the whole chat, so a long one gets slower, costs more and loses track of details. If this happens too often, raise the size from the context gauge under the message box.
          </div>
        </SenderCard>
      )}
    </>
  );
}
