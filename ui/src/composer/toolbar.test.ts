import assert from 'node:assert/strict';
import { test } from 'node:test';
import { catalogueChoices, commitPatch, effortKind, effortLabel, filterRows, formatContext, isLocalModel, isPictureModel, loadedLocalName, localModelChoices, localModelName, localNote, localServerId, modelRows, nextChoice, openGroupsFor, PAID_GROUP, PAID_KEY_HINT, paidPrice, resolveModel, shortName, starFor, stepEffort, thinkingLabel, triggerLabel, triggerParts, UNLOADED_HINT, unloadsFor, visibleLocal, withDefaultRow } from './modelEffort.ts';
import { afterTurn, newPick, permissionTooltip, pickedMode, setPickedMode, shownMode } from './permission.ts';
import { sendLabel } from './keymap.ts';
import { prettyLocalModelId, prettyModelName } from '../state/localModel.ts';
import { ensureLabels, invalidateLocalLabels, modelDisplayName, primeCatalogueLabels, primeLocalLabels } from '../state/modelNames.ts';
import { foldBand, holdHeading, restsOn } from '../ui/pickerHold.ts';
import type { Api } from '../api/client.ts';
import type { ModelCatalogue } from '../api/types.ts';

const cat: ModelCatalogue = {
  harness: 'claude',
  models: [
    { id: 'opus', name: 'Opus 5.5 (1M)', description: 'Most capable', bestFor: 'Best for hard problems', resolvesTo: '' },
    { id: 'haiku', name: 'Haiku 5', description: '', bestFor: 'Best for quick tasks', resolvesTo: '' },
  ],
  efforts: ['low', 'medium', 'high', 'xhigh', 'max'],
  defaultEffort: 'xhigh',
  source: 'fallback',
  local: [],
  offServers: [],
  images: [],
  paid: [],
  defaultModel: null,
  lastEfforts: {},
};

test('the unified trigger reads "Model · Effort" with friendly effort names', () => {
  assert.equal(triggerLabel('Opus 5.5 (1M)', 'xhigh'), 'Opus 5.5 · Extra high');
  assert.equal(triggerLabel('Haiku 5', 'low'), 'Haiku 5 · Low');
  assert.equal(effortLabel('max'), 'Max');
  assert.equal(effortLabel('ultra'), 'ultra', 'an unknown level shows as itself');
  assert.equal(shortName('Sonnet 5'), 'Sonnet 5');
});

test('Left/Right step the effort and stop at the ends', () => {
  const e = cat.efforts;
  assert.equal(stepEffort(e, 'high', 1), 'xhigh');
  assert.equal(stepEffort(e, 'high', -1), 'medium');
  assert.equal(stepEffort(e, 'max', 1), 'max');
  assert.equal(stepEffort(e, 'low', -1), 'low');
  assert.equal(stepEffort(e, 'odd', 1), 'low', 'from an unknown level, right starts at the lowest');
  assert.equal(stepEffort(e, 'odd', -1), 'max');
});

test('rows: the catalogue, then the chat model as a disabled row when it is not listed', () => {
  const rows = modelRows(cat, 'opus');
  assert.deepEqual(
    rows.map((r) => [r.id, r.title, r.bestFor, r.detail, r.disabled]),
    [
      // The whole versioned name, so "Opus 5.5" and "Opus 5.5 (1M)" stay apart; the best-for line under it.
      ['opus', 'Opus 5.5 (1M)', 'Best for hard problems', '', false],
      ['haiku', 'Haiku 5', 'Best for quick tasks', '', false],
    ],
  );
  const odd = modelRows(cat, 'claude-old');
  assert.equal(odd.length, 3);
  assert.deepEqual([odd[2]!.id, odd[2]!.disabled, odd[2]!.detail], ['claude-old', true, 'not in the list now']);
  // A version whose row has gone still reads as its name, and still finds itself by its id.
  for (const [id, title, detail] of [
    ['claude-opus-5-4', 'Opus 5.4', 'no longer listed'],
    ['claude-sonnet-5-4[1m]', 'Sonnet 5.4 (1M context)', 'no longer listed'],
    ['claude-haiku-4-5-20251001', 'Haiku 4.5', 'no longer listed'],
    ['claude-old', 'claude-old', 'not in the list now'],
    ['sonnet', 'sonnet', 'not in the list now'],
  ] as const) {
    const gone = modelRows(cat, id).at(-1)!;
    assert.deepEqual([gone.id, gone.title, gone.name, gone.detail, gone.disabled], [id, title, title, detail, true]);
    assert.deepEqual(filterRows([gone], id).length, 1);
  }
  // While it is listed, the version before is an ordinary row, in the host's order.
  const both = modelRows({ ...cat, models: [cat.models[0]!, { ...cat.models[0]!, id: 'claude-opus-5-4', name: 'Opus 5.4' }, cat.models[1]!] }, 'claude-opus-5-4');
  assert.deepEqual(both.map((r) => [r.id, r.title, r.disabled]), [['opus', 'Opus 5.5 (1M)', false], ['claude-opus-5-4', 'Opus 5.4', false], ['haiku', 'Haiku 5', false]]);
  assert.deepEqual(
    filterRows(rows, 'HAI').map((r) => r.id),
    ['haiku'],
  );
  assert.equal(filterRows(rows, '  ').length, 2);
});

const localCat: ModelCatalogue = {
  ...cat,
  local: [
    { id: 'local/strata/qwen-flash', name: 'Qwen Flash', model: 'qwen-flash', server: 'Strata', kind: 'strata', contextTokens: 262144, loaded: true, reachable: true, startable: false, hidden: false, bestFor: '' },
    { id: 'local/strata/qwen-coder', name: 'Qwen Coder', model: 'qwen-coder', server: 'Strata', kind: 'strata', contextTokens: 131072, reachable: true, startable: false, hidden: false, bestFor: '' },
    // Down, but Helm can start this Strata: the row stays choosable.
    { id: 'local/strata/down:14b', name: 'Qwen 14B', model: 'down:14b', server: 'Strata', kind: 'strata', contextTokens: 131072, reachable: false, startable: true, hidden: false, bestFor: '' },
    { id: 'local/ollama/org/llama:3b', name: 'Llama 3B', model: 'org/llama:3b', server: 'Ollama', kind: 'ollama', contextTokens: 8192, reachable: true, startable: false, hidden: false, bestFor: '' },
    { id: 'local/office/big:30b', name: 'Big 30B', model: 'big:30b', server: 'Ollama (office)', kind: 'ollama', reachable: false, startable: false, hidden: false, bestFor: '' },
  ],
};

test('local models: their own group, one short status each, greyed only when the server did not answer', () => {
  // The id splits on the first two slashes only, the context reads like people write it, and effort reads as thinking.
  assert.deepEqual([isLocalModel('local/ollama/org/llama:3b'), isLocalModel('opus'), isLocalModel(null)], [true, false, false]);
  assert.deepEqual([localServerId('local/ollama/org/llama:3b'), localServerId('opus'), localServerId('local/x')], ['ollama', null, null]);
  assert.deepEqual([262144, 131072, 8192, 1_000_000, 512, undefined].map(formatContext), ['256k', '128k', '8k', '1M', '512', '']);
  assert.equal(triggerLabel('Qwen Flash', 'xhigh', true), 'Qwen Flash · Extra high thinking', 'the same words as the row');
  assert.equal(triggerLabel('Qwen 3.8 (fast)', 'high', true), 'Qwen 3.8 (fast) · High thinking', 'a local alias is kept whole');
  assert.equal(triggerLabel('Qwen Flash', 'low', true), 'Qwen Flash · No thinking');
  // The name and the effort word are separate, so a narrow toolbar can drop the effort and keep the name.
  assert.deepEqual(triggerParts('Opus 5.5 (1M)', 'xhigh'), { name: 'Opus 5.5', rest: 'Extra high' });
  assert.deepEqual(triggerParts('Qwen Flash', 'low', true), { name: 'Qwen Flash', rest: 'No thinking' });
  assert.equal(thinkingLabel('xhigh'), 'Extra high thinking');

  // Before the first turn: every reachable row can be picked; the group headings only exist with local models.
  const open = modelRows(localCat, 'opus');
  assert.deepEqual(
    open.map((r) => [r.id, r.group, r.detail, r.disabled]),
    [
      // No blurb on a Claude row, no raw id, server or context size on a local one: one status.
      ['opus', 'Claude', '', false],
      ['haiku', 'Claude', '', false],
      ['local/strata/qwen-flash', 'Local', 'loaded', false],
      ['local/strata/qwen-coder', 'Local', 'loads when you use it', false],
      ['local/strata/down:14b', 'Local', 'starts when you use it', false],
      ['local/ollama/org/llama:3b', 'Local', 'loads when you use it', false],
      ['local/office/big:30b', 'Local', 'not running', true],
    ],
  );
  assert.match(open[6]!.hint ?? '', /Ollama \(office\) did not answer/);
  // While local models are unloaded the greyed row points at the padlock instead of a server fault.
  assert.deepEqual(modelRows(localCat, 'opus', { unloaded: true }).filter((r) => r.hint).map((r) => [r.id, r.detail, r.hint]), [['local/office/big:30b', 'unloaded', UNLOADED_HINT]]);
  assert.equal(open[4]!.hint, undefined, 'a Strata that can be started needs no warning tooltip');
  assert.equal(modelRows(cat, 'opus').some((r) => r.group), false);
  assert.deepEqual(filterRows(open, 'strata').map((r) => r.id), ['local/strata/qwen-flash', 'local/strata/qwen-coder', 'local/strata/down:14b']);

  // A chat at any point can move its model anywhere: crossing between Claude and a local server,
  // or between servers, greys nothing out — the next turn just runs on the new model, carrying the
  // conversation. The only greyed rows are servers that did not answer.
  const disabledIds = (cur: string) => modelRows(localCat, cur).filter((r) => r.disabled).map((r) => r.id);
  assert.deepEqual(disabledIds('opus'), ['local/office/big:30b']);
  assert.deepEqual(disabledIds('local/strata/qwen-flash'), ['local/office/big:30b'], 'a local chat keeps every Claude row pickable');
  assert.deepEqual(disabledIds('local/ollama/org/llama:3b'), ['local/office/big:30b'], 'rows on other servers stay pickable');
  // A chat on a model the lists no longer hold still shows it (disabled), under its own group.
  const gone = modelRows(localCat, 'local/strata/old');
  assert.deepEqual([gone.at(-1)!.id, gone.at(-1)!.group, gone.at(-1)!.disabled], ['local/strata/old', 'Local', true]);
  assert.equal(gone.at(-1)!.detail, 'not in the list now');
  assert.equal(gone.at(-1)!.title, 'Old', 'before the servers have been asked, a local model reads as the short name made from it, never the raw id');
  assert.equal(localModelName('local/ollama/org/llama:3b'), 'org/llama:3b');
  // The servers are asked when the Local section opens: the line under its heading says a check is
  // under way, then what a server had to say, or that the check found nothing; otherwise nothing.
  assert.deepEqual(
    [localNote(localCat, true, false), localNote(cat, false, true), localNote(localCat, false, true), localNote(cat, false, false), localNote(null, false, false)],
    ['Checking the local servers…', 'No local models found', null, null, null],
  );
  assert.equal(localNote(localCat, false, true, ['Strata answered but listed no models.']), 'Strata answered but listed no models.');
  assert.equal(localNote(localCat, false, false, ['', '  ', 'Strata could not be started.']), 'Strata could not be started.', 'the first real note wins');
  // Settings → Runtime's plain list gets the same models, with the server in the description.
  assert.deepEqual(localModelChoices(localCat.local).map((c) => [c.name, c.description]).slice(0, 2), [['Qwen Flash', 'qwen-flash · Strata · 256k · loaded'], ['Qwen Coder', 'qwen-coder · Strata · 128k']]);
  assert.deepEqual(localModelChoices(undefined), []);
  // The new-chat default can be "Claude Code's default": a first row, under Claude when the list has headings.
  const withDefault = withDefaultRow(modelRows(localCat, null), 'default');
  assert.deepEqual([withDefault[0]!.id, withDefault[0]!.title, withDefault[0]!.group, withDefault.length], ['default', "Claude Code's default", 'Claude', modelRows(localCat, null).length + 1]);
  assert.equal(withDefaultRow(modelRows(cat, null), 'default')[0]!.group, undefined, 'no headings when the list has none');
  // Reply length steps along its three stops and stops at the ends, like the effort.
  const levels = ['low', 'medium', 'high'];
  assert.deepEqual([stepEffort(levels, 'low', -1), stepEffort(levels, 'low', 1), stepEffort(levels, 'high', 1), stepEffort(levels, 'unknown', 1)], ['low', 'medium', 'high', 'low']);
});

test('the picker rows: no row for the CLI default, stars, effort only where a model takes it, one section open', () => {
  const withDefault: ModelCatalogue = {
    ...localCat,
    models: [{ id: 'default', name: 'Default', description: '', bestFor: 'Claude Code picks the model', resolvesTo: 'opus' }, ...cat.models],
    images: [{ id: 'image/ming', name: 'Ming', status: 'running', bestFor: 'Makes pictures from a description' }],
    lastEfforts: { haiku: 'low', opus: 'medium', 'local/strata/qwen-coder': 'high' },
  };
  const rows = modelRows(withDefault, 'opus', { ownChat: true });
  // No "Default" row; every row has a best-for line, an older host's empty one filled from what is known.
  assert.equal(rows.some((r) => r.id === 'default'), false);
  assert.deepEqual(rows.filter((r) => !r.bestFor).map((r) => r.id), []);
  assert.equal(rows.find((r) => r.id === 'local/strata/qwen-flash')!.bestFor, 'Runs on this PC');
  assert.equal(rows.find((r) => r.id === 'image/ming')!.bestFor, 'Makes pictures from a description');
  // A chat still on `default` reads as the model it resolves to; with nothing to resolve to it is no row at all.
  assert.deepEqual([resolveModel(withDefault, 'default'), resolveModel(withDefault, 'haiku'), resolveModel(cat, 'default'), resolveModel(null, null)], ['opus', 'haiku', 'default', null]);
  assert.equal(modelRows(cat, 'default').length, cat.models.length, 'never a greyed "default" row');
  // Stars: filled on the default, offered on any text model that can be chosen, never on a picture
  // model, a switched-off server or a model whose server is down (unless it already is the default).
  const star = (id: string, def: string | null) => starFor(rows.find((r) => r.id === id)!, def);
  for (const [id, def, want] of [
    ['opus', 'opus', 'on'],
    ['haiku', 'opus', 'off'],
    ['local/strata/qwen-coder', 'opus', 'off'],
    ['image/ming', 'opus', null],
    ['image/ming', 'image/ming', null],
    ['local/office/big:30b', 'opus', null],
    ['local/office/big:30b', 'local/office/big:30b', 'on'],
  ] as const) assert.equal(star(id, def), want, `${id} with ${def} as the default`);
  assert.equal(starFor({ id: 'local-off/lab', opensSettings: 'localmodels', disabled: false }, null), null);
  // The effort stops: Claude's effort (Haiku from generation 5 on, and its alias), a local model's
  // thinking, nothing for an older Haiku or a picture model.
  for (const [want, ids] of [
    ['effort', ['opus', 'sonnet[1m]', 'haiku', 'haiku[1m]', 'claude-haiku-5-5', 'claude-haiku-5-20270101', 'claude-haiku-10-1', 'claude-opus-4-5']],
    ['thinking', ['local/strata/qwen-flash', 'local/strata/my-haiku-4-5']],
    [null, ['claude-haiku-4-5', 'claude-haiku-4-5-20251001', 'claude-3-5-haiku-20241022', 'claude-3-haiku-20240307', 'image/ming', null]],
  ] as const) for (const id of ids) assert.equal(effortKind(id), want, String(id));
  // A pick: the same model takes the stops' effort; another starts at its last effort unless the stops
  // were moved first; a model without effort, or a picture model, keeps the chat's.
  const now = { model: 'opus', effort: 'xhigh' };
  for (const [target, draft, want] of [
    ['opus', 'low', { model: 'opus', effort: 'low' }],
    ['opus', '', { model: 'opus', effort: 'xhigh' }],
    ['local/strata/qwen-coder', 'xhigh', { model: 'local/strata/qwen-coder', effort: 'high' }],
    ['local/strata/qwen-coder', 'max', { model: 'local/strata/qwen-coder', effort: 'max' }],
    ['local/strata/qwen-flash', 'xhigh', { model: 'local/strata/qwen-flash', effort: 'xhigh' }],
    ['haiku', 'xhigh', { model: 'haiku', effort: 'low' }],
    ['claude-haiku-4-5', 'low', { model: 'claude-haiku-4-5', effort: 'xhigh' }],
    ['image/ming', 'xhigh', { model: 'image/ming', effort: 'xhigh' }],
  ] as const) assert.deepEqual(nextChoice(now, target, draft, withDefault.lastEfforts), want, `${target} with the stops at ${draft || 'nothing'}`);
  // Only the section holding the current model opens; an unlisted model opens the first; no headings, nothing to fold.
  assert.deepEqual(openGroupsFor(rows, 'opus'), ['Claude']);
  assert.deepEqual(openGroupsFor(rows, 'local/strata/qwen-coder'), ['Local']);
  assert.deepEqual(openGroupsFor(rows, 'image/ming'), ['Pictures']);
  assert.deepEqual(openGroupsFor(rows, 'nowhere'), ['Claude']);
  assert.deepEqual(openGroupsFor(modelRows(cat, 'opus'), 'opus'), []);
});

test('a commit sends only what changed, and nothing when nothing did', () => {
  const now = { model: 'opus', effort: 'xhigh' };
  assert.equal(commitPatch(now, { model: 'opus', effort: 'xhigh' }), null);
  assert.deepEqual(commitPatch(now, { model: 'haiku', effort: 'xhigh' }), { model: 'haiku' });
  assert.deepEqual(commitPatch(now, { model: 'opus', effort: 'low' }), { effort: 'low' });
  assert.deepEqual(commitPatch(now, { model: 'haiku', effort: 'low' }), { model: 'haiku', effort: 'low' });
});

test('the permission chip shows a pick until the CLI reports it, then the live mode', () => {
  assert.deepEqual(shownMode(null, null), { mode: 'bypassPermissions', pending: false });
  assert.deepEqual(shownMode(null, 'default'), { mode: 'default', pending: false });
  assert.deepEqual(shownMode('plan', 'bypassPermissions'), { mode: 'plan', pending: true });
  assert.deepEqual(shownMode('plan', 'plan'), { mode: 'plan', pending: false });
  assert.match(permissionTooltip('plan', true), /Applies from the next turn/);
  assert.doesNotMatch(permissionTooltip('plan', false), /next turn/);
  setPickedMode('c1', newPick('acceptEdits', false));
  assert.equal(pickedMode('c1')?.mode, 'acceptEdits');
  assert.equal(pickedMode('c2'), null);
  setPickedMode('c1', null);
  assert.equal(pickedMode('c1'), null);
});

test('the icon Send button names what it will do', () => {
  assert.equal(sendLabel(false, 'asap'), 'Send');
  assert.equal(sendLabel(true, 'asap'), 'Steer');
  assert.equal(sendLabel(true, 'interrupt'), 'Interrupt');
});

test('a pick the CLI never reports is dropped at the turn end it should have applied by', () => {
  // Picked while idle: the next turn applies it, so its end is the deadline.
  const idle = newPick('default', false);
  assert.deepEqual(afterTurn(idle, 'default'), { pick: null, refused: false }, 'reported: nothing pending');
  assert.deepEqual(afterTurn(idle, 'bypassPermissions'), { pick: null, refused: true });
  // Picked mid-turn: the current turn's end is too early; the next one is the deadline.
  const mid = newPick('plan', true);
  const first = afterTurn(mid, 'bypassPermissions');
  assert.deepEqual(first, { pick: { mode: 'plan', turnsLeft: 1 }, refused: false });
  assert.deepEqual(afterTurn(first.pick, 'bypassPermissions'), { pick: null, refused: true });
  assert.deepEqual(afterTurn(null, 'plan'), { pick: null, refused: false });
});

test('references: twenty attachments in all, one chip per target, drops hit-tested in CSS pixels', async () => {
  const { addRef, dropLandsIn, parseFileDrop, roomLeft } = await import('./refs.ts');
  assert.equal(roomLeft(0, 0), 20);
  assert.equal(roomLeft(12, 8), 0);
  assert.equal(roomLeft(15, 9), 0, 'never negative');
  const a = { id: 'a', kind: 'file' as const, name: 'n.md', target: 'C:/n.md' };
  assert.equal(addRef([a], { ...a }).length, 1, 'the host answered with an id already shown');
  assert.equal(addRef([a], { ...a, id: 'b' }).length, 2);
  const box = { left: 100, top: 500, right: 920, bottom: 610 };
  assert.equal(dropLandsIn(box, 300, 1100, 2), true, 'physical 300,1100 at ratio 2 is CSS 150,550');
  assert.equal(dropLandsIn(box, 300, 1100, 1), false, 'the same point at ratio 1 is below the box');
  assert.equal(dropLandsIn(null, 300, 1100, 2), false);
  assert.deepEqual(parseFileDrop({ phase: 'drop', paths: ['C:/a', 3], x: 1, y: 2 }), { phase: 'drop', paths: ['C:/a'], x: 1, y: 2 });
  assert.equal(parseFileDrop({ phase: 'hover' }), null);
});

test('a local model id reads as a person would say it, not as the server writes it', () => {
  for (const [raw, want] of [
    ['qwen3.8-flash-next-iq3_s', 'Qwen 3.8'],
    // With a version the size is left out ("Qwen 4", not "Qwen 4 35B"); the host brings it back
    // only where two models would share a name.
    ['qwen3:32b', 'Qwen 3'],
    ['qwen3:8b-instruct-q4_K_M', 'Qwen 3'],
    ['llama3.2:latest', 'Llama 3.2'],
    ['hf.co/org/llama:3b', 'Llama 3B'],
    ['llama-3.1-8b-instruct-q8_0.gguf', 'Llama 3.1'],
    ['gpt-oss-20b', 'Gpt 20B'],
    ['gemma-3-27b-it-q4-k-m', 'Gemma 3'],
    ['mistral', 'Mistral'],
    ['12345', '12345'],
    ['', ''],
  ] as const) {
    assert.equal(prettyModelName(raw), want, raw);
  }
  // A whole model id: the server's segment is skipped, the model's own name prettified (it may hold / and :).
  assert.equal(prettyLocalModelId('local/strata/qwen3.8-flash-next-iq3_s'), 'Qwen 3.8');
  assert.equal(prettyLocalModelId('local/ollama/hf.co/org/llama:3b'), 'Llama 3B');
});

test('an alias rides with the default name in the picker and stands alone on the trigger', () => {
  const aliased: ModelCatalogue = {
    ...cat,
    local: [
      { id: 'local/strata/qwen3.8-flash-next-iq3_s', name: 'Jane', model: 'qwen3.8-flash-next-iq3_s', server: 'Strata', kind: 'strata', contextTokens: 262144, reachable: true, startable: false, hidden: false, bestFor: '' },
      { id: 'local/strata/qwen3.8-coder-iq3_s', name: 'Qwen 3.8 Coder', model: 'qwen3.8-coder-iq3_s', server: 'Strata', kind: 'strata', reachable: true, startable: false, hidden: false, bestFor: '' },
    ],
  };
  const rows = modelRows(aliased, null);
  const [jane, coder] = rows.slice(2);
  // The row and the trigger wear the alias alone; a search by the default name or the raw model
  // name still finds it, so nobody has to remember which pet name belongs to which model.
  assert.deepEqual([jane!.title, jane!.name, jane!.detail], ['Jane', 'Jane', 'loads when you use it']);
  assert.deepEqual([coder!.title, coder!.name], ['Qwen 3.8 Coder', 'Qwen 3.8 Coder']);
  assert.equal(triggerParts(jane!.name, 'high', true).name, 'Jane');
  assert.deepEqual(filterRows(rows, 'qwen 3.8').map((r) => r.id), ['local/strata/qwen3.8-flash-next-iq3_s', 'local/strata/qwen3.8-coder-iq3_s']);
  assert.deepEqual(filterRows(rows, 'iq3_s').length, 2);
  // Two local models with the same name on different servers are told apart by the server.
  const twins = modelRows({ ...aliased, local: [aliased.local[1]!, { ...aliased.local[1]!, id: 'local/ollama/qwen3.8-coder-iq3_s', server: 'Ollama', kind: 'ollama' }] }, null);
  assert.deepEqual(twins.slice(2).map((r) => r.detail), ['Strata · loads when you use it', 'Ollama · loads when you use it']);
});

test('model display names: the settings alias first, else the name made from the id, on either PC', async () => {
  const state = {
    modelNames: [
      { id: 'local/strata/qwen3.8-flash-next-iq3_s', model: 'qwen3.8-flash-next-iq3_s', server: 'Strata', defaultName: 'Qwen 3.8', alias: 'Jane' },
      { id: 'local/ollama/llama3.2:latest', model: 'llama3.2:latest', server: 'Ollama', defaultName: 'Llama 3.2' },
    ],
  } as unknown as Parameters<typeof primeLocalLabels>[0];
  primeLocalLabels(state);
  assert.equal(modelDisplayName('local/strata/qwen3.8-flash-next-iq3_s'), 'Jane');
  assert.equal(modelDisplayName('local/ollama/llama3.2:latest'), 'Llama 3.2');
  // A local model nobody listed yet still reads as its short name, never as its id.
  assert.equal(modelDisplayName('local/strata/gemma-3-27b-it-q4_k_m'), 'Gemma 3');
  // A Claude id has no name of its own here; the catalogue carries those.
  assert.equal(modelDisplayName('opus'), null);
  // A pay-as-you-go model: the catalogue's name once it has been read, the short name of its id before.
  assert.equal(modelDisplayName('openrouter/z-ai/glm-5.2'), 'Glm 5.2');
  primeCatalogueLabels({ paid: [{ id: 'openrouter/z-ai/glm-5.2', name: 'GLM 5.2' }] });
  assert.equal(modelDisplayName('openrouter/z-ai/glm-5.2'), 'GLM 5.2');
  // Another PC's labels come from that PC's own list, so its aliases show here as they do there.
  const api = (async (op: string) => {
    if (op === 'model_catalogue') return { local: [{ id: 'local/strata/qwen3.8-coder-iq3_s', name: 'Rex' }] };
    throw new Error(`unexpected op ${op}`);
  }) as unknown as Api;
  await ensureLabels(api, 'pc-2');
  assert.equal(modelDisplayName('local/strata/qwen3.8-coder-iq3_s', 'pc-2'), 'Rex');
  assert.equal(modelDisplayName('local/strata/qwen3.8-coder-iq3_s'), 'Qwen 3.8', 'this PC never heard of that model, so its own short name answers');
  invalidateLocalLabels();
  assert.equal(modelDisplayName('local/ollama/llama3.2:latest'), 'Llama 3.2', 'an invalidation still leaves the short-name fallback');
  assert.equal(modelDisplayName('local/strata/qwen3.8-flash-next-iq3_s'), 'Qwen 3.8', 'and with it the alias is gone until the settings are read again');
});

test('hidden models and switched-off servers: one rule for every picker', () => {
  const row = (id: string, hidden: boolean) => ({ id: `local/ollama/${id}`, name: id, model: id, server: 'Ollama', kind: 'ollama' as const, reachable: true, startable: false, hidden, bestFor: '' });
  const withHidden: ModelCatalogue = {
    ...cat,
    local: [row('qwen3.5:4b', false), row('nomic-embed-text', true), row('llama3.2:3b', false)],
    offServers: [{ id: 'lab', name: 'Lab' }],
  };
  // The chat's list: hidden rows are left out, each switched-off server is one greyed row that opens Settings.
  const rows = modelRows(withHidden, 'opus');
  assert.deepEqual(rows.filter((r) => r.group === 'Local').map((r) => [r.id, !!r.opensSettings]), [
    ['local/ollama/qwen3.5:4b', false],
    ['local/ollama/llama3.2:3b', false],
    ['local-off/lab', true],
  ]);
  assert.equal(rows.at(-1)!.title, 'Lab is off');
  assert.match(rows.at(-1)!.hint ?? '', /Settings → Local models/);
  // A chat already on a hidden model keeps seeing it, so its choice never vanishes.
  assert.equal(modelRows(withHidden, 'local/ollama/nomic-embed-text').some((r) => r.id === 'local/ollama/nomic-embed-text'), true);
  // The plain lists (speaker, voice, Telegram, new-chat default) read the same catalogue the same way:
  // the same visible models, and the off server greyed and not choosable.
  const choices = catalogueChoices(withHidden);
  assert.deepEqual(choices.filter((c) => c.id.startsWith('local')).map((c) => [c.id, !!c.disabled]), [
    ['local/ollama/qwen3.5:4b', false],
    ['local/ollama/llama3.2:3b', false],
    ['local-off/lab', true],
  ]);
  assert.deepEqual(visibleLocal(withHidden.local).map((m) => m.model), ['qwen3.5:4b', 'llama3.2:3b']);
  assert.deepEqual(visibleLocal(withHidden.local, 'local/ollama/nomic-embed-text').map((m) => m.model), ['qwen3.5:4b', 'nomic-embed-text', 'llama3.2:3b']);
  // A host that does not know the field (an older one on another PC) hides nothing and names no off servers.
  const old = { ...withHidden, offServers: undefined, local: withHidden.local.map(({ hidden: _hidden, ...m }) => m as never) } as unknown as ModelCatalogue;
  assert.equal(modelRows(old, 'opus').filter((r) => r.group === 'Local').length, 3);
});

test('pictures: image models are ordinary rows under their own heading, only for a chat that has not started on text', () => {
  const withImages: ModelCatalogue = {
    ...localCat,
    images: [
      { id: 'image/ming', name: 'Ming-Image', status: 'running', bestFor: '' },
      { id: 'image/sketch', name: 'Sketch', status: 'startable', bestFor: '' },
      { id: 'image/down', name: 'Down', status: 'stopped', bestFor: '' },
      { id: 'image/off', name: 'Off', status: 'off', bestFor: '' },
    ],
  };
  assert.deepEqual([isPictureModel('image/ming'), isPictureModel('local/strata/x'), isPictureModel(null)], [true, false, false]);
  // Only a chat's own picker lists them; Settings → Runtime and the plain lists never do.
  assert.equal(modelRows(withImages, 'opus').some((r) => r.picture), false);
  assert.equal(catalogueChoices(withImages).some((c) => c.id.startsWith('image/')), false);
  // A new chat: every image row choosable, marked "image only" with how ComfyUI stands on one short
  // line, and its tooltip naming the loaded text model it unloads while it makes pictures. Image
  // generation switched off points at Settings.
  const fresh = modelRows(withImages, 'opus', { ownChat: true });
  const pics = fresh.filter((r) => r.group === 'Pictures');
  const unloads = 'Unloads Qwen Flash while it makes pictures.';
  assert.deepEqual(
    pics.map((r) => [r.id, r.detail, r.disabled, r.opensSettings ?? null, r.hint ?? null]),
    [
      ['image/ming', 'ComfyUI running', false, null, unloads],
      ['image/sketch', 'starts ComfyUI', false, null, unloads],
      ['image/down', 'ComfyUI not running', false, null, unloads],
      ['image/off', 'turn it on in Settings', false, 'imagegen', 'Turn on image generation in Settings → Image generation'],
    ],
  );
  assert.equal(loadedLocalName(withImages), 'Qwen Flash');
  // Nothing loaded: no unload hint.
  const idle = modelRows({ ...withImages, local: [] }, 'opus', { ownChat: true }).find((r) => r.id === 'image/ming')!;
  assert.deepEqual([idle.detail, idle.hint], ['ComfyUI running', undefined]);
  // A text chat that has started: the image rows are greyed, with the reason in view and in the tooltip.
  const started = modelRows(withImages, 'opus', { ownChat: true, started: true }).filter((r) => r.picture);
  assert.deepEqual([...new Set(started.map((r) => [r.disabled, r.detail].join(' | ')))], ['true | only in a new chat']);
  assert.match(started[0]!.hint ?? '', /Start a new chat/);
  // A picture chat that has started can still move to a text model, or to another image model.
  const pictureChat = modelRows(withImages, 'image/ming', { ownChat: true, started: true });
  assert.equal(pictureChat.some((r) => r.disabled && r.id !== 'local/office/big:30b'), false);
  // A picture chat on an image model no longer listed keeps it, greyed, under Pictures.
  assert.deepEqual(modelRows(cat, 'image/gone', { ownChat: true }).map((r) => [r.id, r.group, r.disabled]).at(-1), ['image/gone', 'Pictures', true]);
  // Only Claude and Pictures: still two sections, so the headings stay.
  assert.deepEqual([...new Set(modelRows({ ...cat, images: withImages.images }, 'opus', { ownChat: true }).map((r) => r.group))], ['Claude', 'Pictures']);
  // A picture chat's trigger is the image model's name alone: it has no effort.
  assert.deepEqual(triggerParts('Ming-Image', 'xhigh', false, true), { name: 'Ming-Image', rest: '' });
  // A switch onto a local model that is not loaded unloads the loaded one, so the picker asks first.
  for (const [target, want] of [
    ['local/strata/qwen-coder', 'Qwen Flash'],
    ['local/strata/down:14b', 'Qwen Flash'],
    ['local/strata/qwen-flash', null],
    ['opus', null],
    ['image/ming', null],
  ] as const) assert.equal(unloadsFor(withImages, target), want, target);
  assert.equal(unloadsFor({ local: [] }, 'local/strata/qwen-coder'), null, 'nothing loaded: nothing to ask');
  assert.equal(unloadsFor(null, 'local/strata/qwen-coder'), null);
});

test('pay as you go: a section of its own with the price on each row, never a default, and a way to the key until it is saved', () => {
  const glm = { id: 'openrouter/z-ai/glm-5.2', name: 'GLM 5.2', maker: 'Z.ai', inputUsdPerM: 1.4, outputUsdPerM: 4.4, contextTokens: 200_000, vision: false, ready: true };
  const small = { id: 'openrouter/mistralai/small', name: 'Small', maker: 'Mistral', inputUsdPerM: 0.075, outputUsdPerM: 0.3, contextTokens: 1_048_576, vision: true, ready: false };
  const withPaid: ModelCatalogue = { ...localCat, paid: [glm, small] };
  const rows = modelRows(withPaid, 'opus', { ownChat: true });
  assert.deepEqual(
    rows.filter((r) => r.group === PAID_GROUP).map((r) => [r.id, r.detail, r.bestFor, r.disabled, r.opensSettings ?? null, r.hint ?? null, starFor(r, glm.id)]),
    [
      [glm.id, '$1.40 in · $4.40 out', 'Z.ai · 200k context', false, null, 'In US dollars per million tokens it reads and writes', null],
      [small.id, '$0.075 in · $0.30 out', 'Mistral · 1M context', false, 'payg', PAID_KEY_HINT, null],
    ],
  );
  assert.equal(paidPrice({ inputUsdPerM: 0, outputUsdPerM: 0 }), 'free');
  assert.deepEqual(filterRows(rows, 'openrouter').map((r) => r.id), [glm.id, small.id]);
  assert.deepEqual(openGroupsFor(rows, glm.id), [PAID_GROUP]);
  // Nothing that picks a default or runs by itself is offered one.
  assert.equal(modelRows(withPaid, 'opus').some((r) => r.paid), false);
  assert.equal(catalogueChoices(withPaid).some((c) => c.id.startsWith('openrouter/')), false);
  // A chat whose model was taken off the list keeps it, by the short name made from its id.
  const gone = modelRows(localCat, 'openrouter/z-ai/glm-4.9', { ownChat: true }).find((r) => r.paid)!;
  assert.deepEqual([gone.title, gone.group, gone.disabled, gone.detail], ['Glm 4.9', PAID_GROUP, true, 'not in the list now']);
  // It is neither local nor Claude: its stops set thinking, and it unloads nothing from the graphics card.
  assert.deepEqual([isLocalModel(glm.id), isPictureModel(glm.id), effortKind(glm.id), unloadsFor(withPaid, glm.id)], [false, false, 'thinking', null]);
  // An older host on another PC lists none.
  assert.equal(modelRows({ ...withPaid, paid: undefined } as unknown as ModelCatalogue, 'opus', { ownChat: true }).some((r) => r.paid), false);
});

test('the picker is as tall as its rows, and the clicked heading stays put as far as there is room', () => {
  // The side is chosen once, for every section open.
  const button = { left: 100, top: 900, width: 80, height: 30 };
  assert.deepEqual(foldBand(button, 500, 1000), { above: true, lo: 8, hi: 896 });
  assert.deepEqual(foldBand({ ...button, top: 100 }, 500, 1000), { above: false, lo: 134, hi: 992 });
  assert.equal(foldBand({ ...button, top: 400 }, 800, 1000).above, false, 'fits neither side: the roomier one');
  assert.equal(foldBand({ ...button, top: 600 }, 800, 1000).above, true);

  // A second click belongs to the heading anywhere on the box it filled, not only on the first spot.
  const heading = { left: 100, top: 780, width: 360, height: 28 };
  const click = { x: 140, y: 807 };
  for (const [name, at, want] of [
    ['the same spot', click, true],
    ['drifted along the row', { x: 190, y: 795 }, true],
    ['just past the edge it was clicked on', { x: 140, y: 810 }, true],
    ['on the row below', { x: 140, y: 815 }, false],
    ['off the side', { x: 80, y: 795 }, false],
  ] as const) assert.equal(restsOn(heading, click, at), want, name);

  const up = { above: true, lo: 8, hi: 896 };
  const down = { above: false, lo: 134, hi: 992 };
  // Where a heading ends up on screen once the popover is placed as told.
  const lands = (b: typeof up, h: number, headTop: number, r: { gap: number; scroll: number }) => (b.above ? b.hi - r.gap - h : b.lo + r.gap) + headTop - r.scroll;
  const held = { gap: 0, scroll: 0, maxScroll: 0 };
  for (const [name, band, now, want, stays] of [
    // Above its button, 400 tall: the first section (heading 80 down, at 576) closes and takes 240 away.
    ['above, closing: the popover lifts off its button', up, { ...held, height: 160, headTop: 80, at: 576 }, { gap: 240, scroll: 0 }, true],
    // Then the section under it opens, 120 tall: it grows into the gap.
    ['above, opening into the gap', up, { ...held, gap: 240, height: 280, headTop: 108, at: 604 }, { gap: 120, scroll: 0 }, true],
    // Touching the button there is nowhere to grow but up, so the heading moves by what the rows need.
    ['above, opening with no gap', up, { ...held, height: 520, headTop: 340, at: 836 }, { gap: 0, scroll: 0 }, false],
    // A second click there closes it again, held to where the heading was first clicked.
    ['above, and closing again', up, { ...held, height: 400, headTop: 340, at: 836 }, { gap: 0, scroll: 0 }, true],
    ['below, opening or closing', down, { ...held, height: 520, headTop: 340, at: 474 }, { gap: 0, scroll: 0 }, true],
    // Taller than the room: the list scrolls and the popover stays.
    ['a full window scrolls instead', up, { gap: 0, scroll: 200, maxScroll: 300, height: 888, headTop: 700, at: 400 }, { gap: 0, scroll: 308 - 8 }, false],
    ['a full window scrolls to the heading', up, { gap: 0, scroll: 200, maxScroll: 400, height: 888, headTop: 700, at: 400 }, { gap: 0, scroll: 308 }, true],
    // Scrolled below its button, a section above closes and nothing is left to scroll.
    ['below, closing while scrolled', down, { ...held, scroll: 250, height: 300, headTop: 100, at: 500 }, { gap: 266, scroll: 0 }, true],
    ['part of a pixel is no move', down, { ...held, height: 300, headTop: 100, at: 234.6 }, { gap: 0, scroll: 0 }, false],
    ['a key, or the pointer elsewhere: back beside the button', up, { ...held, gap: 240, height: 280, headTop: 108, at: null }, { gap: 0, scroll: 0 }, false],
  ] as const) {
    const got = holdHeading(band, now);
    assert.deepEqual(got, want, name);
    if (stays) assert.equal(lands(band, now.height, now.headTop, got), now.at, name);
    // Whatever was asked, the popover never leaves its side of the button or the window.
    assert.ok(got.gap >= 0 && now.height + got.gap <= band.hi - band.lo, name);
  }
});
