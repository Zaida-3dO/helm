// In-flight messages: messages on their way (Sending), messages Claude holds unread (Pending, with
// the reason it waits — a queue hold's own line when there is one) with Withdraw, or with Start
// anyway while the start waits on Claude's plan usage, and messages known unsent (Not sent / Not
// delivered) with Recover to the composer. Nothing sits here waiting for a turn to end. Each bubble shows the
// message's pictures and file references, as a sent bubble does: a message's attachments are
// visible from the moment it is sent to the moment it settles. A message whose own row is already in
// the transcript (a prompt that opens a turn is written as saved the moment it is handed over) is not
// listed a second time: the row is the message. They are drawn as the last items of
// the transcript (QueueItem); QueueList stacks the same items under it for a transcript that is
// not at its newest page.

import type { ChatOps } from '../api/ops.ts';
import type { MessageRow, Submission, ThreadState } from '../api/types.ts';
import type { RemoteChatOps } from '../api/devices.ts';
import { Glyph } from '../transcript/icons.tsx';
import { MessageImages } from '../transcript/MessageImages.tsx';
import { MessageRefs } from '../transcript/MessageRefs.tsx';
import { moreWeekLabel } from '../queue/model.ts';
import { inFlightView, type ClaudeHold, type InFlightView, type Reader } from './inFlight.ts';
import { composerApi } from './slots.ts';
import { useNowTick } from './useNowTick.ts';

export interface QueueListProps {
  pending: Submission[];
  thread: ThreadState | null;
  ops: ChatOps;
  chatId: string;
  /** A chat on another device whose host cannot take queue actions right now: the queue shows
   * unchanged. With a live host pass `devOps` instead and the actions cross the wire. */
  readOnly?: boolean;
  /** A chat on another device, and its live host answers: Withdraw and Recover travel there. */
  devOps?: RemoteChatOps;
  /** Why an unread message waits (`waitReason`, or a queue hold's `holdLine`). */
  reason?: string;
  /** Which rule on Claude's limits holds the chat's start (`claudeHold`). */
  claudeHold?: ClaudeHold | null;
  /** The rows the transcript holds: a message with its own row there is not listed again. */
  rows?: readonly MessageRow[];
  /** The chat's model, so the waiting sentence names it instead of Claude on a local chat. */
  reader?: Reader;
  /** Its saved messages wait on purpose (a card hold or a picture): no Send again. */
  held?: boolean;
}

const DEFAULT_CAPS = { withdraw: false, deliverNow: false, stopTool: false, compact: false };

/** Withdraw and Recover: the host moves the text into the stored draft and sends a `chat` event
 * with the newer draft revision, which the composer picks up. The message's images and files
 * go back to the chat's unstaged set, and restore() stages them in the composer from there.
 * For a chat that runs on another PC the action travels there; Withdraw and Recover put the message's own
 * text into this PC's composer (the pictures already sit on the other PC, next to the chat). */
function queueAction(ops: ChatOps, chatId: string, devOps?: RemoteChatOps) {
  return (s: Submission, action: 'withdraw' | 'recover') =>
    (devOps ? devOps.submissionAction(chatId, s.id, action) : ops.submissionAction(s.id, action))
      .then(() => {
        if (devOps) {
          composerApi(chatId).insert(s.text);
        } else {
          composerApi(chatId).restore();
        }
      })
      .catch(() => undefined);
}

export function QueueItem({ item, ops, chatId, readOnly = false, devOps }: { item: InFlightView; ops: ChatOps; chatId: string; readOnly?: boolean; devOps?: RemoteChatOps }) {
  const act = queueAction(ops, chatId, devOps);
  const { submission: s, state, label, reason, tone, actions } = item;
  return (
    <div className={`queue-item q-${state} tone-${tone}`} data-testid="queue-item" data-state={state} data-tone={tone} data-submission={s.id}>
      <div className="queue-pill">
        <Glyph name={tone === 'error' ? 'alert' : 'clock'} size={12} />
        <span className="queue-label" data-testid={state === 'pending' ? 'queue-pending' : undefined}>
          {label}
        </span>
        {reason && (
          <span className="queue-reason" data-testid="queue-reason">
            {reason}
          </span>
        )}
        {!readOnly && actions.includes('withdraw') && (
          <button type="button" className="pill-btn" data-testid="queue-withdraw" onMouseDown={(e) => e.preventDefault()} onClick={() => void act(s, 'withdraw')}>
            Withdraw
          </button>
        )}
        {!readOnly && actions.includes('recover') && (
          <button type="button" className="pill-btn" data-testid="queue-recover" title="Move the text back to the composer" onMouseDown={(e) => e.preventDefault()} onClick={() => void act(s, 'recover')}>
            Recover
          </button>
        )}
        {/* The chat's start is held by Claude's plan usage: the user's override opens this
            waiting send once. It rides the chat's own ops, so on a chat that runs on another
            PC (live devOps) the button stays back — that hold can only be forced from the
            chat's own PC, where its queue lives. */}
        {!readOnly && !devOps && actions.includes('startAnyway') && (
          <button type="button" className="pill-btn" data-testid="queue-start-anyway" title="Start this chat now, even while Claude's plan limit holds it" onMouseDown={(e) => e.preventDefault()} onClick={() => void ops.startAnyway(chatId).catch(() => undefined)}>
            Start anyway
          </button>
        )}
        {!readOnly && !devOps && actions.includes('moreWeek') && (
          <button type="button" className="pill-btn" data-testid="queue-more-week" title="Until the week resets" onMouseDown={(e) => e.preventDefault()} onClick={() => void ops.moreWeek(chatId, item.nextShare!).catch(() => undefined)}>
            {moreWeekLabel(item.nextShare!)}
          </button>
        )}
        {/* A saved message nothing is handing over, on a chat that is doing nothing: the host
            hands the chat's saved messages over again (it does the same by itself after a
            while). Like Start anyway it runs on the chat's own PC. */}
        {!readOnly && !devOps && actions.includes('resend') && (
          <button type="button" className="pill-btn" data-testid="queue-resend" title="Hand this message over again" onMouseDown={(e) => e.preventDefault()} onClick={() => void ops.sendAgain(chatId).catch(() => undefined)}>
            Send again
          </button>
        )}
      </div>
      <div className="queue-bubble" data-page={s.pageTitle || undefined}>
        {s.pageTitle && (
          <div className="queue-page-head" data-testid="queue-page-card">
            From page: {s.pageTitle}
          </div>
        )}
        <span className="queue-text">{s.pageTitle ? s.pageOverview || s.text : s.text}</span>
        <MessageImages chatId={chatId} images={s.images} />
        <MessageRefs refs={s.refs} />
      </div>
    </div>
  );
}

/** The in-flight messages of a chat, ready to show; empty when none is. `now` is the clock the
 * list is read against: with it, a saved message on a chat that is doing nothing offers Send again. */
export function inFlightItems(pending: Submission[], thread: ThreadState | null, reason?: string | null, rows?: readonly MessageRow[], claudeHold?: ClaudeHold | null, now?: number, reader?: Reader, held?: boolean): InFlightView[] {
  const quiet = thread && now != null && !['starting', 'running', 'stopping'].includes(thread.status) ? { now } : undefined;
  return inFlightView(pending, { capabilities: thread?.capabilities ?? DEFAULT_CAPS, reason: reason ?? undefined, claudeHold, quiet, rows, reader, held });
}

export function QueueList({ pending, thread, ops, chatId, readOnly = false, devOps, reason, claudeHold, rows, reader, held }: QueueListProps) {
  const now = useNowTick(pending.length > 0);
  const items = inFlightItems(pending, thread, reason, rows, claudeHold, now, reader, held);
  if (!items.length) return null;
  return (
    <div className="queue" data-testid="queue">
      {items.map((item) => (
        <QueueItem key={item.submission.id} item={item} ops={ops} chatId={chatId} readOnly={readOnly} devOps={devOps} />
      ))}
    </div>
  );
}
