// The rules of the ask cards (questions, approvals and plans), pure and tested: which card is open
// and which wait in the bottom row, which option is recommended, and what a key does.

import type { ConsentRequest } from '../api/consent.ts';
import type { InteractionAnswer } from '../api/ops.ts';
import type { AskRow, Interaction, ThreadState } from '../api/types.ts';
import type { ReplyQuestion } from '../actions/options.ts';

/** Keys in the first 400 ms after a card (or a new step) appears are ignored. */
export const KEY_GUARD_MS = 400;

export type AskKind = 'question' | 'approve' | 'plan';

/** The chat that asked, where its card shows in the chat it works under. */
export interface From {
  chatId: string;
  title: string;
}

/** One thing a chat waits for the user on. */
export type Ask = {
  id: string;
  kind: AskKind;
  title: string;
  /** When it arrived: the newest is on top. */
  at: number;
  /** It never opens by itself: it is already readable in the chat, being checked, or expired. */
  quiet?: boolean;
  /** Helm is checking whether it can answer this one itself. */
  checking?: boolean;
  expired?: boolean;
  /** Set where another chat asked: one that works under the open one. */
  by?: From;
} & ({ from: 'agent'; card: Interaction } | { from: 'consent'; request: ConsentRequest } | { from: 'reply'; asked: ReplyQuestion });

export const KIND_LABEL: Record<AskKind, string> = { question: 'Question', approve: 'Approve', plan: 'Plan' };

/** The other chats whose cards the open chat shows, each once, in the host's order. */
export function asksBelow(asks: readonly AskRow[] | undefined, chatId: string): From[] {
  const out = new Map<string, From>();
  for (const a of asks ?? []) if (a.shownIn === chatId && a.chatId !== chatId) out.set(a.chatId, { chatId: a.chatId, title: a.title });
  return [...out.values()];
}

/** What a chat below asks: its thread (null when it could not be read) and its approvals. */
export interface Cards {
  thread?: ThreadState | null;
  pending?: ConsentRequest[];
}

/** The cards with `next` read in: a thread read late never undoes a newer one. */
export function newerCards(was: Cards | undefined, next: Cards): Cards {
  const old = was?.thread && next.thread !== undefined && (next.thread === null || next.thread.revision < was.thread.revision);
  return { ...was, ...next, ...(old ? { thread: was.thread } : {}) };
}

/** A card's id among all the open chat shows: two chats may name theirs alike. */
export function askId(id: string, by?: From): string {
  return by ? `${by.chatId}/${id}` : id;
}

/** The kind of the agent's own card. */
export function agentKind(i: Pick<Interaction, 'attention'>): AskKind {
  return i.attention === 'question' || i.attention === 'plan' ? i.attention : 'approve';
}

/**
 * The card that is open: the one the user opened (`held`), else the one that was open already
 * (`last`), else the newest that was not put away. An approval or a plan never gives way and never
 * takes an open card's place, so a click meant for one thing cannot allow another; only a newer
 * question replaces an open question. The rest wait in the bottom row.
 */
export function openAsk(asks: readonly Ask[], away: ReadonlySet<string>, held: string | null, last: string | null = null): Ask | null {
  const kept = held ? asks.find((a) => a.id === held) : undefined;
  if (kept) return kept;
  const on = asks.find((a) => a.id === last && !a.checking && !away.has(a.id)) ?? null;
  if (on && on.kind !== 'question') return on;
  return asks.filter((a) => !a.quiet && !away.has(a.id) && (!on || a.kind === 'question')).reduce((top, a) => (top && top.at > a.at ? top : a), on);
}

/** How long an expired request stays in the bottom row, unless it is cleared. */
export const EXPIRED_SHOWN_MS = 24 * 3_600_000;

/** The request that ran out unanswered and is still worth showing: the newest, not cleared, and not asked again since. */
export function expiredRequest(pending: readonly ConsentRequest[], decided: readonly ConsentRequest[], cleared: ReadonlySet<string>, now: number): ConsentRequest | null {
  const ran = decided.filter((c) => c.state === 'expired' && c.decidedAt === null && now - c.expiresAt < EXPIRED_SHOWN_MS && !cleared.has(c.id));
  const last = ran.reduce<ConsentRequest | null>((top, c) => (top && top.expiresAt > c.expiresAt ? top : c), null);
  const again = (c: ConsentRequest) => last !== null && c.createdAt > last.createdAt && c.kind === last.kind && c.summary === last.summary;
  return last && ![...pending, ...decided].some(again) ? last : null;
}

/** "expires in 24 min", once the end is less than two hours away. */
export function expiresIn(at: number, now: number): string | null {
  const min = Math.ceil((at - now) / 60_000);
  return min > 120 ? null : min <= 1 ? 'expires in 1 min' : `expires in ${min} min`;
}

/** 1–9 pick the matching option; anything else (or a number past the options) picks nothing. */
export function pickIndex(key: string, count: number): number | null {
  if (!/^[1-9]$/.test(key)) return null;
  const n = Number(key) - 1;
  return n < count ? n : null;
}

/**
 * Where focus goes on an arrow key among `count` options, from `current` (-1 when none is focused);
 * it wraps. Down and Right step on, Up and Left step back, Home and End jump. Null for any other key.
 */
export function moveIndex(key: string, current: number, count: number): number | null {
  if (count <= 0) return null;
  switch (key) {
    case 'ArrowDown':
    case 'ArrowRight':
      return (current + 1) % count;
    case 'ArrowUp':
    case 'ArrowLeft':
      return current <= 0 ? count - 1 : current - 1;
    case 'Home':
      return 0;
    case 'End':
      return count - 1;
    default:
      return null;
  }
}

/** What choosing an option sends: a plan's approval is a confirmation; anything else its value. */
/**
 * A several-choice answer is one string: the picked options joined with ", ", then anything typed.
 * This reads such a string back, longest option first so a label with a comma in it stays whole.
 */
export function pickedFrom(answer: string, options: readonly string[]): { picked: string[]; other: string } {
  const byLength = [...options].sort((a, b) => b.length - a.length);
  const picked: string[] = [];
  let rest = answer;
  for (;;) {
    const hit = byLength.find((o) => !picked.includes(o) && (rest === o || rest.startsWith(`${o}, `)));
    if (hit === undefined) break;
    picked.push(hit);
    rest = rest.slice(hit.length + 2);
  }
  return { picked, other: rest };
}

/** The picked options in the order they are listed, then the typed words; empty when there is neither. */
export function joinPicked(picked: readonly string[], other: string, options: readonly string[]): string {
  return [...options.filter((o) => picked.includes(o)), other.trim()].filter(Boolean).join(', ');
}

export function optionAnswer(kind: AskKind, option: string): InteractionAnswer {
  if (kind === 'plan') return { value: option, confirmed: option === 'Approve plan' };
  return { value: option };
}

const RECOMMENDED_TAG = /\s*[([](?:recommended|default)[)\]]\s*$|\s+[-–—]\s*(?:recommended|default)\s*$/i;

/** An option written "Use SQLite (Recommended)": the label without the tag, and whether it was there. */
export function splitRecommended(option: string): { label: string; recommended: boolean } {
  const label = option.replace(RECOMMENDED_TAG, '').trim();
  return { label: label || option, recommended: label !== option.trim() };
}

/** Whether two spellings are the same choice, with or without the Recommended tag. */
export function sameChoice(a: string, b: string): boolean {
  return splitRecommended(a.trim()).label === splitRecommended(b.trim()).label;
}

/**
 * The one option marked Recommended. Helm sends a pick of its own only where the agent marked
 * none, or where it is very sure of a different one, so its pick stands whenever it names an option.
 */
export function recommendedIndex(options: readonly string[], helmPick?: string): number | null {
  const picked = helmPick?.trim() ? options.findIndex((o) => sameChoice(o, helmPick)) : -1;
  const at = picked >= 0 ? picked : options.findIndex((o) => splitRecommended(o).recommended);
  return at >= 0 ? at : null;
}

/**
 * The option that takes focus when the user opens a question, so Enter takes the default: the
 * recommended one, else the first. Only questions have one; an approval or a plan never does, so a
 * stray Enter cannot allow anything.
 */
export function defaultIndex(kind: AskKind, options: readonly string[], recommended = recommendedIndex(options)): number | null {
  return kind !== 'question' || options.length === 0 ? null : (recommended ?? 0);
}
