// Everything a chat waits for the user on, in one place: the agent's own questions, permissions and
// plans, the approvals Helm holds, and the choices a reply ends on. One card is open over the chat;
// the rest wait as rows above the composer. A card put away keeps what was typed in it, except a
// secret. The cards of the chats that work under this one show here too (useBelow.ts), each saying
// which chat asked, and are answered as that chat's own.

import { useCallback, useEffect, useMemo, useRef, useState, type ReactNode } from 'react';
import { parseReplyQuestion } from '../actions/options.ts';
import { answerableReply } from '../actions/quickReplies.ts';
import { sendActionText } from '../actions/send.ts';
import { consentOps, type ConsentList } from '../api/consent.ts';
import type { InteractionAnswer } from '../api/ops.ts';
import type { ChatRecord, Interaction, MessageRow, ThreadState } from '../api/types.ts';
import { useShell } from '../shell/context.ts';
import { Button, useLayer } from '../ui/index.ts';
import { AgentAsk } from './AgentAsk.tsx';
import { AskIcon } from './AskFrame.tsx';
import { ConsentAsk, ExpiredAsk } from './ConsentAsk.tsx';
import { inertLines, summaryParts } from './inert.ts';
import { agentKind, askId, expiredRequest, KIND_LABEL, openAsk, type Ask, type From } from './model.ts';
import { ReplyAsk } from './ReplyAsk.tsx';
import { useBelow } from './useBelow.ts';

/** What the user typed or picked in a card so far. */
export interface AskDraft {
  other?: string;
  minutes?: number;
  picked?: string[];
}

export interface AskBodyProps {
  draft: AskDraft;
  setDraft: (d: AskDraft) => void;
  onPutAway: () => void;
  /** The user opened it, so its first option takes focus; one that opened by itself takes none. */
  byUser: boolean;
  /** The chat that asked, where it is not the open one. */
  by?: From;
}

/** What a chat's cards remember, so one is as it was after a look at another chat. */
interface AskMemory {
  drafts: Map<string, AskDraft>;
  putAway: Set<string>;
  seenAt: Map<string, number>;
}
const memory = new Map<string, AskMemory>();
function memoryOf(chatId: string): AskMemory {
  let m = memory.get(chatId);
  if (!m) memory.set(chatId, (m = { drafts: new Map(), putAway: new Set(), seenAt: new Map() }));
  return m;
}
/** Each step of a question set is a card of its own to type in. */
const draftKey = (a: Ask) => (a.from === 'agent' ? `${a.id}:${a.card.step ?? 0}` : a.id);

const CLEARED_KEY = 'helm-asks-cleared';
function readCleared(): Set<string> {
  try {
    const v: unknown = JSON.parse(localStorage.getItem(CLEARED_KEY) ?? '[]');
    return new Set(Array.isArray(v) ? v.filter((x): x is string => typeof x === 'string') : []);
  } catch {
    return new Set();
  }
}

const clock = (at: number) => new Date(at).toLocaleTimeString([], { hour: '2-digit', minute: '2-digit' });
const firstLine = (text: string) => text.split('\n').find((l) => l.trim())?.trim() ?? '';

/** The approvals of a chat. The host's list is the only source: nothing is shown before it says so. */
function useConsent(chatId: string, remote: boolean) {
  const { api, bus } = useShell();
  // A chat that runs on another device answers over the wire; the card and its guards are the same.
  const ops = useMemo(() => consentOps(api, remote ? chatId : undefined), [api, remote, chatId]);
  const [list, setList] = useState<ConsentList>({ pending: [], decided: [] });
  const [read, setRead] = useState<'no' | 'yes' | 'failed'>('no');
  const refetch = useCallback(() => {
    ops
      .list(chatId)
      .then((l) => {
        setList({ pending: Array.isArray(l.pending) ? l.pending : [], decided: Array.isArray(l.decided) ? l.decided : [] });
        setRead('yes');
      })
      .catch((e: unknown) => {
        console.error('reading the approvals failed', e);
        setRead('failed');
      });
  }, [ops, chatId]);
  useEffect(() => {
    refetch();
    const off = bus.on('consent', (e) => {
      if ((e as { chatId?: unknown }).chatId === chatId) refetch();
    });
    window.addEventListener('focus', refetch);
    return () => {
      off();
      window.removeEventListener('focus', refetch);
    };
  }, [bus, chatId, refetch]);
  return { ops, list, read, refetch };
}

/** How long the place of an answered question is kept for the next one of its set. */
const FOLLOW_MS = 800;

export interface AsksInput {
  chat: ChatRecord | null;
  chatId: string;
  thread: ThreadState | null;
  rows: MessageRow[];
  remote: boolean;
  /** Why the agent's cards cannot be answered from here now (the chat's device is away). */
  lock: string | null;
  /** Answers the card of `chatId`: this chat, or one that works under it. */
  onAnswer: (chatId: string, requestId: string, answer: InteractionAnswer) => void;
}

/** The open card, and the rows of those that wait. */
export function useAsks({ chat, chatId, thread, rows, remote, lock, onAnswer }: AsksInput): { card: ReactNode; waiting: ReactNode } {
  const { api } = useShell();
  const { ops, list, read, refetch } = useConsent(chatId, remote);
  const under = useBelow(chatId, remote);
  const { drafts, putAway, seenAt } = memoryOf(chatId);
  const [, redraw] = useState(0);
  const [held, setHeld] = useState<string | null>(null);
  const [cleared, setCleared] = useState(readCleared);
  const [now, setNow] = useState(() => Date.now());
  const box = useRef<HTMLDivElement>(null);
  const [focused, setFocused] = useState(false);

  const interactions = thread?.interactions;
  const reply = chat ? answerableReply({ status: chat.status, rows, interactionOpen: (interactions?.length ?? 0) > 0 }) : null;
  const asked = useMemo(() => (reply ? parseReplyQuestion(reply.text) : null), [reply]);

  const asks = useMemo(() => {
    const out: Ask[] = [];
    const titleOf = (c: ConsentList['pending'][number]) => inertLines(summaryParts(c).title).join(' ');
    const add = (cards: readonly Interaction[], pending: ConsentList['pending'], by?: From) => {
      for (const card of cards) {
        const id = askId(card.id, by);
        if (!seenAt.has(id)) seenAt.set(id, Date.now());
        const checking = card.gate?.state === 'checking';
        out.push({ from: 'agent', id, kind: agentKind(card), title: firstLine(card.title ?? ''), at: seenAt.get(id)!, card, checking, quiet: checking, by });
      }
      for (const request of pending) out.push({ from: 'consent', id: askId(request.id, by), kind: 'approve', title: titleOf(request), at: request.createdAt, request, by });
    };
    add(interactions ?? [], list.pending);
    for (const b of under.below) add(b.interactions, b.pending, { chatId: b.chatId, title: b.title });
    const ran = expiredRequest(list.pending, list.decided, cleared, now);
    if (ran) out.push({ from: 'consent', id: ran.id, kind: 'approve', title: titleOf(ran), at: ran.createdAt, request: ran, expired: true, quiet: true });
    if (reply && asked) out.push({ from: 'reply', id: `reply:${reply.id}`, kind: 'question', title: firstLine(asked.question).replace(/[*_`#]/g, ''), at: reply.timestamp, asked, quiet: true });
    return out;
  }, [interactions, list, under.below, cleared, now, reply, asked, seenAt]);

  // An answered or withdrawn card is forgotten, once everything that can bring one has been read.
  const known = !!thread && !!chat && rows.length > 0 && read === 'yes' && under.read;
  useEffect(() => {
    if (!known) return;
    const ids = new Set(asks.map((a) => a.id));
    const keys = new Set(asks.map(draftKey));
    for (const k of [...drafts.keys()]) if (!keys.has(k)) drafts.delete(k);
    for (const id of [...putAway]) if (!ids.has(id)) putAway.delete(id);
    for (const id of [...seenAt.keys()]) if (!ids.has(id)) seenAt.delete(id);
  }, [known, asks, drafts, putAway, seenAt]);

  // Which card a new one may replace is openAsk's to say; the one the user is typing in stays.
  const last = useRef<string | null>(null);
  // Between two questions of one set the worker takes one card away and sends the next: nothing
  // else opens in that gap, and the next question opens in the place of the one before.
  const follow = useRef<{ from: string; by?: string; until: number } | null>(null);
  const answerAgent = (a: Ask & { from: 'agent' }) => (requestId: string, answer: InteractionAnswer) => {
    if ((a.card.steps ?? 1) > 1 && !answer.cancelled) {
      follow.current = { from: a.id, by: a.by?.chatId, until: Date.now() + FOLLOW_MS };
      setTimeout(() => redraw((n) => n + 1), FOLLOW_MS + 20);
    }
    onAnswer(a.by?.chatId ?? chatId, requestId, answer);
  };
  const following = follow.current;
  const nextStep = following && asks.find((a) => a.from === 'agent' && a.id !== following.from && a.by?.chatId === following.by && !a.checking && (a.card.steps ?? 1) > 1);
  const between = !!following && !nextStep && Date.now() < following.until && !asks.some((a) => a.id === following.from);
  if (nextStep) last.current = nextStep.id;
  if (nextStep || (following && Date.now() >= following.until)) follow.current = null;
  const typing = focused && document.activeElement instanceof HTMLInputElement && box.current?.contains(document.activeElement);
  const open = between ? null : openAsk(asks, putAway, held ?? (typing ? last.current : null), last.current);
  last.current = open?.id ?? null;
  const waiting = asks.filter((a) => a !== open).sort((a, b) => Number(!!a.expired) - Number(!!b.expired) || b.at - a.at);

  // A card the user opened gives way to the next question that arrives, where openAsk lets it.
  const newest = asks.reduce((at, a) => (a.quiet || a.kind !== 'question' ? at : Math.max(at, a.at)), 0);
  const newestSeen = useRef(newest);
  useEffect(() => {
    if (newest > newestSeen.current && !typing) setHeld(null);
    newestSeen.current = newest;
  }, [newest, typing]);
  // "expires in 24 min" counts down, and a request that runs out turns grey, while one is there.
  const counting = asks.some((a) => a.from === 'consent' && !a.expired);
  useEffect(() => {
    if (!counting) return;
    const t = setInterval(() => setNow(Date.now()), 30_000);
    return () => clearInterval(t);
  }, [counting]);
  useEffect(() => {
    if (!open || held !== open.id) return;
    (box.current?.querySelector<HTMLElement>('[data-autofocus]') ?? box.current?.querySelector<HTMLElement>('.ask'))?.focus({ preventScroll: true });
    // Only when the user opens it: a redraw never moves focus.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [held]);

  const away = (id: string) => {
    putAway.add(id);
    setHeld(null);
    setFocused(false);
    redraw((n) => n + 1);
  };
  const clear = (id: string) => {
    const next = new Set([...cleared, id].slice(-50));
    localStorage.setItem(CLEARED_KEY, JSON.stringify([...next]));
    setCleared(next);
    setHeld(null);
  };
  useLayer('popover', !!open && focused, () => {
    if (open) away(open.id);
  });

  const draw = (a: Ask): ReactNode => {
    const key = draftKey(a);
    const shared: AskBodyProps = {
      draft: drafts.get(key) ?? {},
      setDraft: (d) => {
        drafts.set(key, { ...drafts.get(key), ...d });
        redraw((n) => n + 1);
      },
      onPutAway: () => away(a.id),
      byUser: held === a.id,
      by: a.by,
    };
    if (a.from === 'agent') return <AgentAsk key={a.id} card={a.card} lock={lock} onAnswer={answerAgent(a)} {...shared} />;
    if (a.from === 'reply') return <ReplyAsk key={a.id} asked={a.asked} onSend={(text) => sendActionText(api, chatId, text)} {...shared} />;
    const c = a.request;
    if (a.expired) {
      const again = () => sendActionText(api, chatId, `Your request "${summaryParts(c).title}" expired before I answered it. If it is still needed, ask me again.`).then(() => clear(c.id));
      return <ExpiredAsk key={`${a.id}:expired`} request={c} at={clock(c.expiresAt)} onPutAway={() => away(a.id)} onClear={() => clear(c.id)} onAskAgain={again} />;
    }
    return (
      <ConsentAsk
        key={a.id}
        request={c}
        chatId={a.by?.chatId ?? chatId}
        remote={remote}
        now={now}
        onDecide={(decision, grantMinutes, note) =>
          (a.by ? consentOps(api, remote ? a.by.chatId : undefined) : ops)
            .decide({ requestId: c.id, decision, grantMinutes, note })
            .then(() => undefined)
            .finally(a.by ? under.refetch : refetch)
        }
        {...shared}
      />
    );
  };

  return {
    card: open && (
      <div className="ask-over" ref={box} data-testid="ask-over" onFocus={() => setFocused(true)} onBlur={(e) => !e.currentTarget.contains(e.relatedTarget) && setFocused(false)}>
        {draw(open)}
      </div>
    ),
    waiting: [
      // On another device's chat, "the device is away" already says it.
      read === 'failed' && !lock && (
        <div key="unread" className="dock-row" role="status" data-testid="asks-unread">
          <AskIcon kind="approve" />
          <span className="dock-row-text">Approvals could not be read</span>
          <Button small variant="text" onClick={refetch}>
            Try again
          </Button>
        </div>
      ),
      ...waiting.map((a) => (
        <div key={a.id} className="dock-row" data-tone={a.expired || a.checking ? undefined : 'accent'} data-testid="ask-waiting" data-kind={a.kind} data-expired={a.expired || undefined}>
          <AskIcon kind={a.kind} expired={a.expired} />
          <span className="dock-row-text" title={a.title}>
            <b>{a.expired ? `Expired at ${clock(a.from === 'consent' ? a.request.expiresAt : 0)}` : KIND_LABEL[a.kind]}</b>
            {a.title && ` · ${a.title}`}
            {a.by && <span className="muted"> · asked by {a.by.title}</span>}
            {a.checking && (
              <span className="muted" data-testid="gate-line" data-state="checking">
                {' '}
                · Helm is checking whether it can answer this
              </span>
            )}
          </span>
          <Button
            small
            variant={a.expired || a.checking ? 'text' : 'primary'}
            data-testid="ask-open"
            onClick={() => {
              putAway.delete(a.id);
              setHeld(a.id);
            }}
          >
            {a.kind === 'question' ? 'Answer' : 'Look'}
          </Button>
        </div>
      )),
    ],
  };
}
