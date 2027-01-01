// The transcript: rows laid out into turns with folded work, rendered in the
// virtualised list.

import { useEffect, useMemo, useRef, useState } from 'react';
import type { ChatOps } from '../api/ops.ts';
import type { RemoteChatOps } from '../api/devices.ts';
import type { ChatState, MessageRow, SessionMark, Submission, ThreadState } from '../api/types.ts';
import { claudeHold, holdLine, waitReason, type Reader } from '../composer/inFlight.ts';
import { useNowTick } from '../composer/useNowTick.ts';
import { QueueItem, inFlightItems } from '../composer/QueueList.tsx';
import { FoldRow, NudgeLine, ProgressLine, Row, type RowContext } from './Rows.tsx';
import { VirtualList, type VirtualListProps } from './VirtualList.tsx';
import { messageTimeFull, skillsByReply } from './rowMeta.ts';
import { estimateItem, layout, opensTurn, revealKey, type Item } from './workBlocks.ts';
import { AgentGroup } from './subagents/AgentGroup.tsx';

export interface TranscriptProps {
  rows: MessageRow[];
  live: boolean;
  hasOlder: boolean;
  ctx: RowContext;
  onLoadOlder: () => Promise<void>;
  hasNewer: boolean;
  onLoadNewer: () => Promise<void>;
  onJumpLatest: () => Promise<void>;
  onFollowChange: (following: boolean) => void;
  jumpToRowId?: number | null;
  /** Changes when the transcript should jump to the newest message and follow it (the reader sent one). */
  scrollSignal?: number;
  /** Where the reader was when they left this chat, and where they are as they leave (VirtualList). */
  resume?: VirtualListProps['resume'];
  /** Which rows are inside a closed work group, by that group's key. */
  onFolded?: (folded: ReadonlyMap<number, string>) => void;
  onLeave?: VirtualListProps['onLeave'];
  /** Where the loaded rows meet a roll-over session boundary; each meeting draws a divider. */
  sessionMarks?: SessionMark[];
  /**
   * Messages in flight, shown as the last items of the flow (their keys start `q:`). Leave out for
   * a transcript that is not at its newest page: they could not sit at the end of it.
   */
  queue?: { pending: Submission[]; thread: ThreadState | null; ops: ChatOps; readOnly: boolean; devOps?: RemoteChatOps; chatState?: ChatState | null; reader?: Reader; held?: boolean };
}

/** A queued message's height before it is measured: a pill and a short bubble. */
const QUEUED_ESTIMATE = 96;

function itemKey(i: Item): string {
  return i.kind === 'row' ? `r:${i.row.id}` : i.key;
}

/** The thin divider where two sessions of a roll-over stack meet: where the new session starts,
 * and when. The date's hover says the full time and date. */
function SessionDivider({ rolledOverAt }: { rolledOverAt: number }) {
  const when = rolledOverAt ? new Date(rolledOverAt).toLocaleDateString(undefined, { year: 'numeric', month: 'short', day: 'numeric' }) : '';
  return (
    <div className="session-divider" data-testid="session-divider">
      <span>
        New session starts here
        {when && (
          <>
            {' · '}
            <span data-testid="session-divider-date" className="session-date" title={messageTimeFull(rolledOverAt)}>
              rolled over {when}
            </span>
          </>
        )}
      </span>
    </div>
  );
}

export function Transcript({ onFolded, rows, live, hasOlder, ctx, onLoadOlder, hasNewer, onLoadNewer, onJumpLatest, onFollowChange, jumpToRowId, scrollSignal, queue, sessionMarks, resume, onLeave }: TranscriptProps) {
  const [expanded, setExpanded] = useState<ReadonlySet<string>>(new Set());
  // Each older session of the stack carries the divider drawn where its rows end.
  const dividers = useMemo(
    () => new Map((sessionMarks ?? []).map((m) => [m.sessionId, { rolledOverAt: m.rolledOverAt }])),
    [sessionMarks],
  );
  const notClaude = ctx.notClaude === true;
  const items = useMemo(() => layout(rows, live, expanded, dividers, notClaude), [rows, live, expanded, dividers, notClaude]);
  // A row inside a subagent group, or on a shared nudge line, is found under that item's key.
  const byKey = useMemo(() => {
    const m = new Map<string, Item>();
    for (const i of items) {
      m.set(itemKey(i), i);
      if (i.kind === 'agents' || i.kind === 'nudges') i.rows.forEach((r) => m.set(`r:${r.id}`, i));
      if (i.kind === 'progress') m.set(`r:${i.row.id}`, i);
    }
    return m;
  }, [items]);
  // A held start names itself: the queue hold's line beats what the rows say, and a Claude
  // hold arms the waiting messages' Start anyway button.
  // The clock ticks while a message waits, so one that has sat on a chat doing nothing offers
  // Send again without another event.
  const now = useNowTick((queue?.pending.length ?? 0) > 0);
  const queued = useMemo(
    () => (queue ? inFlightItems(queue.pending, queue.thread, holdLine(queue.chatState, Date.now()) ?? waitReason(rows, queue.reader), rows, claudeHold(queue.chatState), now, queue.reader, queue.held) : []),
    [queue, rows, now],
  );
  const keys = useMemo(() => [...items.map(itemKey), ...queued.map((q) => `q:${q.submission.id}`)], [items, queued]);
  const skills = useMemo(() => skillsByReply(rows), [rows]);

  // A jump into folded work (find in chat) opens that turn's groups first, once per target, so
  // the reader can fold them again; the list scrolls once the row exists.
  const revealed = useRef<number | null>(null);
  useEffect(() => {
    if (jumpToRowId == null) {
      revealed.current = null;
      return;
    }
    if (revealed.current === jumpToRowId) return;
    revealed.current = jumpToRowId;
    if (byKey.has(`r:${jumpToRowId}`)) return;
    const at = rows.findIndex((r) => r.id === jumpToRowId);
    for (let j = at; j >= 0; j--) {
      const r = rows[j]!;
      if (opensTurn(r)) {
        const turn = revealKey(r.sourceKey);
        setExpanded((s) => (s.has(turn) ? s : new Set(s).add(turn)));
        return;
      }
    }
  }, [jumpToRowId, rows, byKey]);
  // One click closes one group: when a whole turn was revealed at once, the other groups of that
  // turn get their own keys at that moment, so closing one leaves the rest open.
  const foldsByTurn = useMemo(() => {
    const m = new Map<string, string[]>();
    for (const i of items) {
      if (i.kind !== 'fold') continue;
      const list = m.get(i.turnKey);
      if (list) list.push(i.key);
      else m.set(i.turnKey, [i.key]);
    }
    return m;
  }, [items]);
  const toggleFold = (key: string, turnKey: string) =>
    setExpanded((s) => {
      const n = new Set(s);
      const rk = revealKey(turnKey);
      if (n.has(key) || n.has(rk)) {
        if (n.delete(rk)) for (const k of foldsByTurn.get(turnKey) ?? []) if (k !== key) n.add(k);
        n.delete(key);
      } else n.add(key);
      return n;
    });
  // The rail is told which rows sit in a closed group, only when that changes.
  const folded = useMemo(() => {
    const m = new Map<number, string>();
    for (const i of items) if (i.kind === 'fold' && !i.open) for (const r of i.rows) m.set(r.id, i.key);
    return m;
  }, [items]);
  const foldedSig = [...folded].join(';');
  useEffect(() => onFolded?.(folded), [foldedSig, onFolded]);
  const jumpItem = jumpToRowId != null ? byKey.get(`r:${jumpToRowId}`) : undefined;
  const jumpKey = jumpItem ? itemKey(jumpItem) : null;

  if (rows.length === 0 && queued.length === 0) {
    return (
      <div className="transcript-empty" data-testid="transcript">
        {/* An empty chat: the same heading as the new-chat page, vertically centred. */}
        <h1 className="transcript-empty-title">{ctx.picture ? 'What shall we make?' : 'What are we building?'}</h1>
      </div>
    );
  }

  return (
    <VirtualList
      keys={keys}
      hasOlder={hasOlder}
      onLoadOlder={onLoadOlder}
      hasNewer={hasNewer}
      onLoadNewer={onLoadNewer}
      onJumpLatest={onJumpLatest}
      onFollowChange={onFollowChange}
      jumpTo={jumpKey}
      scrollSignal={scrollSignal}
      resume={resume}
      onLeave={onLeave}
      estimate={(k) => (k.startsWith('q:') ? QUEUED_ESTIMATE : estimateItem(byKey.get(k)))} // height guesses for unmeasured rows
      render={(k) => {
        if (k.startsWith('q:')) {
          const q = queued.find((i) => `q:${i.submission.id}` === k);
          return q && queue ? (
            <div className="row row-user row-queued">
              <QueueItem item={q} ops={queue.ops} chatId={ctx.chatId} readOnly={queue.readOnly} devOps={queue.devOps} />
            </div>
          ) : null;
        }
        const item = byKey.get(k);
        if (!item) return null;
        if (item.kind === 'row') return (
            <Row row={item.row} ctx={ctx} final={item.final} afterTool={item.afterTool} indent={item.indent} afterFold={item.afterFold} beforeTool={item.beforeTool} noticeLive={item.noticeLive} recap={item.recap} skills={skills.get(item.row.id)} />
          );
        if (item.kind === 'divider') return <SessionDivider rolledOverAt={item.rolledOverAt} />;
        if (item.kind === 'agents') return <AgentGroup rows={item.rows} flags={item.flags} ctx={ctx} />;
        if (item.kind === 'progress') return <ProgressLine text={item.text} pinned={item.pinned} />;
        if (item.kind === 'nudges') return <NudgeLine rows={item.rows} ctx={ctx} />;
        return (
          <FoldRow
            tools={item.tools}
            firstRowId={item.open ? undefined : item.rows[0]?.id}
            elapsedMs={ctx.elements?.turnTime === 'hidden' ? 0 : item.elapsedMs}
            rules={item.rules}
            failed={item.failed}
            open={item.open}
            live={item.live}
            working={item.working}
            onToggle={() => toggleFold(item.key, item.turnKey)}
          />
        );
      }}
    />
  );
}
