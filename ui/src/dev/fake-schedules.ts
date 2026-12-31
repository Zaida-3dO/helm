// The dev fake host's schedules (the Schedules view and its form in a plain browser): one of each
// kind and state, with run histories. Nothing ever comes due. Dev builds only.

import { ApiError } from '../api/client.ts';
import type { ChatRecord } from '../api/generated/ChatRecord.ts';
import type { ProjectNode } from '../api/projects.ts';
import type { CreateArgs, Definition, Reminder, Run, Schedule, ScheduleList, Template, UpdateArgs } from '../schedules/api.ts';
import type { FakeOpContext, FakeOpHandler } from './fakeHost.ts';

const MIN = 60_000;
const HOUR = 60 * MIN;
const DAY = 24 * HOUR;

const TEMPLATES: Template[] = [
  { id: 'check-in', title: '30-minute check-in', summary: 'Every 30 minutes the agent says what it finished, what it is doing and what blocks it.', message: 'Check-in. What is finished, what are you doing now, and what blocks you?', timing: { kind: 'interval', seconds: 1800 } },
  { id: 'noon-digest', title: 'Noon digest', summary: 'Every day at 12:00 local time the agent summarises the day so far.', message: 'Write a short digest of the day so far.', timing: { kind: 'weekly', hour: 12, minute: 0, days: [0, 1, 2, 3, 4, 5, 6] } },
];

/** `projectsOf` reads the projects fake, whose folders the new-chat schedules start in. */
export function schedulesFakeOps(projectsOf: (ctx: FakeOpContext) => ProjectNode[]): { prefixes: string[]; handler: FakeOpHandler } {
  let schedules: Schedule[] | null = null;
  let reminders: Reminder[] = [];
  const runs = new Map<string, Run[]>();

  const seed = (ctx: FakeOpContext): Schedule[] => {
    const now = Date.now();
    const chatId = (ctx.call('chat_list') as ChatRecord[])[0]?.id ?? '';
    const projectId = projectsOf(ctx).find((p) => p.kind === 'folder')?.id;
    const make = (id: string, d: Partial<Definition> & Pick<Definition, 'title' | 'timing'>, over: Partial<Schedule> = {}): Schedule => ({
      id,
      definition: { message: '', kind: 'prompt', destination: 'chat', chatId, ...d },
      state: 'active',
      nextRunAt: now + 3 * HOUR,
      revision: 1,
      createdAt: now - 9 * DAY,
      chatTitle: '',
      endedReason: null,
      runCount: 0,
      ...over,
    });
    const ran = (id: string, every: number, history: Partial<Run>[]) =>
      runs.set(id, history.map((r, i) => ({ scheduleId: id, scheduledAt: now - (i + 1) * every, startedAt: now - (i + 1) * every, status: 'started', chatId, error: null, ...r })));
    ran('mail', 10 * MIN, [
      { status: 'checking' },
      { status: 'nothingToDo' },
      {},
      { error: 'The program ended with code 1. It last printed: ConnectionError: the mail server did not answer' },
    ]);
    ran('backup', DAY, [{ status: 'failed', error: 'The program did not finish within 10 minutes.' }, { status: 'nothingToDo' }]);
    ran('report', 30 * DAY, [{}, { status: 'uncertain', error: 'Helm closed during the send; not replayed.' }]);
    reminders = [{ id: 'r1', scheduleId: 'backup', title: '"Copy the photos" did not work', message: 'The program did not finish within 10 minutes.', chatId: null, chatTitle: '', createdAt: now - 2 * HOUR }];
    const fresh = { destination: 'newChat', chatId: '', projectId } as const;
    return [
      make('mail', { title: 'Answer new mail', message: 'Draft a reply to each new message.', description: 'Drafts a reply to each new message, so the inbox stops piling up.', kind: 'script', script: 'python new-mail.py', ...fresh, models: [{ model: 'opus', effort: 'high' }, { model: 'local/ollama/llama3.2:3b' }], timing: { kind: 'interval', seconds: 600 } }, { nextRunAt: now + 7 * MIN, runCount: 12 }),
      make('report', { title: 'Monthly report', message: 'Write the report for last month.', description: 'Writes the report for last month without anyone having to ask for it again.', ...fresh, timing: { kind: 'monthly', hour: 9, minute: 0, days: [1, 15] }, maxRuns: 12 }, { runCount: 4, nextRunAt: now + 20 * DAY }),
      make('backup', { title: 'Copy the photos', kind: 'script', chatId: '', script: 'C:/tools/copy-photos.exe --new', timing: { kind: 'weekly', hour: 22, minute: 30, days: [0, 1, 2, 3, 4, 5, 6] } }, { nextRunAt: now + 3 * DAY }),
      make('price', { title: 'Watch the price', message: 'Tell me what changed.', description: 'Tells me when the price I am watching changes.', kind: 'script', timing: { kind: 'interval', seconds: 3600 } }, { nextRunAt: now - HOUR }),
      make('water', { title: 'Water the plants', message: 'The ones upstairs too.', kind: 'reminder', chatId: '', timing: { kind: 'weekly', hour: 18, minute: 0, days: [2, 5] } }, { state: 'paused' }),
      make('tests', { title: 'Is the build green?', message: 'Look at the build and fix what broke.', timing: { kind: 'interval', seconds: 1800 }, endWords: 'every check passes' }, { state: 'completed', nextRunAt: null, endedReason: 'ended by the agent: every check passes', runCount: 6 }),
    ];
  };

  const handler: FakeOpHandler = (op, args, ctx) => {
    const all = (schedules ??= seed(ctx));
    const named = (s: Schedule): Schedule => {
      const { destination, projectId, chatId } = s.definition;
      const from = destination === 'newChat' ? projectsOf(ctx).find((p) => p.id === projectId)?.name : (ctx.call('chat_list') as ChatRecord[]).find((c) => c.id === chatId)?.title;
      return { ...s, chatTitle: from ?? '' };
    };
    const change = (id: unknown, patch: (s: Schedule) => Partial<Schedule>): Schedule => {
      const i = all.findIndex((s) => s.id === id);
      const s = all[i];
      if (!s) throw new ApiError('not_found', 'That schedule does not exist.');
      all[i] = { ...s, ...patch(s), revision: s.revision + 1 };
      ctx.emit({ kind: 'schedules' });
      return named(all[i]!);
    };
    switch (op) {
      case 'schedule_list':
        return { schedules: all.map(named), templates: TEMPLATES, now: Date.now() } satisfies ScheduleList;
      case 'schedule_runs':
        return { runs: runs.get(String(args.scheduleId)) ?? [] };
      case 'schedule_create': {
        const { requestId, ...d } = args as unknown as CreateArgs;
        const s: Schedule = { id: requestId, definition: { kind: 'prompt', destination: 'chat', chatId: '', ...d }, state: 'active', nextRunAt: Date.now() + HOUR, revision: 1, createdAt: Date.now(), chatTitle: '', endedReason: null, runCount: 0 };
        all.unshift(s);
        ctx.emit({ kind: 'schedules' });
        return named(s);
      }
      case 'schedule_update': {
        const { scheduleId, revision: _read, paused, ...d } = args as unknown as UpdateArgs;
        // As the host keeps it: a field sent as null is gone.
        const set = Object.fromEntries(Object.entries(d).map(([k, v]) => [k, v ?? undefined]));
        return change(scheduleId, (s) => ({ definition: { ...s.definition, ...set }, ...(paused === undefined ? {} : { state: paused ? 'paused' : 'active' }) }));
      }
      case 'schedule_cancel':
        return change(args.scheduleId, () => ({ state: 'cancelled', nextRunAt: null }));
      case 'schedule_reopen':
        return { schedule: change(args.scheduleId, () => ({ state: 'active', nextRunAt: Date.now() + HOUR, endedReason: null })), note: null };
      case 'reminder_list':
        return { reminders };
      case 'reminder_dismiss': {
        const before = reminders.length;
        reminders = args.reminderId ? reminders.filter((r) => r.id !== args.reminderId) : [];
        ctx.emit({ kind: 'schedules' });
        return { dismissed: before - reminders.length };
      }
      default:
        throw new ApiError('unknown_op', op);
    }
  };
  return { prefixes: ['schedule_', 'reminder_'], handler };
}
