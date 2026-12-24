import assert from 'node:assert/strict';
import { test } from 'node:test';
import { localModelsFakeOps } from '../../dev/fake-localmodels.ts';
import { localModelsOps } from './api.ts';
import { ceilingText, clampTo, draftProblem, gamesProblem, hide, hiddenText, newDraft, parseGames, parseNames, previewPick, show, rangeText, reachText, sameDrafts, savePayload, sourceEdit, sourceLabel, sourceOptions, SOURCES, toDraft, withSource, type ServerView } from './model.ts';

const view = (p: Partial<ServerView> = {}): ServerView => ({ id: 's1', name: 'Strata', kind: 'strata', baseUrl: 'http://127.0.0.1:8081', enabled: true, autoStart: true, hasKey: false, ...p });

test('server drafts: what is refused before asking the host, what changed, and what is saved', () => {
  // An address must be plain http to this machine; the host refuses the same on save.
  const ok = toDraft(view());
  assert.equal(draftProblem(ok), null);
  assert.deepEqual([ok.autoStart, ok.folder, ok.preset], [true, '', ''], 'start-on-use is on by default, folder and preset fall back to the standards');
  const problems: [Partial<typeof ok>, RegExp][] = [
    [{ name: ' ' }, /name/],
    [{ baseUrl: '' }, /address/],
    [{ baseUrl: 'not a url' }, /valid URL/],
    [{ baseUrl: 'https://127.0.0.1:8081' }, /plain http/],
    [{ baseUrl: 'http://192.168.1.20:8081' }, /on this machine/],
    [{ baseUrl: 'http://localhost.evil.com:8081' }, /on this machine/],
  ];
  for (const [patch, want] of problems) assert.match(draftProblem({ ...ok, ...patch }) ?? '', want, JSON.stringify(patch));
  for (const url of ['http://[::1]:8081', 'http://localhost:9000/', 'http://127.0.0.1']) assert.equal(draftProblem({ ...ok, baseUrl: url }), null, url);
  // A new server starts with no id and no address; changing any field makes the lists differ, the card key does not.
  const added = newDraft('ollama');
  assert.deepEqual([added.id, added.baseUrl, added.kind], ['', '', 'ollama']);
  assert.equal(sameDrafts([ok], [{ ...ok, key: 'other' }]), true);
  assert.equal(sameDrafts([ok], [{ ...ok, enabled: false }]), false);
  assert.equal(sameDrafts([ok], []), false);
  // The save replaces the list: trimmed, the model, folder and preset only for Strata and only when given.
  assert.deepEqual(savePayload([{ ...ok, name: ' Strata ', baseUrl: ' http://127.0.0.1:8081 ', model: ' qwen ', folder: ' D:/Strata ', preset: ' Fast ' }, { ...added, name: 'Ollama', baseUrl: 'http://localhost:9000', model: 'ignored', folder: 'ignored', preset: 'ignored', autoStart: false }]), [
    { id: 's1', name: 'Strata', kind: 'strata', baseUrl: 'http://127.0.0.1:8081', enabled: true, autoStart: true, model: 'qwen', folder: 'D:/Strata', preset: 'Fast' },
    { id: '', name: 'Ollama', kind: 'ollama', baseUrl: 'http://localhost:9000', enabled: true, autoStart: false },
  ]);
  // A llama.cpp server: its own fields round-trip and save only for it, trimmed; with no program it is a server Helm only talks to.
  const llama = toDraft(view({ id: 'llama', name: 'Llama', kind: 'llamacpp', program: 'C:/llama/llama-server.exe', modelFile: 'C:/models/example-30b-q4_k_m.gguf', args: '-ngl 999', needGb: 24 }));
  assert.deepEqual([llama.program, llama.modelFile, llama.draftFile, llama.args, llama.needGb], ['C:/llama/llama-server.exe', 'C:/models/example-30b-q4_k_m.gguf', '', '-ngl 999', 24]);
  assert.equal(draftProblem(llama), null);
  assert.equal(sameDrafts([llama], [{ ...llama, args: '-ngl 99' }]), false);
  assert.deepEqual(savePayload([{ ...llama, model: ' example ', args: ' -ngl 999 ', draftFile: ' ', folder: 'ignored' }]), [
    { id: 'llama', name: 'Llama', kind: 'llamacpp', baseUrl: 'http://127.0.0.1:8081', enabled: true, autoStart: true, model: 'example', program: 'C:/llama/llama-server.exe', modelFile: 'C:/models/example-30b-q4_k_m.gguf', args: '-ngl 999', needGb: 24 },
  ]);
  assert.deepEqual([newDraft('llamacpp').name, newDraft('llamacpp').program], ['llama.cpp', '']);
  assert.equal(draftProblem({ ...llama, program: '', modelFile: '' }), null, 'no program: only talked to');
  const llamaProblems: [Partial<typeof llama>, RegExp][] = [
    [{ program: 'C:/llama/start.cmd' }, /program/],
    [{ program: 'llama-server.exe' }, /program/],
    [{ modelFile: '' }, /model file too/],
    [{ modelFile: 'C:/models/a.bin' }, /model file must/],
    [{ draftFile: 'models/d.gguf' }, /draft model file/],
    [{ args: 'x'.repeat(1001) }, /1000/],
    [{ needGb: 0 }, /1 to 256/],
    // Options the host refuses are named on the card, before Save.
    [{ args: '-ngl 999 --port 9000' }, /can't hold --port/],
    [{ args: '--host=0.0.0.0' }, /can't hold --host/],
    [{ args: '-hf org/model' }, /can't hold -hf/],
    [{ args: 'LLAMA_ARG_MODEL=x.gguf -ngl 9' }, /can't hold LLAMA_ARG_MODEL/],
    [{ args: 'HF_TOKEN=abc' }, /can't hold HF_TOKEN/],
  ];
  // Settings Helm leaves to the server pass: a thinking budget set through the environment, the GPU layers.
  assert.equal(draftProblem({ ...llama, args: 'LLAMA_ARG_THINK_BUDGET=0 -ngl 999 -c 65536' }), null);
  for (const [patch, want] of llamaProblems) assert.match(draftProblem({ ...llama, ...patch }) ?? '', want, JSON.stringify(patch));
  // What a card says about the server, and numbers kept inside their range.
  assert.deepEqual(reachText(view()), { text: 'Not checked yet', tone: 'idle' });
  assert.deepEqual(reachText(view({ reachable: true })), { text: 'Answering', tone: 'ok' });
  assert.deepEqual(reachText(view({ reachable: false, note: 'Connection refused.' })), { text: 'Connection refused.', tone: 'bad' });
  const range = { min: 8192, max: 262144, default: 65536 };
  assert.deepEqual(['1', '1,000,000', '65 536', '100000.4', 'abc', ''].map((t) => clampTo(range, t)), [8192, 262144, 65536, 100000, null, null]);
  assert.equal(rangeText(range, ' tokens'), 'Between 8,192 tokens and 262,144 tokens (default 65,536 tokens)');
  assert.equal(ceilingText({ min: 1024, max: 2_000_000, default: 0 }), 'Between 1,024 and 2,000,000 tokens. Leave empty to use what the server says.', 'no "(default 0)" that reads as the limit');
});

test('the pane\'s flow against the dev host: opening asks no server, only Check servers and Test do; keys are write-only; saves are refused with a plain message', async () => {
  const fake = localModelsFakeOps();
  const events: unknown[] = [];
  const api = async <T,>(op: string, args: unknown = {}): Promise<T> => fake.handler(op, args as Record<string, unknown>, { emit: (e: unknown) => events.push(e) } as never) as T;
  const ops = localModelsOps(api);

  // Opening reads the state, however often: no server has answered and the catalogue holds no models.
  // Only "Check servers" (the refresh) fills them in.
  for (let i = 0; i < 3; i++) await ops.state();
  const first = await ops.state();
  assert.equal(first.servers.some((s) => s.reachable !== undefined), false);
  assert.deepEqual(fake.catalogue.local(), []);
  const { models } = await ops.refresh();
  assert.equal(models.length, fake.catalogue.local().length);
  const after = await ops.state();
  assert.deepEqual(after.servers.map((s) => [s.id, s.reachable]), [['strata', true], ['ollama', true], ['office', false], ['llama', false]]);
  assert.match(after.servers.find((s) => s.id === 'office')?.note ?? '', /Nothing answered/);
  assert.equal(models.find((m) => m.id === 'local/office/qwen3:30b-a3b')?.reachable, false);
  // A llama.cpp server Helm starts is not running until a chat needs it: its model is offered as startable, not as gone.
  assert.match(after.servers.find((s) => s.id === 'llama')?.note ?? '', /starts it when a chat needs it/);
  assert.deepEqual(['reachable', 'startable'].map((k) => models.find((m) => m.id === 'local/llama/example-30b-q4_k_m')?.[k as 'reachable' | 'startable']), [false, true]);
  // Its launch options may not set what Helm sets, nor download a model.
  await assert.rejects(ops.saveServers(after.servers.map((s) => (s.id === 'llama' ? { ...toDraft(s), args: '-ngl 99 -hf user/repo' } : toDraft(s)))), /can't hold -hf/);
  await assert.rejects(ops.saveServers(after.servers.map((s) => (s.id === 'llama' ? { ...toDraft(s), program: 'C:/llama/start.cmd' } : toDraft(s)))), /\.exe/);

  // A key goes in and only a flag comes out; forgetting clears it.
  const withKey = await ops.setKey('strata', 'fake-strata-key');
  assert.equal(withKey.servers.find((s) => s.id === 'strata')?.hasKey, true);
  assert.equal(JSON.stringify(withKey).includes('fake-strata-key'), false);
  assert.equal((await ops.forgetKey('strata')).servers.find((s) => s.id === 'strata')?.hasKey, false);

  // Saves replace the list; an address off this machine, a kind change and an out-of-range number are refused with a sentence.
  const drafts = after.servers.map(toDraft);
  await assert.rejects(ops.saveServers([{ ...drafts[0]!, baseUrl: 'http://example.com:8081' }]), /on this machine/);
  await assert.rejects(ops.saveServers([{ ...drafts[0]!, kind: 'ollama' }]), /cannot be changed/);
  await assert.rejects(ops.saveSettings({ ollamaContext: 5 }), /between 8192 and 262144/);
  const saved = await ops.saveServers([drafts[0]!, { ...newDraft('ollama'), name: 'Spare', baseUrl: 'http://localhost:9000' }]);
  assert.deepEqual(saved.servers.map((s) => s.name), ['Strata', 'Spare']);
  const tuned = await ops.saveSettings({ ollamaContext: 32768, keepAliveMinutes: 30, strataNeedGb: 20, tools: 'full', compareWith: 'opus' });
  assert.deepEqual([tuned.ollamaContext, tuned.keepAliveMinutes, tuned.strataNeedGb, tuned.tools, tuned.compareWith], [32768, 30, 20, 'full', 'opus']);
  // The per-model fit: sizes and suggestions save like names do, come back on the model rows,
  // a self-suggestion or an out-of-range size is refused whole, and 0 / empty text clears again.
  const fitted = await ops.saveSettings({
    comfort: { 'local/strata/qwen3.8-coder-iq3_s': 16000 },
    stepUp: { 'local/strata/qwen3.8-coder-iq3_s': 'local/strata/qwen3.8-flash-next-iq3_s' },
    ceilings: { 'local/strata/qwen3.8-coder-iq3_s': 1048576 },
  });
  const coder = (st: typeof fitted) => st.modelNames.find((m) => m.id === 'local/strata/qwen3.8-coder-iq3_s');
  assert.deepEqual([coder(fitted)?.comfortTokens, coder(fitted)?.stepUp, coder(fitted)?.ceilingTokens], [16000, 'local/strata/qwen3.8-flash-next-iq3_s', 1048576]);
  await assert.rejects(ops.saveSettings({ comfort: { 'local/strata/qwen3.8-coder-iq3_s': 99 } }), /works well up to must be between/);
  await assert.rejects(ops.saveSettings({ ceilings: { 'local/strata/qwen3.8-coder-iq3_s': 512 } }), /largest context/);
  await assert.rejects(ops.saveSettings({ stepUp: { 'local/strata/qwen3.8-coder-iq3_s': 'gpt-4o' } }), /local model id/);
  await assert.rejects(ops.saveSettings({ stepUp: { 'local/strata/qwen3.8-coder-iq3_s': 'local/strata/qwen3.8-coder-iq3_s' } }), /itself/);
  const fitOff = await ops.saveSettings({ comfort: { 'local/strata/qwen3.8-coder-iq3_s': 0 }, stepUp: { 'local/strata/qwen3.8-coder-iq3_s': '' }, ceilings: { 'local/strata/qwen3.8-coder-iq3_s': 0 } });
  assert.deepEqual([coder(fitOff)?.comfortTokens, coder(fitOff)?.stepUp, coder(fitOff)?.ceilingTokens], [undefined, undefined, undefined]);
  // A model's best-for line saves, shows in the picker's rows, and clears back to the shipped one
  // (none for a Qwen 3.8: the shipped coding line is only for Qwen 4 and newer).
  const lined = await ops.saveSettings({ bestFor: { 'local/strata/qwen3.8-coder-iq3_s': '  Best for review  ' } });
  assert.equal(coder(lined)?.bestFor, 'Best for review');
  assert.equal((await ops.refresh()).models.find((m) => m.id === 'local/strata/qwen3.8-coder-iq3_s')?.bestFor, 'Best for review');
  await assert.rejects(ops.saveSettings({ bestFor: { 'local/strata/qwen3.8-coder-iq3_s': 'x'.repeat(81) } }), /one line/);
  const unlined = await ops.saveSettings({ bestFor: { 'local/strata/qwen3.8-coder-iq3_s': '' } });
  assert.deepEqual([coder(unlined)?.bestFor, coder(unlined)?.defaultBestFor], [undefined, '']);
  assert.equal((await ops.test('strata')).ok, true);
  assert.equal(events.every((e) => (e as { kind: string }).kind === 'local_models'), true);
});

test('the game list: trimmed, blank lines and repeats dropped, too many or a path refused; the graphics-card settings save through the dev host', async () => {
  assert.deepEqual(parseGames(' game.exe \r\n\n\nOther.EXE\nGAME.exe\n  '), ['game.exe', 'Other.EXE']);
  assert.deepEqual(parseGames('somegame\nSomeGame.exe\nother'), ['somegame', 'other']);
  assert.deepEqual(parseGames(''), []);
  const many = Array.from({ length: 21 }, (_, i) => `game${i}.exe`);
  assert.equal(gamesProblem(many.slice(0, 20)), null);
  assert.match(gamesProblem(many) ?? '', /at most 20/);
  assert.match(gamesProblem(['C:\\Games\\x.exe']) ?? '', /not a path/);

  const fake = localModelsFakeOps();
  const api = async <T,>(op: string, args: unknown = {}): Promise<T> => fake.handler(op, args as Record<string, unknown>, { emit: () => undefined } as never) as T;
  const ops = localModelsOps(api);
  const start = await ops.state();
  assert.deepEqual([start.games, start.gameLiftMinutes, start.restartTask, start.pauseFile], [[], 5, undefined, undefined]);
  const saved = await ops.saveSettings({ games: ['game'], gameLiftMinutes: 10, restartTask: ' Model Restart ', pauseFile: 'C:/models/paused.flag' });
  assert.deepEqual([saved.games, saved.gameLiftMinutes, saved.restartTask, saved.pauseFile], [['game.exe'], 10, 'Model Restart', 'C:/models/paused.flag']);
  await assert.rejects(ops.saveSettings({ gameLiftMinutes: 61 }), /between 1 and 60/);
  await assert.rejects(ops.saveSettings({ pauseFile: 'paused.flag' }), /full path/);
  assert.equal((await ops.saveSettings({ restartTask: '', pauseFile: '' })).restartTask, undefined);
});

test('hiding and scripts: names come off and go on the list by any name the model has, and the dev host keeps what the page saves', async () => {
  assert.deepEqual(parseNames(' qwen3.5:4b \r\n\nQwen3.5:4B\nnomic-embed-text:latest\nnomic-embed-text'), ['qwen3.5:4b', 'nomic-embed-text:latest']);
  const m = { id: 'local/ollama/qwen3.5:4b', model: 'qwen3.5:4b', alias: 'Small', defaultName: 'Qwen 3.5 4B' };
  assert.deepEqual(hide(['a'], m), ['a', 'qwen3.5:4b']);
  assert.deepEqual(hide(['QWEN3.5:4B:latest'], m), ['QWEN3.5:4B:latest'], 'already there, in any case');
  assert.deepEqual(show(['a', 'Small', 'QWEN 3.5 4B', 'local/ollama/qwen3.5:4b', 'qwen3.5:4b:latest', 'b'], m), ['a', 'b'], 'every name that stands for the model goes');
  assert.equal(hiddenText({ hidden: false }), null);
  assert.match(hiddenText({ hidden: true, hiddenBy: 'cannot-chat' }) ?? '', /embeddings/);
  assert.match(hiddenText({ hidden: true, hiddenBy: 'list' }) ?? '', /your list/);

  const fake = localModelsFakeOps();
  const api = async <T,>(op: string, args: unknown = {}): Promise<T> => fake.handler(op, args as Record<string, unknown>, { emit: () => undefined } as never) as T;
  const ops = localModelsOps(api);
  await ops.refresh();
  const row = (st: Awaited<ReturnType<typeof ops.state>>, id: string) => st.modelNames.find((x) => x.id === id)!;
  const start = await ops.state();
  // The embedding model is hidden by itself; the small Qwen is shown, and no model has a script until one is set.
  assert.deepEqual([row(start, 'local/ollama/nomic-embed-text').hiddenBy, row(start, 'local/ollama/qwen3.5:4b').hidden], ['cannot-chat', false]);
  assert.equal(row(start, 'local/ollama/qwen3.5:4b').beforeScript, '');
  assert.equal(row(start, 'local/ollama/llama3.2:3b').beforeScript, '');
  assert.equal(fake.catalogue.local().find((x) => x.id === 'local/ollama/nomic-embed-text')?.hidden, true);
  // Hide saves the list; the catalogue rows follow; show takes the name off again.
  const hid = await ops.saveSettings({ hidden: hide(start.hidden, row(start, 'local/ollama/qwen3.5:4b')) });
  assert.deepEqual([hid.hidden, row(hid, 'local/ollama/qwen3.5:4b').hiddenBy], [['qwen3.5:4b'], 'list']);
  assert.equal(fake.catalogue.local().find((x) => x.id === 'local/ollama/qwen3.5:4b')?.hidden, true);
  const shown = await ops.saveSettings({ hidden: show(hid.hidden, row(hid, 'local/ollama/qwen3.5:4b')) });
  assert.deepEqual([shown.hidden, row(shown, 'local/ollama/qwen3.5:4b').hidden], [[], false]);
  // Scripts save per model; two empty ones clear it; a script over the limit is refused.
  const set = await ops.saveSettings({ scripts: { 'local/ollama/llama3.2:3b': { before: 'echo hi', after: '' } } });
  assert.deepEqual([row(set, 'local/ollama/llama3.2:3b').beforeScript, row(set, 'local/ollama/llama3.2:3b').afterScript], ['echo hi', '']);
  const cleared = await ops.saveSettings({ scripts: { 'local/ollama/llama3.2:3b': { before: '', after: '' }, 'local/ollama/qwen3.5:4b': { before: '', after: '' } } });
  assert.deepEqual([row(cleared, 'local/ollama/llama3.2:3b').beforeScript, row(cleared, 'local/ollama/qwen3.5:4b').beforeScript], ['', '']);
  await assert.rejects(ops.saveSettings({ scripts: { 'local/ollama/llama3.2:3b': { before: 'x'.repeat(4001), after: '' } } }), /up to 4000/);
  // A source's list: added at the end up to the cap, moved a place at a time, taken off, its
  // effort set and cleared; the add picker offers Claude's models and the local ones that can chat,
  // not those on it; an entry no list holds says so.
  const e = (model: string, effort: string | null = null) => ({ model, effort });
  const list = [e('opus'), e('local/a/2'), e('local/a/3')];
  for (const [edit, want] of [
    [{ add: 'local/a/4' }, [...list, e('local/a/4')]],
    [{ add: 'local/a/2' }, list],
    [{ up: 'local/a/2' }, [e('local/a/2'), e('opus'), e('local/a/3')]],
    [{ up: 'opus' }, list],
    [{ down: 'local/a/3' }, list],
    [{ down: 'opus' }, [e('local/a/2'), e('opus'), e('local/a/3')]],
    [{ remove: 'local/a/2' }, [e('opus'), e('local/a/3')]],
    [{ effort: 'local/a/3', to: 'xhigh' }, [e('opus'), e('local/a/2'), e('local/a/3', 'xhigh')]],
    [{ effort: 'gone', to: 'high' }, list],
  ] as const) assert.deepEqual(sourceEdit(list, edit, 4), want, JSON.stringify(edit));
  assert.equal(sourceEdit([...list, e('local/a/4')], { add: 'local/a/5' }, 4).length, 4, 'never past the cap');
  assert.deepEqual(sourceEdit([e('opus', 'max')], { effort: 'opus', to: null }, 4), [e('opus')], 'cleared back to the default effort');
  // A save always carries all five sources: one changed, the other four as they were.
  const all = { app: [e('opus')], telegram: [e('local/a/2')], speakers: [], voice: [], schedules: [e('haiku', 'low')] };
  assert.deepEqual(withSource(all, 'voice', [e('sonnet')]), { ...all, voice: [e('sonnet')] });
  assert.deepEqual(withSource(undefined, 'app', [e('opus')]), { app: [e('opus')], telegram: [], speakers: [], voice: [], schedules: [] });
  assert.deepEqual(SOURCES.map((x) => x.key), ['app', 'telegram', 'speakers', 'voice', 'schedules']);
  const named = await ops.state();
  const claude = [{ id: 'opus', name: 'Opus 5.5' }, { id: 'haiku', name: 'Haiku 5' }];
  const offered = sourceOptions(claude, named.modelNames, [e('opus'), e('local/ollama/llama3.2:3b')]);
  assert.deepEqual(offered.map((o) => o.value).filter((v) => !v.startsWith('local/')), ['haiku'], 'Claude models are offered, without those on the list');
  assert.equal(offered.some((o) => o.value === 'local/ollama/llama3.2:3b'), false, 'already on the list');
  assert.equal(offered.some((o) => o.value === 'local/ollama/nomic-embed-text'), false, 'cannot chat');
  assert.deepEqual(offered.find((o) => o.value === 'local/ollama/qwen3.5:4b'), { value: 'local/ollama/qwen3.5:4b', title: 'Qwen 3.5 4B', subtitle: 'Ollama', group: 'Local' });
  assert.deepEqual(sourceLabel('local/ollama/llama3.2:3b', claude, named.modelNames), { title: 'Llama 3.2 3B', description: 'Ollama' });
  assert.deepEqual(sourceLabel('opus', claude, named.modelNames), { title: 'Opus 5.5', description: 'Claude' });
  assert.match(sourceLabel('local/gone/x', claude, named.modelNames).description, /Check servers/);
  // What a new chat's chip shows before the host picks: the first entry loaded, else the first that can run.
  const info = (id: string, p: { loaded?: boolean; reachable?: boolean; startable?: boolean }) => ({ id, name: id, model: id, server: 'S', kind: 'strata' as const, reachable: p.reachable ?? true, startable: p.startable ?? false, hidden: false, bestFor: '', ...(p.loaded ? { loaded: true } : {}) });
  const local = [info('local/s/a', {}), info('local/s/b', { loaded: true }), info('local/s/down', { reachable: false }), info('local/s/later', { reachable: false, startable: true })];
  for (const [entries, want] of [
    [[e('local/s/a'), e('local/s/b', 'xhigh')], e('local/s/b', 'xhigh')],
    [[e('opus'), e('local/s/b')], e('local/s/b')],
    [[e('local/s/down'), e('local/s/later')], e('local/s/later')],
    [[e('local/s/down'), e('opus', 'max')], e('opus', 'max')],
    [[e('local/s/down')], null],
    [[], null],
  ] as const) assert.deepEqual(previewPick(entries, local), want, JSON.stringify(entries));
  assert.deepEqual(previewPick([e('local/s/down')], []), e('local/s/down'), 'servers not asked yet: the first entry');
  // The dev host keeps what the page saves, refuses what the real host refuses, and empties a source a save leaves out.
  assert.deepEqual([named.sourceModels, named.sourceMax], [{ app: [], telegram: [], speakers: [], voice: [], schedules: [] }, 4]);
  const saved = await ops.saveSettings({ sourceModels: withSource(named.sourceModels, 'app', [e('local/llama/example-30b-q4_k_m', 'xhigh'), e('opus'), e('opus')]) });
  assert.deepEqual(saved.sourceModels.app, [e('local/llama/example-30b-q4_k_m', 'xhigh'), e('opus')]);
  const partial = await ops.saveSettings({ sourceModels: { telegram: [e('haiku')] } as never });
  assert.deepEqual([partial.sourceModels.app, partial.sourceModels.telegram], [[], [e('haiku')]]);
  for (const [bad, want] of [
    [{ app: [e('local/nowhere/x')] }, /no local model server/],
    [{ app: [e('local/strata')] }, /Claude model id or a local model id/],
    [{ app: [e('opus', 'ultra')] }, /must be low, medium/],
    [{ voice: [e('local/a/1'), e('local/a/2'), e('local/a/3'), e('local/a/4'), e('local/a/5')] }, /At most 4/],
  ] as const) await assert.rejects(ops.saveSettings({ sourceModels: { ...withSource(undefined, 'app', []), ...bad } as never }), want, JSON.stringify(bad));
  // A server switched off lists no models and shows up once, by name, in the catalogue's off list.
  const st = await ops.state();
  const off = await ops.saveServers(st.servers.map((s) => ({ ...toDraft(s), enabled: s.id !== 'ollama' })));
  assert.equal(off.modelNames.some((x) => x.id.startsWith('local/ollama/')), false);
  assert.deepEqual(fake.catalogue.off(), [{ id: 'ollama', name: 'Ollama' }]);
});
