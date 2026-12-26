// What the Queue says and offers: why a chat waits and when it starts, which actions the host will take
// for a row, and the count on the sidebar's tile. Pure, so the table test covers it without a host.

import type { BuildQueueEntry, QueueEntry, QueueSummary } from '../api/generated/index.ts';
import type { ChatState } from '../api/types.ts';
import { rowStateLabel } from '../sidebar/status.ts';
import { localWaitLabel } from '../state/localModel.ts';

/** Why a chat waits on Claude's plan limits, and when it goes on by itself. */
export function claudeWait({ why, until, share }: Pick<QueueEntry, 'why' | 'until' | 'share'>, now: number): string {
  const base =
    why === 'weekShare' ? `This work has used its ${share != null ? `${share}%` : 'share'} of Claude's week` : why === 'pace' ? 'Automatic work, waiting to save Claude for you' : "Claude's limit is reached";
  return until != null && until > now ? `${base} · goes on ${untilText(until, now)}` : base;
}

/** The button that lets work go on past its share of the week, named by the share it gives. */
export function moreWeekLabel(nextShare: number): string {
  return nextShare >= 100 ? 'Let it use all of it' : `Let it use ${nextShare}%`;
}

/** What a waiting chat waits for, and how many of its line go before it. A wait on Claude's limits says
 * when it ends instead. */
export function waitLine(entry: QueueEntry, ahead: number, now: number): string {
  if (entry.reason === 'manual') return 'You put this on hold';
  if (entry.reason === 'claude_capacity') return claudeWait(entry, now);
  if (entry.reason === 'local_cap') return ahead > 0 ? `On the local model, after ${ahead} more` : 'Next on the local model';
  return ahead > 0 ? `Starts after ${ahead} more` : 'Starts when another chat finishes';
}

/** What the chat list knows of a working chat right now: the model it is on and its live state. */
export interface ChatNow {
  local: boolean;
  /** The model's display name; null for a Claude chat whose name is not read yet. */
  name: string | null;
  state?: ChatState | null;
}

/** The wait a working chat's row shows when its turn is queued behind other work at its model
 * server: the words the chat list's own queue mark uses. null when the chat is not queued. */
export function activeWait(now: ChatNow | undefined): string | null {
  const state = now?.state;
  if (!now || state?.kind !== 'queued') return null;
  return now.local ? localWaitLabel(state.ahead ?? 0, now.name) : (rowStateLabel(state) ?? 'Queued');
}

/** The line a working chat's row shows: the wait it is in, or the model its next step runs on. A chat's
 * model can change while its turn is open, so the chat's own current model wins over the place its turn
 * opened on; a chat the list does not hold falls back to that place. */
export function activeLine(serverId: string | null | undefined, now?: ChatNow): string {
  return activeWait(now) ?? `On ${now ? (now.name ?? 'Claude') : serverId ? 'the local model' : 'Claude'}`;
}

/** Whether a row names the profile its chat belongs to: it has one, and it is not the profile the
 * place is showing (the chosen profile, or the home profile while all of them are on screen). */
export function showsProfile(profileId: string | null, currentId: string | null): boolean {
  return profileId != null && profileId !== currentId;
}

/** How many starts stand ahead of this one in its line (the list is front to back). */
export function aheadOf(entries: readonly QueueEntry[], chatId: string): number {
  const i = entries.findIndex((e) => e.chatId === chatId);
  if (i <= 0) return 0;
  const mine = entries[i]!;
  let n = 0;
  for (const e of entries.slice(0, i)) {
    if (sameLine(e, mine)) n += 1;
  }
  return n;
}

/** Two entries wait on the same line: the same local server, or the Claude windows together.
 * A hand-parked chat has no line. */
export function sameLine(a: QueueEntry, b: QueueEntry): boolean {
  if (a.reason === 'manual' || b.reason === 'manual') return false;
  return a.serverId === b.serverId;
}

/** The sidebar's count: every chat whose turn start waits. */
export function queueCount(summary: QueueSummary | null): number {
  return summary ? summary.entries.length : 0;
}

/** One line per local server: "Strata: 3 working, 4 waiting". Names come from the caller;
 * an unknown server id is shown as it is. */
export function serverLine(working: number, queued: number): string {
  const w = `${working} working`;
  const q = queued === 1 ? '1 waiting' : `${queued} waiting`;
  return `${w}, ${q}`;
}

/** Where Claude's limits stand, for the summary in Settings. */
export function claudeLine(summary: QueueSummary, now: number): string {
  if (summary.claudeFull) {
    const until = summary.claudeUntil != null ? untilText(summary.claudeUntil, now) : null;
    return until ? `Claude's limit is reached. Everything goes on by itself ${until}.` : "Claude's limit is reached. Everything goes on by itself after the reset.";
  }
  if (summary.claudeQueued > 0) {
    return `${summary.claudeQueued} waiting on Claude's limits.`;
  }
  return 'Nothing is waiting on Claude.';
}

/** The time Claude is back, with the day when it is not today. */
export function backAt(until: number, now: number): string {
  const d = new Date(until);
  const time = `${String(d.getHours()).padStart(2, '0')}:${String(d.getMinutes()).padStart(2, '0')}`;
  return d.toDateString() === new Date(now).toDateString() ? time : `${d.toLocaleDateString('en-GB', { weekday: 'short' })} ${time}`;
}

/** "in N min" for a time that is soon, else the clock time, with the day when it is not today. */
export function untilText(until: number, now: number): string {
  const mins = Math.max(1, Math.round((until - now) / 60_000));
  if (mins < 90) return `in ${mins} min`;
  const [time, day] = backAt(until, now).split(' ').reverse();
  return `${day ? `${day} ` : ''}at ${time}`;
}

// ————— To build: features to run one after another. —————

/** What a build is about: how it stands when that is the news, else its brief, or where that is kept. */
export function buildLine(entry: BuildQueueEntry): string {
  if (entry.state === 'running') return 'Building now';
  if (entry.state === 'done') return 'Done';
  return entry.brief?.trim() || 'From a board task';
}

/** The builds in the order they are shown: the one being built, the line, then what is done. Only the
 * line can be reordered. */
export function buildGroups(entries: readonly BuildQueueEntry[]): { running: BuildQueueEntry[]; line: BuildQueueEntry[]; done: BuildQueueEntry[] } {
  const line = entries.filter((e) => e.state === 'waiting' || e.state === 'paused');
  return { running: entries.filter((e) => e.state === 'running'), line, done: entries.filter((e) => e.state === 'done') };
}
