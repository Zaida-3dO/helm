// Pure helpers for the Schedules pane: describing a timing in words, turning the editor's fields
// into a Timing (and back), and the relative "next run" text. Times are Unix milliseconds; weekdays
// count from Monday = 0 and days of the month from 1, as the host does.

import type { Definition, Reminder, Run, RunStatus, Schedule, ScheduleKind, Timing } from './api.ts';

export const DAY_LABELS = ['Mon', 'Tue', 'Wed', 'Thu', 'Fri', 'Sat', 'Sun'] as const;
export const MIN_INTERVAL_SECONDS = 60;
export const MAX_INTERVAL_SECONDS = 31_536_000;
export const MAX_TITLE = 160;
export const MAX_MESSAGE = 8000;
export const MAX_DESCRIPTION = 200;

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

/** 1 to "1st", 22 to "22nd", 13 to "13th". */
export function ordinal(n: number): string {
  const tens = n % 100;
  const suffix = tens >= 11 && tens <= 13 ? 'th' : ({ 1: 'st', 2: 'nd', 3: 'rd' } as Record<number, string>)[n % 10] ?? 'th';
  return `${n}${suffix}`;
}

/** "1st", "1st and 15th", "1st, 15th and 31st". */
export function monthDaysText(days: number[]): string {
  const words = [...days].sort((a, b) => a - b).map(ordinal);
  if (words.length <= 1) return words.join('');
  return `${words.slice(0, -1).join(', ')} and ${words[words.length - 1]}`;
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
      return t.startAt != null && t.seconds % 86_400 === 0 ? `${intervalText(t.seconds)} at ${clockOf(t.startAt)}` : intervalText(t.seconds);
    case 'weekly':
      return `At ${clock(t.hour, t.minute)}, ${daysText(t.days)}`;
    case 'monthly':
      return `At ${clock(t.hour, t.minute)} on the ${monthDaysText(t.days)} of each month`;
  }
}

/** The local time of day of an instant, as HH:mm. */
export function clockOf(ms: number): string {
  const d = new Date(ms);
  return clock(d.getHours(), d.getMinutes());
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

/** The next run beside a schedule's name in a chat: "next run 18:00", "next run tomorrow", or why there is none. */
export function nextRunWords(s: Pick<Schedule, 'state' | 'nextRunAt'>, now: number): string {
  if (s.state !== 'active') return { paused: 'paused', completed: 'finished', cancelled: 'cancelled' }[s.state];
  if (s.nextRunAt === null || s.nextRunAt <= now) return '';
  const day = (ms: number) => new Date(ms).setHours(0, 0, 0, 0);
  const days = Math.round((day(s.nextRunAt) - day(now)) / 86_400_000);
  if (days === 0) return `next run ${clockOf(s.nextRunAt)}`;
  return days === 1 ? 'next run tomorrow' : `next run ${dateTimeText(s.nextRunAt)}`;
}

/** The small line under a row's time: "today" ("now" once it is due), "tomorrow" or a weekday
 *  within the week, else the day and month. */
export function dayWord(at: number, now: number): string {
  const day = (ms: number) => new Date(ms).setHours(0, 0, 0, 0);
  const days = Math.round((day(at) - day(now)) / 86_400_000);
  if (days <= 0) return at <= now ? 'now' : 'today';
  if (days === 1) return 'tomorrow';
  if (days <= 7) return DAY_LABELS[(new Date(at).getDay() + 6) % 7]!;
  const d = new Date(at);
  return `${d.getDate()} ${MONTHS_SHORT[d.getMonth()]}`;
}

const MONTHS_SHORT = ['Jan', 'Feb', 'Mar', 'Apr', 'May', 'Jun', 'Jul', 'Aug', 'Sep', 'Oct', 'Nov', 'Dec'];

/** One run time as a person says it: "today 18:00", "tomorrow 09:00", "Friday 10:00", or the full
 *  day beyond the week. */
export function runWord(at: number, now: number): string {
  const day = (ms: number) => new Date(ms).setHours(0, 0, 0, 0);
  const days = Math.round((day(at) - day(now)) / 86_400_000);
  const time = clockOf(at);
  if (days === 0) return `today ${time}`;
  if (days === 1) return `tomorrow ${time}`;
  if (days > 1 && days <= 7) return `${FULL_DAYS[new Date(at).getDay()]} ${time}`;
  return dateTimeText(at);
}

const FULL_DAYS = ['Sunday', 'Monday', 'Tuesday', 'Wednesday', 'Thursday', 'Friday', 'Saturday'];

/** The next instants a timing fires at, soonest first: one for `once`, two for the rest. Empty when
 *  the first run is already past and nothing follows (a `once` in the past). */
export function nextRuns(t: Timing, now: number): number[] {
  const withTime = (d: Date, hour: number, minute: number) => new Date(d.getFullYear(), d.getMonth(), d.getDate(), hour, minute).getTime();
  switch (t.kind) {
    case 'once':
      return t.at > now ? [t.at] : [];
    case 'interval': {
      const step = t.seconds * 1000;
      let x = t.startAt ?? now;
      if (x <= now) x = now + (Math.floor((now - x) / step) + 1) * step;
      return [x, x + step];
    }
    case 'weekly': {
      const out: number[] = [];
      const start = new Date(now);
      for (let i = 0; out.length < 2 && i < 400; i += 1) {
        // By the calendar, not by 24 hours: the day the clocks change is 23 or 25 hours long.
        const d = new Date(start.getFullYear(), start.getMonth(), start.getDate() + i);
        if (!t.days.includes((d.getDay() + 6) % 7)) continue;
        const x = withTime(d, t.hour, t.minute);
        if (x > now) out.push(x);
      }
      return out;
    }
    case 'monthly': {
      const out: number[] = [];
      const start = new Date(now);
      for (let i = 0; out.length < 2 && i < 400; i += 1) {
        const d = new Date(start.getFullYear(), start.getMonth() + i, 1);
        for (const day of [...t.days].sort((a, b) => a - b)) {
          const last = new Date(d.getFullYear(), d.getMonth() + 1, 0).getDate();
          const x = withTime(new Date(d.getFullYear(), d.getMonth(), Math.min(day, last)), t.hour, t.minute);
          if (x > now && !out.includes(x)) out.push(x);
          if (out.length === 2) break;
        }
      }
      return out;
    }
  }
}

/** "Next: Friday 10:00, then Monday 10:00." — the line under the editor's when. Null when there is
 *  no run left to show. */
export function nextRunsText(t: Timing, now: number): string | null {
  const runs = nextRuns(t, now);
  if (runs.length === 0) return null;
  return `Next: ${runWord(runs[0]!, now)}${runs[1] ? `, then ${runWord(runs[1]!, now)}` : ''}.`;
}

/** A repeat this often or oftener is in trouble only when several runs in a row go wrong. */
const OFTEN_SECONDS = 6 * 3600;
const OFTEN_RUNS = 3;

const UNFINISHED: readonly RunStatus[] = ['dispatching', 'checking', 'started', 'retrying'];
const WRONG: readonly RunStatus[] = ['failed', 'blocked', 'uncertain'];

/** The run to report a schedule as in trouble with, or null: its newest finished run went wrong, so a
 *  later good one clears it. One that repeats every 6 hours or less needs its last 3 finished runs
 *  to have gone wrong. */
export function troubledRun(t: Timing, runs: readonly Run[]): Run | null {
  const need = t.kind === 'interval' && t.seconds <= OFTEN_SECONDS ? OFTEN_RUNS : 1;
  const last = runs
    .filter((r) => !UNFINISHED.includes(r.status))
    .sort((a, b) => b.scheduledAt - a.scheduledAt)
    .slice(0, need);
  return last.length === need && last.every((r) => WRONG.includes(r.status)) ? last[0]! : null;
}

/** Whether the schedule stands still until its program is approved: on the card in the chat that made
 * it, or by saving the program in the editor. */
export function needsApproval(s: { state: Schedule['state']; definition: Pick<Definition, 'kind' | 'script'> }): boolean {
  return s.state === 'active' && s.definition.kind === 'script' && !s.definition.script;
}

/** The status line of a schedule: when it next runs, or why it will not. */
export function statusText(s: Pick<Schedule, 'state' | 'nextRunAt' | 'endedReason'> & { definition: Pick<Definition, 'kind' | 'script' | 'destination' | 'message'> }, now: number): string {
  const program = s.definition.kind === 'script';
  switch (s.state) {
    case 'paused':
      return 'Paused';
    case 'completed':
      return s.endedReason ? `Finished: ${s.endedReason}` : 'Finished';
    case 'cancelled':
      return 'Cancelled';
    case 'active':
      if (needsApproval(s)) return 'Its program needs your approval';
      if (s.nextRunAt === null) return 'Waiting';
      if (s.nextRunAt > now) return `Next run ${relativeFuture(s.nextRunAt, now)}`;
      if (s.definition.destination === 'newChat' && sends(s.definition)) {
        return program ? 'Due. It opens one chat an hour at most, once its last one has started' : 'Due, waiting for its last chat to start';
      }
      return program ? 'Due, waiting for its last run or its chat to finish' : 'Due, waiting for the chat to be free';
  }
}

const RUN_TEXT: Record<RunStatus, string> = {
  dispatching: 'Sending',
  checking: 'Running its program',
  nothingToDo: 'Nothing to do',
  started: 'Working',
  retrying: 'Trying again',
  done: 'Finished',
  failed: 'Failed',
  blocked: 'Chat unavailable',
  uncertain: 'Unknown',
};

/** What a run came to, in words. */
export function runText(r: Pick<Run, 'status'>, d: Pick<Definition, 'kind' | 'message'>): string {
  return r.status === 'failed' && !sends(d) ? 'Did not work' : RUN_TEXT[r.status];
}

/** Whether a schedule may send its message to a chat: a reminder never does, nor does a program with no message. */
export function sends(d: Pick<Definition, 'kind' | 'message'>): boolean {
  return d.kind === 'prompt' || (d.kind === 'script' && d.message.trim() !== '');
}

/** Where a schedule's message goes, in words: "Reminder", "New chat in Helm" or the chat's title. */
export function destinationText(s: Pick<Schedule, 'chatTitle'> & { definition: Pick<Definition, 'kind' | 'destination' | 'chatId' | 'message'> }): string {
  const { kind, destination, chatId } = s.definition;
  if (kind === 'script') {
    if (!sends(s.definition)) return 'Program';
    return destination === 'newChat' ? `Program, can start a chat in ${s.chatTitle || 'a project'}` : `Program, can write to ${s.chatTitle || 'a chat that is gone'}`;
  }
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

export type Kind = 'once' | 'interval' | 'days' | 'weekly' | 'monthly';

export interface Draft {
  kind: Kind;
  /** `datetime-local` text: YYYY-MM-DDTHH:mm in local time. */
  onceAt: string;
  /** Minutes between runs; fractions are rounded to whole seconds. */
  everyMinutes: string;
  /** `time` text: HH:mm. */
  at: string;
  days: boolean[];
  /** The days of the month a monthly schedule runs on, e.g. "1, 15". */
  monthDays: string;
  /** Days between runs of an "every N days" schedule. */
  everyDays: string;
  /** An interval's first run, when it has one; editing keeps it while it still fits the fields. */
  startAt: number | null;
  /** The `everyDays` that `startAt` was read with, so a start in the past is kept only while it still fits. */
  startEvery: string;
}

/** A `datetime-local` value for an instant, in the machine's local time. */
export function toLocalInput(ms: number): string {
  const d = new Date(ms);
  return `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())}T${pad(d.getHours())}:${pad(d.getMinutes())}`;
}

/** Defaults when a kind is picked: one-time = an hour from now, every 30 minutes, 09:00 Monday to Friday, the 1st of the month, every 2 days. */
export function defaultDraft(now: number): Draft {
  return { kind: 'interval', onceAt: toLocalInput(now + 3_600_000), everyMinutes: '30', at: '09:00', days: [true, true, true, true, true, false, false], monthDays: '1', everyDays: '2', startAt: null, startEvery: '' };
}

export function timingToDraft(t: Timing, now: number): Draft {
  const d = defaultDraft(now);
  switch (t.kind) {
    case 'once':
      return { ...d, kind: 'once', onceAt: toLocalInput(t.at) };
    case 'interval':
      if (t.startAt != null && t.seconds % 86_400 === 0) {
        const everyDays = String(t.seconds / 86_400);
        return { ...d, kind: 'days', everyDays, at: clockOf(t.startAt), startAt: t.startAt, startEvery: everyDays };
      }
      return { ...d, kind: 'interval', everyMinutes: String(Math.round((t.seconds / 60) * 1000) / 1000), startAt: t.startAt ?? null };
    case 'weekly':
      return { ...d, kind: 'weekly', at: clock(t.hour, t.minute), days: DAY_LABELS.map((_, i) => t.days.includes(i)) };
    case 'monthly':
      return { ...d, kind: 'monthly', at: clock(t.hour, t.minute), monthDays: [...t.days].sort((a, b) => a - b).join(', ') };
  }
}

/** The draft with another kind picked. A start that belongs to an "every N days" schedule does not carry over. */
export function withKind(d: Draft, kind: Kind): Draft {
  return { ...d, kind, startAt: d.kind === 'days' && kind !== 'days' ? null : d.startAt };
}

/** The first moment after `now` that the local clock reads `time` (HH:mm), or null for a bad time. */
export function nextLocalTime(time: string, now: number): number | null {
  const m = /^(\d{1,2}):(\d{2})$/.exec(time);
  if (!m || Number(m[1]) > 23 || Number(m[2]) > 59) return null;
  const at = new Date(now);
  at.setHours(Number(m[1]), Number(m[2]), 0, 0);
  if (at.getTime() <= now) at.setDate(at.getDate() + 1);
  return at.getTime();
}

/** The days of the month in a text such as "1, 15", or a plain sentence about what is wrong. */
export function parseMonthDays(text: string): Parsed<number[]> {
  const parts = text.split(/[\s,]+/).filter(Boolean);
  if (parts.length === 0) return { ok: false, error: 'Enter the days of the month, such as 1, 15.' };
  const days = parts.map((p) => (/^\d{1,2}$/.test(p) ? Number(p) : NaN));
  if (days.some((n) => !(n >= 1 && n <= 31))) return { ok: false, error: 'Pick days of the month between 1 and 31.' };
  if (new Set(days).size !== days.length) return { ok: false, error: 'Each day can be picked once.' };
  return { ok: true, value: [...days].sort((a, b) => a - b) };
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
    case 'days': {
      if (!/^\d{1,3}$/.test(d.everyDays.trim())) return { ok: false, error: 'Enter how many days between runs.' };
      const n = Number(d.everyDays);
      if (n < 1 || n > 365) return { ok: false, error: 'Repeat between every 1 day and every 365 days.' };
      const first = nextLocalTime(d.at, now);
      if (first === null) return { ok: false, error: 'Pick a time of day.' };
      const keep = d.startAt !== null && clockOf(d.startAt) === d.at && (d.startAt > now || d.everyDays === d.startEvery);
      return { ok: true, value: { kind: 'interval', seconds: n * 86_400, startAt: keep && d.startAt !== null ? d.startAt : first } };
    }
    case 'monthly': {
      const m = /^(\d{1,2}):(\d{2})$/.exec(d.at);
      if (!m || Number(m[1]) > 23 || Number(m[2]) > 59) return { ok: false, error: 'Pick a time of day.' };
      const days = parseMonthDays(d.monthDays);
      if (!days.ok) return days;
      return { ok: true, value: { kind: 'monthly', hour: Number(m[1]), minute: Number(m[2]), days: days.value } };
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

/** The first problem with a title or message, or null. Only a program can go without a message. */
export function textProblem(title: string, message: string, kind: ScheduleKind): string | null {
  const t = title.trim();
  if (!t) return 'Give the schedule a name.';
  if (new TextEncoder().encode(t).length > MAX_TITLE) return 'The name is too long (160 characters at most).';
  if (!message.trim() && kind !== 'script') return 'Write the message to send.';
  if (new TextEncoder().encode(message).length > MAX_MESSAGE) return 'The message is too long (8000 bytes at most).';
  return null;
}

/** The first problem with a description, or null. A schedule made now must say what it does and
 * why; one made before the field may keep going without, and an edit may take it away again. */
export function descriptionProblem(description: string, required: boolean): string | null {
  const d = description.trim();
  if (!d) return required ? 'Say what the schedule does and why, in one or two sentences.' : null;
  if (new TextEncoder().encode(d).length > MAX_DESCRIPTION) return 'The description is too long (200 characters at most).';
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

/** One label-and-value line of a card. */
export interface CardFact {
  label: string;
  value: string;
}

/**
 * What the card over a schedule's line says: how often it runs, when it last ran and when it runs
 * next, and how it ends. `lastRun` is the newest run once the card has read it, null before that.
 * The schedule may be gone or on another PC's list: the card then stands on the message alone —
 * when this ran — with a note saying where the schedule is.
 */
export function scheduleCardFacts(a: {
  schedule: Schedule | undefined;
  /** When the message arrived: the run that sent it. */
  timestamp: number;
  lastRun: Run | null;
  /** The chat runs on another PC, whose schedules this list does not hold. */
  remoteDevice: string | undefined;
  now: number;
}): { facts: CardFact[]; note: string | null } {
  const { schedule, timestamp, lastRun, remoteDevice, now } = a;
  if (!schedule) {
    return {
      facts: [{ label: 'Ran', value: dateTimeText(timestamp) }],
      note: remoteDevice ? `This schedule runs on ${remoteDevice}.` : 'The schedule is not on this PC’s list.',
    };
  }
  const facts: CardFact[] = [{ label: 'Runs', value: timingText(schedule.definition.timing) }];
  const last = lastRun && lastRun.startedAt > 0 ? lastRun.startedAt : lastRun?.scheduledAt;
  facts.push({
    label: 'Last run',
    value: lastRun && last ? `${dateTimeText(last)} · ${runText(lastRun, schedule.definition)}` : dateTimeText(timestamp),
  });
  facts.push({
    label: 'Next run',
    value: schedule.state === 'active' && schedule.nextRunAt !== null ? dateTimeText(schedule.nextRunAt) : statusText(schedule, now),
  });
  const ends = endSummary(schedule.definition, schedule.runCount);
  if (ends) facts.push({ label: 'Ends', value: ends.replace(/^Ends /, '') });
  return { facts, note: null };
}
