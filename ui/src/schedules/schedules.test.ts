import assert from 'node:assert/strict';
import { test } from 'node:test';
import { EventBus } from '../api/events.ts';
import type { Api } from '../api/client.ts';
import type { Reminder, Schedule, ScheduleList, Timing } from './api.ts';
import {
  daysText,
  destinationText,
  draftToEnd,
  endedText,
  endSummary,
  endToDraft,
  freshEnded,
  freshReminders,
  newChatPaceProblem,
  reminderText,
  defaultDraft,
  draftToTiming,
  intervalText,
  dayWord,
  nextRuns,
  nextRunsText,
  relativeFuture,
  runText,
  sameTiming,
  needsApproval,
  scheduleCardFacts,
  statusText,
  textProblem,
  descriptionProblem,
  timingText,
  timingToDraft,
  toLocalInput,
  withKind,
} from './model.ts';
import { ScheduleStore } from './store.ts';

const NOW = new Date(2026, 9, 19, 9, 0, 0).getTime(); // Monday 09:00 local

test('timings read in plain words', () => {
  assert.equal(intervalText(1800), 'Every 30 minutes');
  assert.equal(intervalText(60), 'Every minute');
  assert.equal(intervalText(3600), 'Every hour');
  assert.equal(intervalText(7200), 'Every 2 hours');
  assert.equal(intervalText(86_400), 'Every day');
  assert.equal(intervalText(90), 'Every 90 seconds');
  assert.equal(daysText([0, 1, 2, 3, 4, 5, 6]), 'every day');
  assert.equal(daysText([4, 0, 3, 1, 2]), 'weekdays');
  assert.equal(daysText([6, 5]), 'weekends');
  assert.equal(daysText([2, 0]), 'Mon, Wed');
  assert.equal(timingText({ kind: 'weekly', hour: 12, minute: 5, days: [0, 1, 2, 3, 4, 5, 6] }), 'At 12:05, every day');
  assert.match(timingText({ kind: 'once', at: NOW }), /^Once, /);
  for (const [days, text] of [
    [[1], '1st'],
    [[15, 1], '1st and 15th'],
    [[31, 2, 22], '2nd, 22nd and 31st'],
    [[11, 12, 13, 23], '11th, 12th, 13th and 23rd'],
  ] as const) {
    assert.equal(timingText({ kind: 'monthly', hour: 10, minute: 0, days: [...days] }), `At 10:00 on the ${text} of each month`);
  }
  const at2200 = new Date(2026, 9, 19, 22, 0, 0).getTime();
  assert.equal(timingText({ kind: 'interval', seconds: 4 * 86_400, startAt: at2200 }), 'Every 4 days at 22:00');
  assert.equal(timingText({ kind: 'interval', seconds: 86_400, startAt: at2200 }), 'Every day at 22:00');
  assert.equal(timingText({ kind: 'interval', seconds: 7200, startAt: at2200 }), 'Every 2 hours');
});

test('the editor defaults are 30 minutes, 09:00 on weekdays, and an hour from now', () => {
  const d = defaultDraft(NOW);
  assert.equal(d.everyMinutes, '30');
  assert.equal(d.at, '09:00');
  assert.deepEqual(d.days, [true, true, true, true, true, false, false]);
  assert.equal(d.onceAt, '2026-10-19T10:00');
});

test('fields become a timing, and a timing becomes the same fields', () => {
  const every = { ...defaultDraft(NOW), kind: 'interval' as const, everyMinutes: '1.5' };
  assert.deepEqual(draftToTiming(every, NOW), { ok: true, value: { kind: 'interval', seconds: 90 } });
  const weekly = { ...defaultDraft(NOW), kind: 'weekly' as const, at: '12:00', days: [true, false, false, false, false, false, true] };
  const w = draftToTiming(weekly, NOW);
  assert.deepEqual(w, { ok: true, value: { kind: 'weekly', hour: 12, minute: 0, days: [0, 6] } });
  if (w.ok) assert.deepEqual(timingToDraft(w.value, NOW), { ...weekly, onceAt: defaultDraft(NOW).onceAt, everyMinutes: '30' });
  // Editing an interval keeps its start; one without a start stays without the key.
  const anchored = { kind: 'interval' as const, seconds: 600, startAt: NOW + 60_000 };
  assert.deepEqual(draftToTiming(timingToDraft(anchored, NOW), NOW), { ok: true, value: anchored });
  assert.deepEqual(draftToTiming(timingToDraft({ kind: 'interval', seconds: 600 }, NOW), NOW), { ok: true, value: { kind: 'interval', seconds: 600 } });
  const retimed = draftToTiming({ ...timingToDraft(anchored, NOW), everyMinutes: '5' }, NOW);
  assert.deepEqual(retimed, { ok: true, value: { kind: 'interval', seconds: 300, startAt: NOW + 60_000 } });
  const once = draftToTiming({ ...defaultDraft(NOW), kind: 'once' }, NOW);
  assert.equal(once.ok && once.value.kind === 'once' && once.value.at, NOW + 3_600_000);
  assert.equal(toLocalInput(NOW + 3_600_000), '2026-10-19T10:00');
});

test('monthly and every-N-days fields round-trip and refuse what cannot run', () => {
  const base = defaultDraft(NOW);
  // Monthly: "15, 1" is sorted, and reads back the same way.
  const monthly = draftToTiming({ ...base, kind: 'monthly', at: '10:00', monthDays: '15, 1' }, NOW);
  assert.deepEqual(monthly, { ok: true, value: { kind: 'monthly', hour: 10, minute: 0, days: [1, 15] } });
  if (monthly.ok) {
    const back = timingToDraft(monthly.value, NOW);
    assert.deepEqual([back.kind, back.at, back.monthDays], ['monthly', '10:00', '1, 15']);
    assert.deepEqual(draftToTiming(back, NOW), monthly);
  }
  for (const [monthDays, problem] of [
    ['0', /between 1 and 31/],
    ['32', /between 1 and 31/],
    ['1, x', /between 1 and 31/],
    ['1,1', /once/],
    ['', /days of the month/],
    ['  ,', /days of the month/],
  ] as const) {
    const r = draftToTiming({ ...base, kind: 'monthly', monthDays }, NOW);
    assert.equal(r.ok, false, monthDays);
    if (!r.ok) assert.match(r.error, problem, monthDays);
  }
  assert.equal(draftToTiming({ ...base, kind: 'monthly', at: '24:00' }, NOW).ok, false);
  assert.equal(draftToTiming({ ...base, kind: 'monthly', monthDays: '29, 30, 31' }, NOW).ok, true);

  // Every N days: the first run is the next local occurrence of the time.
  const days = draftToTiming({ ...base, kind: 'days', everyDays: '4', at: '22:00' }, NOW);
  const at2200 = new Date(2026, 9, 19, 22, 0, 0).getTime();
  assert.deepEqual(days, { ok: true, value: { kind: 'interval', seconds: 4 * 86_400, startAt: at2200 } });
  // A time already gone today starts tomorrow.
  const early = draftToTiming({ ...base, kind: 'days', everyDays: '1', at: '08:30' }, NOW);
  assert.deepEqual(early, { ok: true, value: { kind: 'interval', seconds: 86_400, startAt: new Date(2026, 9, 20, 8, 30, 0).getTime() } });
  // An existing schedule reads back into the same fields, and unchanged fields give the same
  // timing even when its start is long past; a new N or time starts over from the next time.
  const old = { kind: 'interval' as const, seconds: 4 * 86_400, startAt: new Date(2026, 8, 1, 22, 0, 0).getTime() };
  const draft = timingToDraft(old, NOW);
  assert.deepEqual([draft.kind, draft.everyDays, draft.at], ['days', '4', '22:00']);
  assert.deepEqual(draftToTiming(draft, NOW), { ok: true, value: old });
  assert.deepEqual(draftToTiming({ ...draft, everyDays: '3' }, NOW), { ok: true, value: { kind: 'interval', seconds: 3 * 86_400, startAt: at2200 } });
  assert.deepEqual(draftToTiming({ ...draft, at: '07:00' }, NOW), { ok: true, value: { kind: 'interval', seconds: 4 * 86_400, startAt: new Date(2026, 9, 20, 7, 0, 0).getTime() } });
  // An interval of whole days with no start, or of other lengths, is still "every N minutes".
  assert.equal(timingToDraft({ kind: 'interval', seconds: 86_400 }, NOW).kind, 'interval');
  assert.equal(timingToDraft({ kind: 'interval', seconds: 7200, startAt: at2200 }, NOW).kind, 'interval');
  // Leaving "every N days" drops its start, so it cannot leak into a minutes interval.
  assert.equal(withKind(draft, 'interval').startAt, null);
  assert.equal(withKind(draft, 'days').startAt, draft.startAt);
  for (const everyDays of ['0', '366', '', '1.5', 'x']) {
    assert.equal(draftToTiming({ ...base, kind: 'days', everyDays }, NOW).ok, false, everyDays);
  }
});

test('bad fields name what to fix', () => {
  const d = defaultDraft(NOW);
  const err = (x: Parameters<typeof draftToTiming>[0]) => {
    const r = draftToTiming(x, NOW);
    return r.ok ? null : r.error;
  };
  assert.match(err({ ...d, kind: 'interval', everyMinutes: '0.5' }) ?? '', /1 minute/);
  assert.match(err({ ...d, kind: 'interval', everyMinutes: '' }) ?? '', /minutes/);
  assert.match(err({ ...d, kind: 'interval', everyMinutes: '600000' }) ?? '', /525,600/);
  assert.match(err({ ...d, kind: 'once', onceAt: '2026-10-19T08:59' }) ?? '', /future/);
  assert.match(err({ ...d, kind: 'once', onceAt: '' }) ?? '', /date/);
  assert.match(err({ ...d, kind: 'weekly', days: d.days.map(() => false) }) ?? '', /weekday/);
  assert.match(err({ ...d, kind: 'weekly', at: '25:00' }) ?? '', /time of day/);
  assert.equal(err({ ...d, kind: 'interval', everyMinutes: '1' }), null);
});

test('titles and messages are checked the way the host checks them', () => {
  assert.match(textProblem('  ', 'x', 'prompt') ?? '', /name/);
  assert.match(textProblem('a', ' ', 'prompt') ?? '', /message/);
  assert.equal(textProblem('a', ' ', 'script'), null, 'a program may do the whole job');
  assert.match(textProblem('é'.repeat(81), 'x', 'prompt') ?? '', /too long/, '162 bytes');
  assert.equal(textProblem('é'.repeat(80), 'x', 'prompt'), null, '160 bytes');
  assert.match(textProblem('a', 'x'.repeat(8001), 'prompt') ?? '', /8000/);
  // The description: required when a schedule is made, checked when given.
  assert.match(descriptionProblem('  ', true) ?? '', /say what/i);
  assert.equal(descriptionProblem('  ', false), null, 'an old schedule may stay without one');
  assert.match(descriptionProblem('é'.repeat(101), false) ?? '', /too long/, '202 bytes');
  assert.equal(descriptionProblem('é'.repeat(100), false), null, '200 bytes');
  assert.equal(descriptionProblem('Watches the build.', false), null);
  assert.equal(sameTiming({ kind: 'interval', seconds: 60 }, { kind: 'interval', seconds: 60 }), true);
  assert.equal(sameTiming({ kind: 'interval', seconds: 60 }, { kind: 'interval', seconds: 61 }), false);
});

test('the status line says when it runs or why it does not', () => {
  const sent = { kind: 'prompt', destination: 'chat', message: 'Go' } as const;
  assert.equal(statusText({ state: 'paused', nextRunAt: NOW + 1, endedReason: null, definition: sent }, NOW), 'Paused');
  assert.equal(statusText({ state: 'completed', nextRunAt: null, endedReason: null, definition: sent }, NOW), 'Finished');
  assert.equal(statusText({ state: 'completed', nextRunAt: null, endedReason: 'ran 3 times', definition: sent }, NOW), 'Finished: ran 3 times');
  assert.equal(statusText({ state: 'cancelled', nextRunAt: null, endedReason: null, definition: sent }, NOW), 'Cancelled');
  assert.equal(statusText({ state: 'active', nextRunAt: NOW + 25 * 60_000, endedReason: null, definition: sent }, NOW), 'Next run in 25 min');
  assert.match(statusText({ state: 'active', nextRunAt: NOW - 1, endedReason: null, definition: sent }, NOW), /waiting for the chat/);
  const program = { state: 'active', nextRunAt: NOW - 1, endedReason: null } as const;
  assert.match(statusText({ ...program, definition: { ...sent, kind: 'script' } }, NOW), /^Its program needs/);
  assert.match(statusText({ ...program, definition: { ...sent, kind: 'script', script: 'node look.js' } }, NOW), /its last run or its chat/);
  assert.match(statusText({ ...program, definition: { ...sent, kind: 'script', destination: 'newChat', script: 'node look.js' } }, NOW), /one chat an hour/);
  assert.match(statusText({ ...program, definition: { ...sent, destination: 'newChat' } }, NOW), /its last chat to start/);
  assert.deepEqual([needsApproval({ state: 'active', definition: { kind: 'script' } }), needsApproval({ state: 'paused', definition: { kind: 'script' } })], [true, false]);
  for (const [status, kind, message, text] of [
    ['started', 'script', 'Go', 'Working'],
    ['done', 'prompt', 'Go', 'Finished'],
    ['nothingToDo', 'script', 'Go', 'Nothing to do'],
    ['failed', 'script', 'Go', 'Failed'],
    ['failed', 'script', '', 'Did not work'],
    ['failed', 'prompt', 'Go', 'Failed'],
  ] as const) {
    assert.equal(runText({ status }, { kind, message }), text, `${status} ${kind}`);
  }
  assert.equal(relativeFuture(NOW + 125 * 60_000, NOW), 'in 2h 5m');
  assert.equal(relativeFuture(NOW + 52 * 3_600_000, NOW), 'in 2d 4h');
});

test('the editor shows the next two runs, and the small line under a row says how far off', () => {
  const weekly: Timing = { kind: 'weekly', hour: 10, minute: 0, days: [0, 4] };
  assert.deepEqual(nextRuns(weekly, NOW), [new Date(2026, 9, 19, 10, 0).getTime(), new Date(2026, 9, 23, 10, 0).getTime()]);
  assert.equal(nextRunsText(weekly, NOW), 'Next: today 10:00, then Friday 10:00.');
  // The clocks go back on 25 October 2026 there: that Sunday is 25 hours long and is still one day.
  const tz = process.env.TZ;
  process.env.TZ = 'Europe/London';
  try {
    const sundays: Timing = { kind: 'weekly', hour: 10, minute: 0, days: [6] };
    assert.deepEqual(
      nextRuns(sundays, Date.UTC(2026, 9, 24, 11, 0)).map((x) => new Date(x).toISOString()),
      ['2026-10-25T10:00:00.000Z', '2026-11-01T10:00:00.000Z'],
    );
  } finally {
    if (tz === undefined) delete process.env.TZ;
    else process.env.TZ = tz;
  }
  const monthly: Timing = { kind: 'monthly', hour: 9, minute: 0, days: [1, 15] };
  assert.deepEqual(nextRuns(monthly, NOW), [new Date(2026, 10, 1, 9, 0).getTime(), new Date(2026, 10, 15, 9, 0).getTime()]);
  assert.deepEqual(nextRuns({ kind: 'interval', seconds: 600 }, NOW), [NOW + 600_000, NOW + 1_200_000]);
  assert.deepEqual(nextRuns({ kind: 'once', at: NOW + 3_600_000 }, NOW), [NOW + 3_600_000]);
  assert.deepEqual(nextRuns({ kind: 'once', at: NOW - 1 }, NOW), []);
  assert.equal(nextRunsText({ kind: 'once', at: NOW - 1 }, NOW), null);
  // The small line says which day it runs: the row's status column carries "in 25 min".
  assert.equal(dayWord(NOW + 25 * 60_000, NOW), 'today');
  assert.equal(dayWord(NOW - 60_000, NOW), 'now');
  assert.equal(dayWord(new Date(2026, 9, 20, 9, 0).getTime(), NOW), 'tomorrow');
  assert.equal(dayWord(new Date(2026, 9, 22, 9, 0).getTime(), NOW), 'Thu');
  assert.equal(dayWord(new Date(2026, 10, 8, 9, 0).getTime(), NOW), '8 Nov');
});

test('the card over a schedule line says what it is, when it ran and when it runs next', () => {
  const ran = { scheduleId: 's1', scheduledAt: NOW - 1800_000, startedAt: NOW - 1800_000, status: 'done' as const, chatId: 'c1', error: null };
  const s = sched({ nextRunAt: NOW + 1800_000, runCount: 3, definition: { title: 'Check-in', message: 'hi', timing: { kind: 'interval', seconds: 1800 }, kind: 'prompt', destination: 'chat', chatId: 'c1', maxRuns: 10 } });
  const found = scheduleCardFacts({ schedule: s, timestamp: NOW - 1800_000, lastRun: ran, remoteDevice: undefined, now: NOW });
  assert.equal(found.note, null);
  assert.deepEqual(found.facts.map((f) => f.label), ['Runs', 'Last run', 'Next run', 'Ends']);
  assert.equal(found.facts[0]!.value, 'Every 30 minutes');
  assert.match(found.facts[1]!.value, /· Finished$/);
  assert.match(found.facts[2]!.value, /09:30/);
  assert.equal(found.facts[3]!.value, 'Up to 10 runs (3 so far)');
  // Before the runs are read, the message's own time stands for the run that sent it.
  const unread = scheduleCardFacts({ schedule: s, timestamp: NOW - 1800_000, lastRun: null, remoteDevice: undefined, now: NOW });
  assert.match(unread.facts[1]!.value, /08:30/);
  // A one-off that finished, and a paused one: the card says so where the next run would be.
  const done = sched({ state: 'completed', nextRunAt: null, endedReason: 'reached its end time' });
  const doneFacts = scheduleCardFacts({ schedule: done, timestamp: NOW, lastRun: null, remoteDevice: undefined, now: NOW }).facts;
  assert.equal(doneFacts[2]!.value, 'Finished: reached its end time');
  const paused = scheduleCardFacts({ schedule: sched({ state: 'paused', nextRunAt: null }), timestamp: NOW, lastRun: null, remoteDevice: undefined, now: NOW }).facts;
  assert.equal(paused[2]!.value, 'Paused');
  // The schedule gone from this PC's list, or on another PC's: the card stands on the message.
  const gone = scheduleCardFacts({ schedule: undefined, timestamp: NOW, lastRun: ran, remoteDevice: undefined, now: NOW });
  assert.equal(gone.facts.length, 1);
  assert.equal(gone.facts[0]!.label, 'Ran');
  assert.match(gone.facts[0]!.value, /09:00/);
  assert.equal(gone.note, 'The schedule is not on this PC’s list.');
  const remote = scheduleCardFacts({ schedule: undefined, timestamp: NOW, lastRun: null, remoteDevice: 'the other PC', now: NOW });
  assert.equal(remote.note, 'This schedule runs on the other PC.');
});

// The store.

function sched(over: Partial<Schedule> = {}): Schedule {
  return {
    id: 's1',
    definition: { title: 'Check-in', message: 'hi', timing: { kind: 'interval', seconds: 1800 }, kind: 'prompt', destination: 'chat', chatId: 'c1' },
    state: 'active',
    nextRunAt: NOW,
    revision: 1,
    createdAt: NOW,
    chatTitle: 'Chat',
    endedReason: null,
    runCount: 0,
    ...over,
  };
}

function fakeApi(lists: ScheduleList[]): { api: Api; calls: [string, unknown][] } {
  const calls: [string, unknown][] = [];
  let n = 0;
  const api = (async (op: string, args?: unknown) => {
    calls.push([op, args]);
    if (op === 'schedule_list') return lists[Math.min(n++, lists.length - 1)];
    if (op === 'schedule_runs') return { runs: [] };
    return sched();
  }) as Api;
  return { api, calls };
}

const empty = (schedules: Schedule[]): ScheduleList => ({ schedules, templates: [], now: NOW });
const flush = () => new Promise((r) => setTimeout(r, 0));

test('the store reads once on start and again on the schedules event', async () => {
  const bus = new EventBus();
  const { api, calls } = fakeApi([empty([]), empty([sched()])]);
  const store = new ScheduleStore({ api, bus });
  let seen = 0;
  store.subscribe(() => seen++);
  store.start();
  store.start();
  await flush();
  assert.equal(calls.filter((c) => c[0] === 'schedule_list').length, 1, 'start is idempotent');
  assert.deepEqual(store.list?.schedules, []);
  bus.dispatch({ kind: 'schedules' });
  await flush();
  assert.equal(store.list?.schedules.length, 1);
  assert.deepEqual(calls[0], ['schedule_list', { includeInactive: true }]);
  assert.ok(seen >= 2);
  store.stop();
  bus.dispatch({ kind: 'schedules' });
  await flush();
  assert.equal(calls.filter((c) => c[0] === 'schedule_list').length, 2, 'stopped: no more reads');
});

test('a change goes to the host and then re-reads; a failure is kept as the error', async () => {
  const bus = new EventBus();
  const { api, calls } = fakeApi([empty([sched()])]);
  const store = new ScheduleStore({ api, bus });
  await store.update({ scheduleId: 's1', revision: 1, paused: true });
  await store.cancel({ id: 's1', revision: 2 });
  assert.deepEqual(
    calls.map((c) => c[0]),
    ['schedule_update', 'schedule_list', 'reminder_list', 'schedule_cancel', 'schedule_list', 'reminder_list'],
  );
  assert.deepEqual(calls[3], ['schedule_cancel', { scheduleId: 's1', revision: 2 }]);
  const failing = new ScheduleStore({
    api: (async () => {
      throw new Error('host is down');
    }) as Api,
    bus: new EventBus(),
  });
  await failing.refresh();
  assert.equal(failing.error, 'host is down');
  assert.equal(failing.list, null);
});

test('a slow older read cannot overwrite a newer one', async () => {
  let n = 0;
  const api = (async () => {
    const mine = n++;
    if (mine === 0) await new Promise((r) => setTimeout(r, 30));
    return empty(mine === 0 ? [] : [sched({ id: 'newer' })]);
  }) as Api;
  const store = new ScheduleStore({ api, bus: new EventBus() });
  await Promise.all([store.refresh(), store.refresh()]);
  assert.equal(store.list?.schedules[0]?.id, 'newer');
});

test('destinations, reminder notices and the new-chat pace read in plain words', () => {
  const def = (over: object) => ({ chatTitle: 'Work', definition: { kind: 'prompt', destination: 'chat', chatId: 'c', message: 'm', ...over } }) as Parameters<typeof destinationText>[0];
  assert.equal(destinationText(def({})), 'Work');
  assert.equal(destinationText(def({ destination: 'newChat', chatId: '' })), 'New chat in Work');
  assert.equal(destinationText(def({ kind: 'reminder' })), 'Reminder, opens Work');
  assert.equal(destinationText(def({ kind: 'reminder', chatId: '' })), 'Reminder');
  assert.equal(destinationText(def({ kind: 'script' })), 'Program, can write to Work');
  assert.equal(destinationText(def({ kind: 'script', destination: 'newChat', chatId: '' })), 'Program, can start a chat in Work');
  assert.equal(destinationText(def({ kind: 'script', message: ' ' })), 'Program');
  assert.equal(reminderText({ title: 'Stand up', message: 'Join the call\nsecond line' }), 'Reminder: Stand up - Join the call');
  assert.equal(reminderText({ title: 'Stand up', message: 'Stand up' }), 'Reminder: Stand up');
  assert.match(newChatPaceProblem({ kind: 'interval', seconds: 3599 }) ?? '', /once an hour/);
  assert.equal(newChatPaceProblem({ kind: 'interval', seconds: 3600 }), null);
  assert.equal(newChatPaceProblem({ kind: 'weekly', hour: 9, minute: 0, days: [0] }), null);
});

test('the store announces only reminders that arrive after the first read, and dismisses through the host', async () => {
  const rem = (id: string): Reminder => ({ id, scheduleId: 's1', title: 'T', message: 'M', chatId: null, chatTitle: '', createdAt: NOW });
  assert.deepEqual(freshReminders(null, [rem('a')]), []);
  assert.deepEqual(freshReminders(new Set(['a']), [rem('a'), rem('b')]).map((r) => r.id), ['b']);
  const answers = [[rem('a')], [rem('a'), rem('b')], [rem('b')]];
  let n = 0;
  const calls: [string, unknown][] = [];
  const api = (async (op: string, args?: unknown) => {
    calls.push([op, args]);
    if (op === 'schedule_list') return empty([]);
    if (op === 'reminder_list') return { reminders: answers[Math.min(n++, answers.length - 1)] };
    return { dismissed: 1 };
  }) as Api;
  const store = new ScheduleStore({ api, bus: new EventBus() });
  const heard: string[] = [];
  store.onReminder((r) => heard.push(r.id));
  await store.refresh();
  assert.deepEqual(heard, [], 'the first read announces nothing');
  assert.equal(store.reminders.length, 1);
  await store.refresh();
  assert.deepEqual(heard, ['b']);
  await store.dismiss('a');
  assert.deepEqual(calls.find((c) => c[0] === 'reminder_dismiss'), ['reminder_dismiss', { reminderId: 'a' }]);
  assert.deepEqual(heard, ['b'], 'a reminder is announced once');
  assert.deepEqual(store.reminders.map((r) => r.id), ['b']);
});

test('the ways a schedule ends read in words, and the editor fields are checked', () => {
  assert.equal(endSummary({}, 0), '');
  assert.equal(endSummary({ maxRuns: 1 }, 0), 'Up to 1 run (0 so far)');
  assert.equal(endSummary({ maxRuns: 5, endScript: 'node check.js' }, 2), 'Up to 5 runs (2 so far) · Ends when its check program succeeds');
  assert.match(endSummary({ endAt: NOW, endWords: 'tests pass' }, 0), /^Ends .+ · Ends when the chat decides: tests pass$/);

  const none = endToDraft(null);
  assert.deepEqual(draftToEnd(none, NOW, 'prompt', null), { ok: true, value: { endAt: null, maxRuns: null, endScript: null, endWords: null } });
  const fields = { endAt: '2026-10-20T09:00', maxRuns: ' 3 ', endScript: ' node check.js ', endWords: ' done ' };
  const ok = draftToEnd(fields, NOW, 'prompt', null);
  assert.deepEqual(ok, { ok: true, value: { endAt: new Date(2026, 9, 20, 9, 0).getTime(), maxRuns: 3, endScript: 'node check.js', endWords: 'done' } });
  const err = (over: Partial<typeof fields>, kind: 'prompt' | 'reminder' = 'prompt') => {
    const r = draftToEnd({ ...none, ...over }, NOW, kind, null);
    return r.ok ? null : r.error;
  };
  assert.match(err({ endAt: '2026-10-19T08:00' }) ?? '', /future/);
  assert.match(err({ maxRuns: '0' }) ?? '', /whole number/);
  assert.match(err({ maxRuns: '1.5' }) ?? '', /whole number/);
  assert.match(err({ endWords: 'when done' }, 'reminder') ?? '', /reminder/);
  // An end time already set and left alone may be in the past: the schedule is about to end.
  const before = { endAt: new Date(2026, 9, 19, 8, 0).getTime() };
  assert.equal(draftToEnd(endToDraft(before as never), NOW, 'prompt', before).ok, true);
  // The draft of a saved schedule gives its values back.
  assert.deepEqual(endToDraft({ endAt: before.endAt, maxRuns: 2, endScript: 'a.exe', endWords: 'w' }), { endAt: '2026-10-19T08:00', maxRuns: '2', endScript: 'a.exe', endWords: 'w' });
});

test('the store announces a schedule once when it finishes, and Undo reopens it through the host', async () => {
  const done = (reason: string | null) => sched({ state: reason ? 'completed' : 'active', endedReason: reason, nextRunAt: reason ? null : NOW });
  assert.deepEqual(freshEnded(null, [done('ran 2 times')]), [], 'the first read announces nothing');
  assert.deepEqual(freshEnded(new Map([['s1', null]]), [done('ran 2 times')]).map((x) => x.id), ['s1']);
  assert.deepEqual(freshEnded(new Map([['s1', 'ran 2 times']]), [done('ran 2 times')]), [], 'announced once');
  assert.equal(endedText(done('reached its end time')), 'Schedule "Check-in" finished: reached its end time');

  const lists = [empty([done(null)]), empty([done('ran 2 times')]), empty([done('ran 2 times')]), empty([done(null)])];
  let n = 0;
  const calls: [string, unknown][] = [];
  const api = (async (op: string, args?: unknown) => {
    calls.push([op, args]);
    if (op === 'schedule_list') return lists[Math.min(n++, lists.length - 1)];
    if (op === 'reminder_list') return { reminders: [] };
    return { schedule: sched(), note: 'Its limit of 2 runs was dropped.' };
  }) as Api;
  const store = new ScheduleStore({ api, bus: new EventBus() });
  const heard: string[] = [];
  store.onEnded((x) => heard.push(x.endedReason ?? ''));
  await store.refresh();
  assert.deepEqual(heard, []);
  await store.refresh();
  assert.deepEqual(heard, ['ran 2 times']);
  await store.refresh();
  assert.deepEqual(heard, ['ran 2 times'], 'a later read of the same ending says nothing');
  const out = await store.reopen({ id: 's1', revision: 4 });
  assert.equal(out.note, 'Its limit of 2 runs was dropped.');
  assert.deepEqual(calls.find((c) => c[0] === 'schedule_reopen'), ['schedule_reopen', { scheduleId: 's1', revision: 4 }]);
});
