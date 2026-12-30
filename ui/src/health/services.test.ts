import assert from 'node:assert/strict';
import { test } from 'node:test';
import { serviceCard } from './services.ts';

test('a service card says up, down or how the last run went, with what it uses', () => {
  const s = { name: 'a' };
  for (const [look, state, tone, line] of [
    [undefined, 'Could not look', 'warn', undefined],
    [{ name: 'a', up: true, ramBytes: 912 * 1024 ** 2, cpuPercent: 1.5, gpuBytes: 5 * 1024 ** 3 }, 'Up', 'ok', /^RAM 912 MB · CPU 1.5% · GPU memory 5.0 GB$/],
    [{ name: 'a', up: false, detail: 'health did not answer' }, 'Down', 'danger', /^Health did not answer$/],
    [{ name: 'a', task: { state: 'Ready', lastResult: 0, lastRunMs: 1 } }, 'Waiting', 'ok', /went well$/],
    [{ name: 'a', task: { state: 'Ready', lastResult: 2, lastRunMs: 1 } }, 'Failed', 'danger', /failed \(code 2\)$/],
    [{ name: 'a', task: { state: 'Ready', lastResult: 0x41303 } }, 'Waiting', 'ok', /^Has not run yet$/],
  ] as const) {
    const card = serviceCard(s, look);
    assert.deepEqual([card.state, card.tone], [state, tone]);
    if (line) assert.match(card.lines[0] ?? '', line);
  }
});
