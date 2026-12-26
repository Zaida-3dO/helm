// Tasks' small pure rules: which links are safe to draw as links, what counts as an item id, how typed
// search text is cleaned, how pages merge, what a task's state and priority say to a person, which tasks
// wait for one, and which projects show. Plain TypeScript, tested under node:test.

import type { BoardCardItem, BoardColumnId, BoardEntry, BoardProjectRow } from '../api/board.ts';
import type { Tone } from '../ui/index.ts';

/** A link drawn as a link only when it is http(s) and carries no credentials; otherwise inert text. */
export function safeHttpUrl(raw: string): string | null {
  try {
    const u = new URL(raw);
    if (u.protocol !== 'http:' && u.protocol !== 'https:') return null;
    if (u.username || u.password) return null;
    return u.href;
  } catch {
    return null;
  }
}

/**
 * Search text as it is sent: every run of whitespace one space, control characters dropped, cut to
 * 200 characters and trimmed. Under two characters nothing is sent.
 */
export function normaliseBoardQuery(raw: string): string | null {
  // eslint-disable-next-line no-control-regex
  const flat = raw.replace(/[\u0000-\u0008\u000b\u000c\u000e-\u001f\u007f]/g, '').replace(/\s+/g, ' ').trim();
  const cut = [...flat].slice(0, 200).join('').trim();
  return [...cut].length >= 2 ? cut : null;
}

/**
 * Whether the whole text is an item id prefix: 8 hex characters, or more of a canonical id in whole
 * hyphen-separated groups (8, 8-4, 8-4-4, 8-4-4-4 or the full 8-4-4-4-12). Sent lowercased.
 */
export function itemIdPrefix(text: string): string | null {
  const t = text.trim().toLowerCase();
  if (/^[0-9a-f]{8}$/.test(t)) return t;
  if (/^[0-9a-f]{8}(-[0-9a-f]{4}){1,3}$/.test(t)) return t;
  if (/^[0-9a-f]{8}(-[0-9a-f]{4}){3}-[0-9a-f]{12}$/.test(t)) return t;
  return null;
}

/** Pages merged by item id, so a card never shows twice; a repeat keeps its first place. */
export function mergeEntries(old: readonly BoardEntry[], page: readonly BoardEntry[]): BoardEntry[] {
  const seen = new Set(old.map((e) => e.item.id));
  const out = [...old];
  for (const e of page) {
    if (seen.has(e.item.id)) continue;
    seen.add(e.item.id);
    out.push(e);
  }
  return out;
}

/** A person has to answer before this task can go on. */
export const needsYou = (i: BoardCardItem): boolean => i.state === 'plan_review' || (i.state === 'blocked' && i.blockedOnType === 'person');

/** What a task's state says, and its tone. */
export function stateOf(i: BoardCardItem): { label: string; tone: Tone } {
  if (needsYou(i)) return { label: i.state === 'plan_review' ? 'Plan to approve' : 'Needs you', tone: 'accent' };
  switch (i.state) {
    case 'planning':
      return { label: 'Being planned', tone: 'second' };
    case 'executing':
      return { label: 'In progress', tone: 'second' };
    case 'in_review':
      return { label: 'Being reviewed', tone: 'second' };
    case 'blocked':
      return { label: 'Waiting', tone: 'warn' };
    case 'paused':
      return { label: 'On hold', tone: 'warn' };
    case 'merged':
    case 'research_done':
      return { label: 'Done', tone: 'ok' };
    case 'wont_do':
    case 'cancelled':
      return { label: 'Dropped', tone: 'plain' };
    case 'someday':
      return { label: 'Some day', tone: 'plain' };
    default:
      return { label: 'To do', tone: 'plain' };
  }
}

export type PriorityLevel = 'high' | 'medium' | 'low';

/** The board's P0 to P3 as three levels; null when it gave none. */
export function priorityOf(p: string | null | undefined): PriorityLevel | null {
  const n = /^p([0-9])$/i.exec(p ?? '')?.[1];
  return n === undefined ? null : Number(n) <= 1 ? 'high' : n === '2' ? 'medium' : 'low';
}

export type Columns<T> = Record<BoardColumnId, T>;

/** What each column lists: a plan waiting for a yes stands with what waits, and what needs a person
 *  comes first there. */
export function shownEntries(columns: Columns<{ entries: BoardEntry[] }>): Columns<BoardEntry[]> {
  const plans = columns.in_progress.entries.filter((e) => needsYou(e.item));
  const waiting = columns.waiting.entries;
  return {
    backlog: columns.backlog.entries,
    in_progress: columns.in_progress.entries.filter((e) => !needsYou(e.item)),
    waiting: [...plans, ...waiting.filter((e) => needsYou(e.item)), ...waiting.filter((e) => !needsYou(e.item))],
    completed: columns.completed.entries,
  };
}

const WEEK_MS = 7 * 24 * 60 * 60_000;

/** How many finished tasks changed in the last week, with a "+" when more may be on the pages not read. */
export function doneThisWeek(done: { entries: BoardEntry[]; nextCursor: string | null }, now: number): string {
  const recent = done.entries.filter((e) => e.item.updatedAt && now - Date.parse(e.item.updatedAt) < WEEK_MS).length;
  return `${recent}${done.nextCursor !== null && recent === done.entries.length ? '+' : ''}`;
}

const isFinished = (p: BoardProjectRow) => typeof p.total === 'number' && p.total > 0 && p.finished === p.total;

/** The projects worth a card, the one that changed last first. An empty one never shows; one whose work is
 *  all done, only when asked for. */
export function shownProjects(rows: readonly BoardProjectRow[], includeFinished: boolean): BoardProjectRow[] {
  return rows
    .filter((p) => p.total !== 0 && (includeFinished || !isFinished(p)))
    .sort((a, b) => (b.lastActivity ?? '').localeCompare(a.lastActivity ?? ''));
}

const IN_PROGRESS_STATES = ['planning', 'executing', 'in_review'];

/** How many of a project's tasks are in progress; null when the board did not say. */
export const inProgressCount = (p: BoardProjectRow): number | null => (p.counts ? IN_PROGRESS_STATES.reduce((n, s) => n + (p.counts?.[s] ?? 0), 0) : null);

/** The sentence for a failed read, by its code. */
export function readError(code: string, message: string): string {
  switch (code) {
    case 'not_configured':
      return 'Add the board address and token in Settings → Projects to see tasks.';
    case 'token_rejected':
      return 'Agent Standup refused the token; check it in Settings → Projects.';
    case 'timed_out':
      return "The task board didn't answer in time.";
    case 'unreachable':
      return "Couldn't reach Agent Standup.";
    case 'busy':
      return message;
    default:
      return message || 'The task board could not be read.';
  }
}
