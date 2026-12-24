import assert from 'node:assert/strict';
import { test } from 'node:test';
import { gpuFakeOps } from '../dev/fake-gpu.ts';
import { gpuOps, type LockView } from './api.ts';
import { clockTime, comeBackSentence, lockSentence, padlock, unloadConfirmLines } from './model.ts';

const lock = (p: Partial<LockView> = {}): LockView => ({ state: 'on', working: false, loading: false, report: [], anyLocal: true, liftMinutes: 5, ...p });

test('the padlock: when it shows, what it says and whether it can turn models back on', () => {
  const at = (h: number, m: number) => new Date(2026, 10, 13, h, m).getTime();
  const now = at(21, 30);
  const hold = { holdReason: 'Benchmark running', holdUntil: at(22, 15) };
  const off = ['Local models are unloaded since 21:04.', 'They stay off until you turn them back on.'];
  for (const [name, view, want] of [
    ['not read yet', null, null],
    ['the card is free', lock(), null],
    ['models coming back on', lock({ working: true }), null],
    ['unloaded by the user', lock({ state: 'manual', since: at(21, 4) }), { lines: off, canTurnOn: true }],
    ['held by a game', lock({ state: 'game', game: 'game.exe', since: at(21, 4) }), { lines: ['Local models are unloaded while game.exe runs.', 'They come back 5 minutes after it closes, or turn them back on here.'], canTurnOn: true }],
    ['a chat is using the card', lock({ ...hold, holdBy: 'Compare two models' }), { lines: ['Benchmark running.', 'Held by “Compare two models” until 22:15.'], canTurnOn: false }],
    ['a note the user set', lock(hold), { lines: ['Benchmark running.', 'Held until 22:15.'], canTurnOn: false }],
    ['a note that has run out', lock({ ...hold, holdUntil: now }), null],
    ['unloaded, and a chat says why', lock({ ...hold, state: 'manual', since: at(21, 4) }), { lines: [...off, 'Benchmark running.', 'Held until 22:15.'], canTurnOn: true }],
  ] as const) assert.deepEqual(padlock(view, now), want, name);
  assert.equal(clockTime(new Date(2026, 0, 2, 7, 5).getTime()), '07:05');
  assert.equal(lockSentence(lock({ state: 'game' })), 'Local models are unloaded while a game runs');
  assert.equal(comeBackSentence({ state: 'game', liftMinutes: 5 }), 'They come back 5 minutes after it closes, or turn them back on here.');
  assert.match(comeBackSentence({ state: 'game', liftMinutes: 1 }), /1 minute after/);
  assert.match(comeBackSentence({ state: 'manual', liftMinutes: 5 }), /until you turn them back on/);
  // The confirm names the restart task only when one is set.
  assert.deepEqual(unloadConfirmLines(), ['This stops all running local-model chats. Unload?', 'Strata and Ollama unload their models and nothing loads a model until you turn them back on.']);
  assert.equal(unloadConfirmLines('Model Restart')[1], 'Strata and Ollama unload their models, the restart task "Model Restart" is paused and nothing loads a model until you turn them back on.');
});

test('the dev host: unload answers at once and finishes later, a second unload is refused, turning back on clears it', async () => {
  const fake = gpuFakeOps({ anyLocal: () => true, liftMinutes: () => 5, restartTask: () => 'Model Restart' });
  const events: unknown[] = [];
  const api = async <T,>(op: string, args: unknown = {}): Promise<T> => fake.handler(op, args as Record<string, unknown>, { emit: (e: unknown) => events.push(e) } as never) as T;
  const ops = gpuOps(api);
  assert.equal((await ops.state()).state, 'on');
  const started = await ops.unload();
  assert.deepEqual([started.state, started.working, started.report], ['manual', true, []]);
  await assert.rejects(ops.unload(), /already unloaded/);
  await new Promise((r) => setTimeout(r, 1400));
  const done = await ops.state();
  assert.deepEqual([done.working, done.restartTask], [false, 'Model Restart']);
  assert.equal(done.report.some((l) => l.includes('Model Restart')), true);
  assert.equal((await ops.reload()).state, 'on');
  assert.equal(events.every((e) => (e as { kind: string }).kind === 'local_lock'), true);
});
