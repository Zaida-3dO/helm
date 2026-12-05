// Pure helpers for the Schedules pane: describing a timing in words, turning the editor's fields
// into a Timing (and back), and the relative "next run" text. Times are Unix milliseconds; weekdays
// count from Monday = 0, as the host does.

import type { Definition, Reminder, Schedule, ScheduleKind, Timing } from './api.ts';

export const DAY_LABELS = ['Mon', 'Tue', 'Wed', 'Thu', 'Fri', 'Sat', 'Sun'] as const;
export const MIN_INTERVAL_SECONDS = 60;
export const MAX_INTERVAL_SECONDS = 31_536_000;
export const MAX_TITLE = 160;
export const MAX_MESSAGE = 8000;

const pad = (n: number) => String(n).padStart(2, '0');

export function clock(hour: number, minute: number): string {
  return `${pad(hour)}:${pad(minute)}`;
}

function plural(n: number, one: string, many: string): string {
  return n === 1 ? one : `${n} ${many}`;
}

/** "Every 30 minutes", "Every 2 hours", "Every day". */
export function intervalText(seconds: number): string {
  if (seconds % 86_400 === 0) return seconds === 86_400 ? 'Every day' : `Every ${seconds / 86_400} days`;
  if (seconds % 3_600 === 0) return seconds === 3_600 ? 'Every hour' : `Every ${seconds / 3_600} hours`;
  if (seconds % 60 === 0) return seconds === 60 ? 'Every minute' : `Every ${seconds / 60} minutes`;
  return `Every ${plural(seconds, 'second', 'seconds')}`;
}

export function daysText(days: number[]): string {
  const sorted = [...days].sort((a, b) => a - b);
  if (sorted.length === 7) return 'every day';
  if (sorted.join() === '0,1,2,3,4') return 'weekdays';
  if (sorted.join() === '5,6') return 'weekends';
  return sorted.map((d) => DAY_LABELS[d] ?? '?').join(', ');
}

/** Local date and time, e.g. "Mon 19 Oct, 12:00". */
export function dateTimeText(ms: number): string {
  return new Intl.DateTimeFormat(undefined, { weekday: 'short', day: 'numeric', month: 'short', hour: '2-digit', minute: '2-digit' }).format(new Date(ms));
}

export function timingText(t: Timing): string {
  switch (t.kind) {
    case 'once':
      return `Once, ${dateTimeText(t.at)}`;
    case 'interval':
      return intervalText(t.seconds);
    case 'weekly':
      return `At ${clock(t.hour, t.minute)}, ${daysText(t.days)}`;
  }
}

/** "in 25 min", "in 2h 5m", "in 3d 4h", "now". */
export function relativeFuture(at: number, now: number): string {
  const s = Math.round((at - now) / 1000);
  if (s <= 0) return 'now';
  if (s < 90) return 'in under a minute';
  const m = Math.round(s / 60);
  if (m < 60) return `in ${m} min`;
  const h = Math.floor(m / 60);
  if (h < 24) return `in ${h}h ${m % 60}m`;
  return `in ${Math.floor(h / 24)}d ${h % 24}h`;
}

/** The status line of a schedule: when it next runs, or why it will not. */
export function statusText(s: Pick<Schedule, 'state' | 'nextRunAt' | 'endedReason'>, now: number): string {
  switch (s.state) {
    case 'paused':
      return 'Paused';
    case 'completed':
      return s.endedReason ? `Finished: ${s.endedReason}` : 'Finished';
    case 'cancelled':
      return 'Cancelled';
    case 'active':
      if (s.nextRunAt === null) return 'Waiting';
      return s.nextRunAt <= now ? 'Due, waiting for the chat to be free' : `Next run ${relativeFuture(s.nextRunAt, now)}`;
  }
}

/** Where a schedule's message goes, in words: "Reminder", "New chat in Helm" or the chat's title. */
export function destinationText(s: Pick<Schedule, 'chatTitle'> & { definition: Pick<Definition, 'kind' | 'destination' | 'chatId'> }): string {
  const { kind, destination, chatId } = s.definition;
  if (kind === 'reminder') return chatId ? `Reminder, opens ${s.chatTitle || 'a chat'}` : 'Reminder';
  if (destination === 'newChat') return `New chat in ${s.chatTitle || 'a project'}`;
  return s.chatTitle || 'Chat unavailable';
}

/** How a schedule ends by itself, in words ("Ends Mon 19 Oct, 12:00 · Up to 5 runs (2 so far)"); empty when it does not. */
export function endSummary(d: Pick<Definition, 'endAt' | 'maxRuns' | 'endScript' | 'endWords'>, runCount: number): string {
  const parts: string[] = [];
  if (d.endAt != null) parts.push(`Ends ${dateTimeText(d.endAt)}`);
  if (d.maxRuns != null) parts.push(`Up to ${d.maxRuns} ${d.maxRuns === 1 ? 'run' : 'runs'} (${runCount} so far)`);
  if (d.endScript) parts.push('Ends when its check program succeeds');
  if (d.endWords) parts.push(`Ends when the chat decides: ${d.endWords}`);
  return parts.join(' · ');
}

/** The schedules in `next` that finished since `seen` (id to finish reason). The first read (`seen` is null) announces none. */
export function freshEnded(seen: ReadonlyMap<string, string | null> | null, next: readonly Schedule[]): Schedule[] {
  if (!seen) return [];
  return next.filter((s) => s.endedReason && !seen.get(s.id));
}

/** The toast line for a schedule that finished by itself. */
export function endedText(s: Pick<Schedule, 'definition' | 'endedReason'>): string {
  return `Schedule "${s.definition.title}" finished: ${s.endedReason ?? 'it is done'}`;
}

/** The reminders in `next` that were not in `seen`. The first read (`seen` is null) announces none. */
export function freshReminders(seen: ReadonlySet<string> | null, next: readonly Reminder[]): Reminder[] {
  if (!seen) return [];
  return next.filter((r) => !seen.has(r.id));
}

/** The toast line for a reminder: its name, then the first line of its message. */
export function reminderText(r: Pick<Reminder, 'title' | 'message'>): string {
  const first = r.message.trim().split('\n', 1)[0]?.trim() ?? '';
  const line = first.length > 120 ? `${first.slice(0, 119)}…` : first;
  return line && line !== r.title ? `Reminder: ${r.title} - ${line}` : `Reminder: ${r.title}`;
}

// The editor's fields.

export type Kind = 'once' | 'interval' | 'weekly';

export interface Draft {
  kind: Kind;
  /** `datetime-local` text: YYYY-MM-DDTHH:mm in local time. */
  onceAt: string;
  /** Minutes between runs; fractions are rounded to whole seconds. */
  everyMinutes: string;
  /** `time` text: HH:mm. */
  at: string;
  days: boolean[];
  /** An interval's first run, when it has one; the editor has no field for it, so editing keeps it. */
  startAt: number | null;
}

/** A `datetime-local` value for an instant, in the machine's local time. */
export function toLocalInput(ms: number): string {
  const d = new Date(ms);
  return `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())}T${pad(d.getHours())}:${pad(d.getMinutes())}`;
}

/** Defaults when a kind is picked: one-time = an hour from now, every 30 minutes, 09:00 Monday to Friday. */
export function defaultDraft(now: number): Draft {
  return { kind: 'interval', onceAt: toLocalInput(now + 3_600_000), everyMinutes: '30', at: '09:00', days: [true, true, true, true, true, false, false], startAt: null };
}

export function timingToDraft(t: Timing, now: number): Draft {
  const d = defaultDraft(now);
  switch (t.kind) {
    case 'once':
      return { ...d, kind: 'once', onceAt: toLocalInput(t.at) };
    case 'interval':
      return { ...d, kind: 'interval', everyMinutes: String(Math.round((t.seconds / 60) * 1000) / 1000), startAt: t.startAt ?? null };
    case 'weekly':
      return { ...d, kind: 'weekly', at: clock(t.hour, t.minute), days: DAY_LABELS.map((_, i) => t.days.includes(i)) };
  }
}

export type Parsed<T> = { ok: true; value: T } | { ok: false; error: string };

export function draftToTiming(d: Draft, now: number): Parsed<Timing> {
  switch (d.kind) {
    case 'once': {
      const at = new Date(d.onceAt).getTime();
      if (!d.onceAt || Number.isNaN(at)) return { ok: false, error: 'Pick a date and time.' };
      if (at <= now) return { ok: false, error: 'Pick a time in the future.' };
      return { ok: true, value: { kind: 'once', at } };
    }
    case 'interval': {
      const minutes = Number(d.everyMinutes);
      if (!d.everyMinutes.trim() || !Number.isFinite(minutes)) return { ok: false, error: 'Enter how many minutes between runs.' };
      const seconds = Math.round(minutes * 60);
      if (seconds < MIN_INTERVAL_SECONDS || seconds > MAX_INTERVAL_SECONDS) return { ok: false, error: 'Repeat between every 1 minute and every 525,600 minutes.' };
      return { ok: true, value: d.startAt === null ? { kind: 'interval', seconds } : { kind: 'interval', seconds, startAt: d.startAt } };
    }
    case 'weekly': {
      const m = /^(\d{1,2}):(\d{2})$/.exec(d.at);
      if (!m) return { ok: false, error: 'Pick a time of day.' };
      const hour = Number(m[1]);
      const minute = Number(m[2]);
      if (hour > 23 || minute > 59) return { ok: false, error: 'Pick a time of day.' };
      const days = d.days.flatMap((on, i) => (on ? [i] : []));
      if (days.length === 0) return { ok: false, error: 'Pick at least one weekday.' };
      return { ok: true, value: { kind: 'weekly', hour, minute, days } };
    }
  }
}

/** Whether two timings are the same (an update sends timing only when it changed). */
export function sameTiming(a: Timing, b: Timing): boolean {
  return JSON.stringify(a) === JSON.stringify(b);
}

/** The shortest repeat for a schedule that starts a new chat on every run, in seconds. */
export const MIN_NEW_CHAT_SECONDS = 3600;

/** Why a timing is too fast for a new chat on every run, or null. */
export function newChatPaceProblem(t: Timing): string | null {
  return t.kind === 'interval' && t.seconds < MIN_NEW_CHAT_SECONDS ? 'A new chat each time can repeat at most once an hour.' : null;
}

/** The first problem with a title or message, or null. */
export function textProblem(title: string, message: string): string | null {
  const t = title.trim();
  if (!t) return 'Give the schedule a name.';
  if (new TextEncoder().encode(t).length > MAX_TITLE) return 'The name is too long (160 characters at most).';
  if (!message.trim()) return 'Write the message to send.';
  if (new TextEncoder().encode(message).length > MAX_MESSAGE) return 'The message is too long (8000 bytes at most).';
  return null;
}

// The editor's "ends by itself" fields.

export interface EndDraft {
  /** `datetime-local` text, or empty for no end time. */
  endAt: string;
  /** A whole number of runs, or empty for no limit. */
  maxRuns: string;
  /** A program and its arguments, or empty. */
  endScript: string;
  /** A condition in plain words, or empty. */
  endWords: string;
}

export interface EndFields {
  endAt: number | null;
  maxRuns: number | null;
  endScript: string | null;
  endWords: string | null;
}

export const MAX_RUNS_LIMIT = 100_000;

export function endToDraft(d: Pick<Definition, 'endAt' | 'maxRuns' | 'endScript' | 'endWords'> | null): EndDraft {
  return {
    endAt: d?.endAt != null ? toLocalInput(d.endAt) : '',
    maxRuns: d?.maxRuns != null ? String(d.maxRuns) : '',
    endScript: d?.endScript ?? '',
    endWords: d?.endWords ?? '',
  };
}

/** The end fields as the host takes them. An end time that was already set and not touched may be in the past (the schedule is about to end); a new one may not. */
export function draftToEnd(d: EndDraft, now: number, kind: ScheduleKind, before: Pick<Definition, 'endAt'> | null): Parsed<EndFields> {
  let endAt: number | null = null;
  if (d.endAt.trim()) {
    endAt = new Date(d.endAt).getTime();
    if (Number.isNaN(endAt)) return { ok: false, error: 'Pick a date and time to end.' };
    const untouched = before?.endAt != null && toLocalInput(before.endAt) === d.endAt;
    if (endAt <= now && !untouched) return { ok: false, error: 'The end time must be in the future.' };
    if (untouched) endAt = before?.endAt ?? endAt;
  }
  let maxRuns: number | null = null;
  if (d.maxRuns.trim()) {
    maxRuns = Number(d.maxRuns);
    if (!Number.isInteger(maxRuns) || maxRuns < 1 || maxRuns > MAX_RUNS_LIMIT) return { ok: false, error: 'The most runs must be a whole number from 1 to 100000.' };
  }
  const endWords = d.endWords.trim() || null;
  if (endWords && kind === 'reminder') return { ok: false, error: 'A reminder has no chat to judge a condition in words. Clear that field, or use an end time, a number of runs or a check program.' };
  if (endWords && new TextEncoder().encode(endWords).length > 1000) return { ok: false, error: 'The end condition is too long (1000 bytes at most).' };
  return { ok: true, value: { endAt, maxRuns, endScript: d.endScript.trim() || null, endWords } };
}
