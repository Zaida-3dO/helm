import assert from 'node:assert/strict';
import { test } from 'node:test';
import { row } from '../dev/fixtures.ts';
import {
  messageActionsFor,
  registerMessageAction,
  registerRowFooter,
  registerRowMenuItem,
  registerSelectionAction,
  rowFootersFor,
  rowMenuItemsFor,
  selectionActionsFor,
} from './slots.ts';
import {
  accessoriesAt,
  collectSendContributions,
  composerApi,
  mountComposer,
  registerComposerAccessory,
  registerSendContributor,
} from '../composer/slots.ts';

const sctx = { chatId: 'c1', sessionId: 'c1', isLatestAssistant: true, running: false, interactionOpen: false };

test('message actions and footers apply by their predicates; a throwing slot is left out', () => {
  const offA = registerMessageAction({ id: 'save', label: 'Save', appliesTo: (r) => r.role === 'assistant', run: () => undefined });
  const offB = registerMessageAction({ id: 'boom', label: 'Boom', appliesTo: () => { throw new Error('x'); }, run: () => undefined });
  const offF = registerRowFooter({ id: 'opts', appliesTo: (_r, c) => c.isLatestAssistant, render: () => null });
  const offM2 = registerRowMenuItem({ id: 'second', label: 'Second', order: 20, appliesTo: () => true, run: () => undefined });
  const offM1 = registerRowMenuItem({ id: 'first', label: 'First', order: 10, appliesTo: (r) => r.role === 'assistant', run: () => undefined });
  const offM3 = registerRowMenuItem({ id: 'boom', label: 'Boom', appliesTo: () => { throw new Error('x'); }, run: () => undefined });
  try {
    // Menu items come in their order; one that applies to nothing, or throws, is left out.
    assert.deepEqual(rowMenuItemsFor(row({ role: 'assistant' }), sctx).map((i) => i.id), ['first', 'second']);
    assert.deepEqual(rowMenuItemsFor(row({ role: 'user' }), sctx).map((i) => i.id), ['second']);
    assert.deepEqual(messageActionsFor(row({ role: 'assistant' })).map((a) => a.id), ['save']);
    assert.deepEqual(messageActionsFor(row({ role: 'user' })), []);
    // An action that can only run here is left out on a chat that runs on another device.
    const offL = registerMessageAction({ id: 'fork', label: 'Fork', localOnly: true, appliesTo: (r) => r.role === 'assistant', run: () => undefined });
    assert.deepEqual(messageActionsFor(row({ role: 'assistant' })).map((a) => a.id), ['save', 'fork']);
    assert.deepEqual(messageActionsFor(row({ role: 'assistant' }), { remote: true }).map((a) => a.id), ['save']);
    offL();
    assert.equal(rowFootersFor(row({ role: 'assistant' }), sctx).length, 1);
    assert.equal(rowFootersFor(row({ role: 'assistant' }), { ...sctx, isLatestAssistant: false }).length, 0);
  } finally {
    offA();
    offB();
    offF();
    offM1();
    offM2();
    offM3();
  }
  assert.deepEqual(messageActionsFor(row({ role: 'assistant' })), [], 'unregistered');
});

test('registering an id again replaces it', () => {
  const off1 = registerSelectionAction({ id: 'quote', label: 'Quote', run: () => undefined });
  const off2 = registerSelectionAction({ id: 'quote', label: 'Quote it', run: () => undefined });
  const sel = { chatId: 'c1', text: 'x', rowIds: [1] };
  assert.deepEqual(selectionActionsFor(sel).map((a) => a.label), ['Quote it']);
  off2();
  off1();
  assert.equal(selectionActionsFor(sel).length, 0);
});

test('composer slots: accessories by placement, contributions merged, insert reaches the mounted composer', () => {
  const offA = registerComposerAccessory({ id: 'eye', placement: 'toolbar', render: () => null });
  const offC = registerSendContributor((chatId) => (chatId === 'c1' ? { context: { path: 'a.rs' } } : undefined));
  const got: string[] = [];
  const unmount = mountComposer('c1', { insert: (t) => got.push(t), focus: () => undefined });
  try {
    assert.deepEqual(accessoriesAt('toolbar').map((a) => a.id), ['eye']);
    assert.deepEqual(accessoriesAt('above'), []);
    assert.deepEqual(collectSendContributions('c1'), { context: { path: 'a.rs' } });
    assert.deepEqual(collectSendContributions('c2'), {});
    assert.equal(composerApi('c1').insert('hello'), true);
    assert.deepEqual(got, ['hello']);
    assert.equal(composerApi('c2').insert('x'), false, 'no composer for that chat');
  } finally {
    offA();
    offC();
    unmount();
  }
  assert.equal(composerApi('c1').insert('late'), false);
});
