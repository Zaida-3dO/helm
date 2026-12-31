// The Health rows: what each surface says about itself, and the honesty rules — a server nobody
// has asked is never "up", a hub that is not set up is never green, a channel says what this PC
// does and never that the far end is alive. One test per group, each walking its table.

import { test } from 'node:test';
import assert from 'node:assert/strict';
import type { HubConnection, SpeakerSettings, TelegramSettings, VoiceSettings } from '../api/hub.ts';
import type { McpServer, ServerStatus } from '../api/generated/mcp/index.ts';
import type { ServerView } from '../api/generated/localmodels/index.ts';
import type { Run, Schedule } from '../api/generated/schedules/index.ts';
import { hubRows, modelRows, scheduleRows, toolRows, type HealthRow, type Look } from './health.ts';

const ok = <T,>(value: T): Look<T> => ({ value });
const fail = <T,>(why = 'the host said no'): Look<T> => ({ why });
const row = (rows: HealthRow[], id: string): HealthRow => {
  const r = rows.find((x) => x.id === id);
  assert.ok(r, `no row with id ${id}`);
  return r;
};

const NOW = 1_800_000_000_000;

const conn = (over: Partial<HubConnection> = {}): HubConnection => ({
  hasAddress: true,
  hasFallback: false,
  hasToken: true,
  state: 'online',
  personName: 'Ann',
  machineName: 'Desk',
  ...over,
});
const telegram = (over: Partial<TelegramSettings> = {}): TelegramSettings => ({
  chat: null,
  maxAgeHours: 24,
  maxTokens: 0,
  awayAlerts: false,
  approvals: false,
  remoteAnswers: false,
  gate: false,
  askedOnly: false,
  boardId: '',
  digest: false,
  digestAt: '',
  quiet: false,
  quietFrom: '',
  quietUntil: '',
  model: null,
  effort: null,
  takeTelegram: true,
  homeProfile: true,
  ...over,
});
const voice = (over: Partial<VoiceSettings> = {}): VoiceSettings => ({
  chat: null,
  model: '',
  effort: '',
  idleMinutes: 10,
  maxAgeHours: 24,
  maxTokens: 0,
  watch: 'off',
  takeVoice: true,
  quickModel: '',
  quickEffort: '',
  quickRollAt: 0,
  deepRollAt: 0,
  ...over,
});
const speaker = (over: Partial<SpeakerSettings> = {}): SpeakerSettings => ({
  talks: [],
  model: '',
  effort: '',
  takeSpeaker: true,
  previousHours: 1,
  lean: false,
  leanPrompt: '',
  leanPromptDefault: '',
  leanTools: [],
  leanToolsDefault: [],
  leanToolsCustom: false,
  boardId: '',
  quickModel: '',
  quickEffort: '',
  quickRollAt: 0,
  deepRollAt: 0,
  kept: [],
  ...over,
});
const hub = (connection: Look<HubConnection> = ok(conn()), t = ok(telegram()), v = ok(voice()), s = ok(speaker())) =>
  hubRows(connection, t, v, s);

test('the hub line carries the colours; the channels say what this PC does', () => {
  for (const [state, meta, tone] of [
    ['off', 'Not connected', 'plain'],
    ['online', 'Connected', 'ok'],
    ['offline', 'Can’t reach the hub', 'danger'],
    ['connecting', 'Connecting…', 'plain'],
  ] as const) {
    const line = row(hub(ok(conn({ state }))), 'hub-line');
    assert.equal(line.meta, meta, state);
    assert.equal(line.tone, tone, state);
  }
  // A hub that is not set up is neither green nor red: it says what to do.
  const off = row(hub(ok(conn({ state: 'off' }))), 'hub-line');
  assert.match(off.sub ?? '', /Set up the hub line/);
  assert.equal(off.pane, 'hub');
  // Offline says why the last attempt failed, in the hub's own words.
  assert.equal(row(hub(ok(conn({ state: 'offline', lineRefusal: 'Timed out.' }))), 'hub-line').sub, 'Timed out.');
  // The channels never claim the far end is alive: the switch, and the line when it matters.
  const waiting = hub(ok(conn({ state: 'offline' })));
  assert.equal(row(waiting, 'telegram').meta, 'On');
  assert.match(row(waiting, 'telegram').sub ?? '', /hub line is not up/);
  assert.equal(row(hub(ok(conn()), ok(telegram({ takeTelegram: null }))), 'telegram').meta, 'By default');
  const tOff = row(hub(ok(conn()), ok(telegram({ takeTelegram: false }))), 'telegram');
  assert.equal(tOff.off, true);
  assert.equal(tOff.meta, 'Off here');
  const all = (v: Look<VoiceSettings> = ok(voice()), s: Look<SpeakerSettings> = ok(speaker())) =>
    hub(ok(conn()), ok(telegram()), v, s);
  assert.equal(row(all(ok(voice({ takeVoice: false }))), 'voice').meta, 'Off here');
  const talking = row(all(ok(voice({ chat: { id: 'c', title: 'Phone', startedAt: NOW, tokensUsed: 3 } }))), 'voice');
  assert.equal(talking.sub?.includes('Phone'), true);
  const roomy = row(all(ok(voice()), ok(speaker({ talks: [{ session: 's', chatId: 'c', title: 'T', startedAt: NOW, room: 'Kitchen' }] }))), 'speaker');
  assert.equal(roomy.sub?.includes('Kitchen'), true);
  // A source that could not be had says so in its own row; the others still read.
  const failed = hub(fail());
  assert.equal(row(failed, 'hub-line').meta, 'Could not look');
  assert.equal(row(failed, 'hub-line').tone, 'warn');
  assert.equal(row(failed, 'speaker').meta, 'On');
});

test('a model server is never "up" before Helm has asked it', () => {
  const server = (over: Partial<ServerView> = {}): ServerView => ({
    id: 's1',
    name: 'Strata',
    kind: 'strata',
    baseUrl: 'http://127.0.0.1:8000',
    enabled: true,
    autoStart: true,
    hasKey: false,
    ...over,
  });
  const up = row(modelRows(ok([server({ reachable: true })])), 'model-s1');
  assert.equal(up.meta, 'Up');
  assert.equal(up.tone, 'ok');
  const silent = row(modelRows(ok([server({ reachable: false, note: 'It was starting.' })])), 'model-s1');
  assert.equal(silent.meta, 'Did not answer');
  assert.equal(silent.tone, 'warn');
  assert.equal(silent.sub, 'It was starting.');
  const unchecked = row(modelRows(ok([server()])), 'model-s1');
  assert.equal(unchecked.meta, 'Not checked yet');
  assert.equal(unchecked.tone, 'plain');
  assert.doesNotMatch(unchecked.meta + (unchecked.sub ?? ''), /\bUp\b/);
  const off = row(modelRows(ok([server({ enabled: false })])), 'model-s1');
  assert.equal(off.off, true);
  assert.equal(off.meta, 'Off');
  assert.equal(row(modelRows(ok([])), 'models-none').meta, 'None set up');
  assert.equal(row(modelRows(fail()), 'models').meta, 'Could not look');
});

test("the tool servers read the MCP pane's own readiness words", () => {
  const server = (over: Partial<McpServer> = {}): McpServer => ({
    id: 'github',
    name: 'GitHub',
    enabled: true,
    transport: { type: 'stdio', command: 'gh' },
    allowPrivateHttp: false,
    ...over,
  });
  const status = (state: ServerStatus['state'], over: Partial<ServerStatus> = {}): ServerStatus => ({
    serverId: 'github',
    state,
    at: NOW,
    ...over,
  });
  const idle = row(toolRows(ok([server()]), ok([]), ok([])), 'tool-github');
  assert.equal(idle.meta, 'Ready');
  assert.equal(idle.tone, 'ok');
  assert.equal(idle.sub, 'Ready: connects when a chat first uses it.');
  const failed = row(toolRows(ok([server()]), ok([status('failed', { error: 'It dropped.' })]), ok([])), 'tool-github');
  assert.equal(failed.meta, 'Needs you');
  assert.equal(failed.tone, 'warn');
  assert.equal(failed.sub, 'It dropped.');
  const signin = row(toolRows(ok([server()]), ok([status('signin_required')]), ok([])), 'tool-github');
  assert.equal(signin.sub, 'Needs you to sign in.');
  const off = row(toolRows(ok([server({ enabled: false })]), ok([]), ok([])), 'tool-github');
  assert.equal(off.off, true);
  assert.equal(off.meta, 'Off');
  // No Google server: mail says it is not set up, and where it gets set up.
  const google = row(toolRows(ok([server()]), ok([]), ok([])), 'google');
  assert.equal(google.meta, 'Not set up');
  assert.equal(google.pane, 'mcp');
  assert.equal(row(toolRows(fail(), ok([]), ok([])), 'tools').meta, 'Could not look');
});

test('schedule rows put the failures and the approvals first, then the summary', () => {
  const schedule = (over: Partial<Schedule> = {}): Schedule => ({
    id: 's1',
    definition: {
      title: 'Check-in',
      message: 'hi',
      timing: { kind: 'interval', seconds: 1800 },
      kind: 'prompt',
      destination: 'chat',
      chatId: 'c1',
    },
    state: 'active',
    nextRunAt: NOW + 3_600_000,
    revision: 1,
    createdAt: NOW,
    chatTitle: 'Chat',
    endedReason: null,
    runCount: 2,
    ...over,
  });
  const run = (over: Partial<Run> & Pick<Run, 'scheduleId' | 'status'>): Run => ({
    scheduledAt: NOW,
    startedAt: NOW,
    chatId: 'c1',
    error: null,
    ...over,
  });
  const nightly = schedule({
    id: 's2',
    definition: {
      title: 'Nightly',
      message: '',
      timing: { kind: 'interval', seconds: 3600 },
      kind: 'script',
      destination: 'newChat',
      chatId: '',
    },
    nextRunAt: null,
  });
  // Runs of one schedule, newest first.
  const history = (scheduleId: string, ...statuses: Run['status'][]) =>
    statuses.map((status, i) => run({ scheduleId, status, scheduledAt: NOW - (i + 1) * 60_000, startedAt: NOW - (i + 1) * 60_000 }));
  // [seconds between runs, statuses newest first, what the row says or nothing]
  const judged: [number, Run['status'][], string | undefined][] = [
    [86_400, ['failed', 'done'], 'Failed'],
    [86_400, ['done', 'failed'], undefined],
    [86_400, ['nothingToDo', 'blocked'], undefined],
    [86_400, ['retrying', 'started', 'uncertain', 'done'], 'Unknown'],
    [21_600, ['failed', 'failed', 'done'], undefined],
    [21_600, ['failed', 'failed'], undefined],
    [1800, ['blocked', 'started', 'failed', 'failed', 'done'], 'Chat unavailable'],
    [21_601, ['failed', 'done'], 'Failed'],
  ];
  for (const [seconds, statuses, want] of judged) {
    const s = schedule({ definition: { ...schedule().definition, timing: { kind: 'interval', seconds } } });
    const got = scheduleRows(ok([s]), ok(history('s1', ...statuses)), NOW).filter((r) => r.id.startsWith('sched-run-'));
    assert.deepEqual(got.map((r) => r.meta), want ? [want] : [], `${seconds} ${statuses.join()}`);
  }
  const daily = schedule({ id: 's3', definition: { ...schedule().definition, title: 'Daily', timing: { kind: 'weekly', hour: 9, minute: 0, days: [0] } } });
  const runs = [
    run({ scheduleId: 's1', status: 'failed', error: 'The program dropped.', startedAt: NOW - 60_000, scheduledAt: NOW - 60_000 }),
    ...history('s1', 'failed', 'failed').map((r) => ({ ...r, scheduledAt: r.scheduledAt - 600_000 })),
    run({ scheduleId: 's3', status: 'blocked', startedAt: NOW - 180_000 }),
    run({ scheduleId: 's2', status: 'done', startedAt: NOW - 120_000 }),
  ];
  const rows = scheduleRows(ok([schedule(), nightly, daily]), ok(runs), NOW);
  assert.equal(rows[0]?.tone, 'danger');
  assert.equal(rows[0]?.meta, 'Failed');
  assert.equal(rows[0]?.title, 'Check-in');
  assert.equal(rows[0]?.sub?.includes('The program dropped.'), true);
  assert.equal(rows[1]?.meta, 'Chat unavailable');
  assert.equal(rows[1]?.tone, 'warn');
  assert.equal(rows[2]?.id.startsWith('sched-approval-'), true, 'a program without one waits on the person');
  assert.equal(rows[2]?.tone, 'warn');
  assert.equal(rows[2]?.approve?.id, 's2', 'the row leads to the approval');
  assert.equal(rows[3]?.meta, '3 on');
  assert.match(rows[3]?.sub ?? '', /Next: Check-in in 1h/);
  // Runs that could not be read are said, not hidden.
  const unread = scheduleRows(ok([schedule()]), fail(), NOW);
  assert.match(unread.at(-1)?.sub ?? '', /could not be read/);
  assert.equal(row(scheduleRows(fail(), ok([]), NOW), 'schedules').meta, 'Could not look');
  // None on: says where to turn one on.
  const none = scheduleRows(ok([schedule({ state: 'paused' })]), ok([]), NOW);
  assert.equal(none.at(-1)?.meta, 'None on');
});