// The dev fake host's Claude Code update ops (Settings → Runtime in a plain browser).
// `?claudeUpdate=` in the page URL picks the state to start in: `current` (the default), `updated`,
// `failed`, `waiting`, `updating`, `off`, `old`, `never` or `elsewhere`. Update now waits for one chat
// and then finishes, so the whole run can be watched.
//
// Dev builds only. fakeHost.ts imports this file, so this file only imports types from it.

import type { ClaudeUpdateStatus } from '../settings/runtime/model.ts';
import type { FakeOpHandler } from './fakeHost.ts';

const DAY = 86_400_000;
const STEP_MS = 3000;

function start(state: string | null): ClaudeUpdateStatus {
  const now = Date.now();
  const s: ClaudeUpdateStatus = {
    enabled: true,
    unavailable: null,
    doing: 'idle',
    waitingFor: 0,
    checkedAt: now - DAY / 4,
    okAt: now - DAY / 4,
    outcome: 'current',
    from: '2.1.358',
    to: '2.1.358',
    message: null,
  };
  switch (state) {
    case 'updated':
      return { ...s, outcome: 'updated', from: '2.1.289' };
    case 'failed':
      return { ...s, outcome: 'failed', okAt: now - 2 * DAY, message: 'the new version did not start, so 2.1.358 was put back' };
    case 'waiting':
      return { ...s, doing: 'waiting', waitingFor: 2 };
    case 'updating':
      return { ...s, doing: 'updating' };
    case 'off':
      return { ...s, enabled: false };
    case 'old':
      return { ...s, checkedAt: now - 9 * DAY, okAt: now - 9 * DAY };
    case 'never':
      return { ...s, checkedAt: null, okAt: null, outcome: null, from: null, to: null };
    case 'elsewhere':
      return { ...s, unavailable: 'Helm uses the Claude Code at C:\\tools\\claude.exe, which is not its standard install in ~/.local/bin, so Helm leaves updating it to whatever installed it.' };
    default:
      return s;
  }
}

export function claudeUpdateFakeOps(): { prefixes: string[]; handler: FakeOpHandler } {
  let s = start(typeof location === 'undefined' ? null : new URLSearchParams(location.search).get('claudeUpdate'));
  let timer: ReturnType<typeof setTimeout> | undefined;
  const handler: FakeOpHandler = (op, a, ctx) => {
    const set = (next: Partial<ClaudeUpdateStatus>) => {
      s = { ...s, ...next };
      ctx.emit({ kind: 'claude_update' });
    };
    if (op === 'claude_update_set') set({ enabled: a.enabled === true });
    if (op === 'claude_update_now') {
      clearTimeout(timer);
      set(a.cancel === true ? { doing: 'idle' } : { doing: 'waiting', waitingFor: 1 });
      if (a.cancel !== true) {
        timer = setTimeout(() => {
          set({ doing: 'updating', waitingFor: 0 });
          timer = setTimeout(() => {
            set({ doing: 'idle', outcome: 'updated', from: '2.1.358', to: '2.1.360', checkedAt: Date.now(), okAt: Date.now(), message: null });
            ctx.emit({ kind: 'runtime_notice', text: 'Claude Code was updated to 2.1.360. Open chats use it from their next start.' });
          }, STEP_MS);
        }, STEP_MS);
      }
    }
    return s;
  };
  return { prefixes: ['claude_update_'], handler };
}
