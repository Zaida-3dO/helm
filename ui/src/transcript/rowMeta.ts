// The quiet facts at the end of a reply's action row: the turn time and the token chip.

import type { MessageRow } from '../api/types.ts';
import { opensTurn, type Item } from './workBlocks.ts';
import { toolArgs } from './toolKinds.ts';

type Usage = NonNullable<MessageRow['details']['usage']>;

/** "less than a second", "12s", "2m 14s", "1h 3m". Rounds like "Worked for" so the two agree. */
export function formatTurnTime(ms: number): string {
  if (ms < 1000) return 'less than a second';
  const s = Math.round(ms / 1000);
  if (s < 60) return `${s}s`;
  const m = Math.floor(s / 60);
  if (m < 60) return `${m}m ${s % 60}s`;
  return `${Math.floor(m / 60)}h ${m % 60}m`;
}

/** Tokens this reply added: everything except input read back from the cache. */
export function newTokens(u: Usage): number {
  return u.inputTokens + u.cacheWriteTokens + u.outputTokens;
}

/** Refusals saying the prompt outgrew the model's window (the server's own wording, matched loosely).
 * The worker decides when a turn was refused for this reason; keep the two lists in step
 * (worker/src/drivers/claude/env.ts). */
const TOO_LONG_PHRASES = [/prompt is too long/i, /context length exceeded/i, /maximum context length/i, /too many tokens/i];

/**
 * True when an interrupted chat's error is a too-large-for-the-window refusal: "Continue" would
 * re-send the same prompt and fail the same way, so the banner offers the roll over instead.
 */
export function isTooLargeRefusal(error: string | null | undefined): boolean {
  return !!error && TOO_LONG_PHRASES.some((re) => re.test(error));
}

/** Context size at which the chat offers a prominent Roll over button, and at which a quiet
 * chat is asked to roll over by itself when the `rolloverTokens` setting is unset. Keep it
 * equal to the host's default in `helm-chats` (rollover::DEFAULT_ROLLOVER_TOKENS). */
export const ROLL_OVER_TOKENS = 300_000;

/** A roll-over size as a person types it: `400k`, `1.2M`, `300000`, or 0 for never. Null when it is
 * not a size the setting takes. */
export function parseRolloverSize(text: string): number | null {
  const m = /^(\d+(?:\.\d+)?)([km]?)$/i.exec(text.trim().replace(/[,\s]/g, ''));
  if (!m) return null;
  const n = Math.round(Number(m[1]) * { '': 1, k: 1000, m: 1_000_000 }[m[2]!.toLowerCase() as '' | 'k' | 'm']);
  return n === 0 || (n >= 50_000 && n <= 2_000_000) ? n : null;
}

/** The size a chat rolls over at, as the host works it out. */
export interface RollSize {
  /** Null: never by itself. */
  at: number | null;
  /** The chat's own size (0 is never); null while it follows the usual one. */
  own: number | null;
  /** Its model's size, else the general one; 0 is never. */
  usual: number;
  /** The least and the most its own size can be. */
  min: number;
  max: number;
}

/** How full the chat is, 0 to 1, against where it rolls over (what it can hold, when it never does). */
export function rollFill(tokens: number | null, size: RollSize): number {
  return Math.min(1, (tokens ?? 0) / Math.max(1, size.at ?? size.max));
}

/** The slider over a chat's range: round steps, with both ends exact. */
export function rollSlider({ min, max }: RollSize) {
  const step = 5000;
  return {
    step,
    from: Math.floor(min / step) * step,
    to: Math.ceil(max / step) * step,
    tokens: (place: number) => Math.min(Math.max(place, min), max),
  };
}

/**
 * How much context the chat holds now: input, cache reads and cache writes of the newest reply
 * that reports usage. Null when no reply does (or the newest rows are not loaded). With `chatId`,
 * only that session's replies count: a window over a rolled-over chat also holds the earlier
 * sessions' rows, whose context is not the one the chat carries now.
 */
export function contextTokens(rows: MessageRow[], chatId?: string): number | null {
  for (let i = rows.length - 1; i >= 0; i--) {
    const r = rows[i]!;
    if (chatId !== undefined && r.chatId !== chatId) continue;
    const u = r.role === 'assistant' ? r.details?.usage : undefined;
    if (u) return u.inputTokens + u.cacheReadTokens + u.cacheWriteTokens;
  }
  return null;
}

/** The host's context reading for a chat (the `chat_context` op): the context the chat's newest
 * recorded turn measured, and the model's real window. Null fields when nothing was measured or
 * no server has stated a window. For a local chat it also carries what the user set beside that
 * model: `comfortTokens` — how large a chat it works well up to (the setting, else 70% of the
 * window) — and `suggestModel`, the other local model named for chats that outgrew it (null when
 * nobody named one; never guessed). */
export interface ChatContextReading {
  contextTokens: number | null;
  windowTokens: number | null;
  windowPct?: number | null;
  measuredAtMs?: number | null;
  comfortTokens?: number | null;
  suggestModel?: string | null;
  rollover?: RollSize | null;
}

/**
 * The context size to show: the newest reply's own reading and the host's last measured turn,
 * whichever is larger — a turn whose last call was refused measures in the usage table but leaves
 * no reply row, and a streaming reply measures on the row before the turn's usage entry lands.
 * With the model's window known, the honest percent comes too (over 100 means it no longer fits).
 * Null when nothing has been measured.
 */
export function contextSize(
  rows: MessageRow[],
  host: ChatContextReading | null,
  chatId?: string,
): { tokens: number; window: number | null; pct: number | null } | null {
  const tokens = Math.max(contextTokens(rows, chatId) ?? 0, host?.contextTokens ?? 0);
  if (tokens === 0) return null;
  const window = host?.windowTokens ?? null;
  const pct = window !== null ? Math.round((tokens / window) * 10000) / 100 : null;
  return { tokens, window, pct };
}

/** A chat that never rolls over by itself reads as large from this share of its model's window. */
const NEAR_WINDOW_PCT = 90;

/**
 * What the large-chat bar makes of a measured size: nothing ('small'), "this chat is large" with a
 * Roll over ('large'), or, for a local chat past the size its model works well up to whose Settings
 * name another model in its place, 'tooBig' with that model and the comfort size. Large means at
 * the size the chat rolls over at; a local chat without a size of its own reads as large from its
 * comfort size already.
 */
export type ContextVerdict =
  | { kind: 'small' }
  | { kind: 'large' }
  | { kind: 'tooBig'; comfort: number; suggest: string };

export function contextVerdict(size: { tokens: number; pct: number | null }, host: ChatContextReading | null): ContextVerdict {
  const comfort = host?.comfortTokens ?? null;
  if (comfort !== null && size.tokens >= comfort) {
    if (host?.suggestModel) return { kind: 'tooBig', comfort, suggest: host.suggestModel };
    if (host?.rollover?.own == null) return { kind: 'large' };
  }
  const at = host?.rollover ? host.rollover.at : ROLL_OVER_TOKENS;
  const large = at === null ? (size.pct ?? 0) >= NEAR_WINDOW_PCT : size.tokens >= at;
  return { kind: large ? 'large' : 'small' };
}

/** A compact count: 950, 1.2k, 12k, 3.4M. */
export function compactCount(n: number): string {
  if (n < 1000) return String(n);
  if (n < 10_000) return `${(n / 1000).toFixed(1).replace(/\.0$/, '')}k`;
  if (n < 1_000_000) return `${Math.round(n / 1000)}k`;
  return `${(n / 1_000_000).toFixed(1).replace(/\.0$/, '')}M`;
}

/** How long ago, in words: "just now", "5 minutes ago", "3 hours ago", "2 days ago". */
export function agoText(ms: number): string {
  const s = Math.max(0, ms) / 1000;
  const plural = (n: number, unit: string) => `${n} ${unit}${n === 1 ? '' : 's'} ago`;
  if (s < 45) return 'just now';
  if (s < 90 * 60) return plural(Math.max(1, Math.round(s / 60)), 'minute');
  if (s < 36 * 3600) return plural(Math.round(s / 3600), 'hour');
  return plural(Math.round(s / 86_400), 'day');
}

/** A message's tooltip: "Today at 3:41 PM · 5 minutes ago" (Yesterday, a weekday within the week, then the date). */
export function messageTimeLabel(timestamp: number, now: number): string {
  const d = new Date(timestamp);
  const n = new Date(now);
  const startOfDay = (x: Date) => new Date(x.getFullYear(), x.getMonth(), x.getDate()).getTime();
  const days = Math.round((startOfDay(n) - startOfDay(d)) / 86_400_000);
  const time = d.toLocaleTimeString([], { hour: 'numeric', minute: '2-digit' });
  let day: string;
  if (days <= 0) day = 'Today';
  else if (days === 1) day = 'Yesterday';
  else if (days < 7) day = d.toLocaleDateString([], { weekday: 'long' });
  else day = d.toLocaleDateString([], { day: 'numeric', month: 'short', year: d.getFullYear() === n.getFullYear() ? undefined : 'numeric' });
  return `${day} at ${time} · ${agoText(now - timestamp)}`;
}

/** A message's time in its hover row: "04:12" today, "Yesterday 23:40", else "8 Nov 14:05" (the year added for another year). */
export function messageTimeShort(timestamp: number, now: number): string {
  const d = new Date(timestamp);
  const n = new Date(now);
  const startOfDay = (x: Date) => new Date(x.getFullYear(), x.getMonth(), x.getDate()).getTime();
  const days = Math.round((startOfDay(n) - startOfDay(d)) / 86_400_000);
  const time = d.toLocaleTimeString([], { hour: '2-digit', minute: '2-digit' });
  if (days <= 0) return time;
  if (days === 1) return `Yesterday ${time}`;
  const date = d.toLocaleDateString([], { day: 'numeric', month: 'short', year: d.getFullYear() === n.getFullYear() ? undefined : 'numeric' });
  return `${date} ${time}`;
}

/** The full date and time, for the hover row time's tooltip. */
export function messageTimeFull(timestamp: number): string {
  return new Date(timestamp).toLocaleString([], { dateStyle: 'full', timeStyle: 'short' });
}

/** The chip text ("12k tokens") and its tooltip, which says what was left out. */
export function tokenChip(u: Usage): { text: string; title: string } {
  const n = newTokens(u);
  return {
    text: `${compactCount(n)} ${n === 1 ? 'token' : 'tokens'}`,
    title:
      `${n.toLocaleString()} new tokens: ${(u.inputTokens + u.cacheWriteTokens).toLocaleString()} input, ` +
      `${u.outputTokens.toLocaleString()} output. Input read from the cache ` +
      `(${u.cacheReadTokens.toLocaleString()}) is not counted.`,
  };
}

/**
 * The turn time shown in a reply's action row: on the last reply of a turn whose work folded,
 * from the turn's first work output to that reply. A turn with nothing folded shows no time.
 */
export function turnTimes(items: Item[]): Map<number, number> {
  const out = new Map<number, number>();
  let firstTs: number | null = null;
  let lastTs: number | null = null;
  let reply: number | null = null;
  let hadFold = false;
  const close = () => {
    if (hadFold && reply !== null && firstTs !== null && lastTs !== null) out.set(reply, lastTs - firstTs);
    firstTs = null;
    lastTs = null;
    reply = null;
    hadFold = false;
  };
  // Items arrive in visual order, and a group can sit above an older note of the same turn: the
  // span is the least and greatest timestamp seen, not first and last seen.
  const note = (ts: number) => {
    if (firstTs === null || ts < firstTs) firstTs = ts;
    if (lastTs === null || ts > lastTs) lastTs = ts;
  };
  for (const it of items) {
    // The note summary tile's rows are the fold's own rows, which the loop already counts.
    if (it.kind === 'agents' || it.kind === 'notes') continue;
    // A divider between the sessions of a roll-over stack ends the turn above it.
    if (it.kind === 'divider') {
      close();
      continue;
    }
    if (it.kind === 'fold') {
      hadFold = true;
      for (const r of it.rows) note(r.timestamp);
      continue;
    }
    const r = it.row;
    if (opensTurn(r)) close();
    else {
      note(r.timestamp);
      if (r.role === 'assistant' && r.text.trim()) reply = r.id;
    }
  }
  close();
  return out;
}

/**
 * The skills a turn used, on the turn's last reply: `personal:`, `project:` and `helm:` skills
 * alike, as the names the Skill tool was called with, one per line. Only a reply with text carries
 * them, and only a message from the person starts a new turn (see `opensTurn`).
 */
export function skillsByReply(rows: readonly MessageRow[]): Map<number, string> {
  const out = new Map<number, string>();
  let used: string[] = [];
  let reply: number | null = null;
  const close = () => {
    if (used.length > 0 && reply !== null) out.set(reply, used.join('\n'));
    used = [];
    reply = null;
  };
  for (const r of rows) {
    if (opensTurn(r)) close();
    else if (r.role === 'toolResult' && r.toolName === 'Skill') {
      const name = toolArgs(r).skill;
      if (typeof name === 'string' && name.trim() && !used.includes(name.trim())) used.push(name.trim());
    } else if (r.role === 'assistant' && r.text.trim()) reply = r.id;
  }
  close();
  return out;
}

/** Whether a chat attached by reference can still be opened: any chat the list holds, or every chat while the list has not loaded. */
export function chatRefOpens(chats: readonly { id: string }[], id: string): boolean {
  return chats.length === 0 || chats.some((c) => c.id === id);
}

/**
 * Where a reference to a rolled-over chat goes instead of nowhere: the newest session of its
 * roll-over stack that is still live (a later one carries on where it stopped). Null when no
 * session of the stack is live — only then does the chip read as archived.
 * `sessions` comes oldest first, as `chat_stack` reports it.
 */
export function chatChipTarget(sessions: readonly { id: string; archived: boolean }[], fromId: string): string | null {
  for (let i = sessions.length - 1; i >= 0; i--) {
    const s = sessions[i]!;
    if (!s.archived && s.id !== fromId) return s.id;
  }
  return null;
}

