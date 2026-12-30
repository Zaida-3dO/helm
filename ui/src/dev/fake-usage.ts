// The dev fake host's plan-usage ops (the top-bar meter and Settings → Usage in a plain browser).
// fakeHost.ts registers it through `registerFakeOps`. `?usage=` in the page URL picks the state:
// `live` (default), `stale`, `none` (nothing read yet), `unsupported` (the binary did not answer)
// `nofigures` (the last read gave no figures; the older numbers stay, with their age) or `chat`
// (only a chat's rate-limit line has reported).
//
// Dev builds only. fakeHost.ts imports this file, so this file only imports types from it.

import { ApiError } from '../api/client.ts';
import type { CostReport, CostTotals, UsageSnapshot } from '../api/usage.ts';
import type { FakeOpHandler } from './fakeHost.ts';

type Mode = 'live' | 'stale' | 'none' | 'unsupported' | 'chat' | 'nofigures';

function modeOf(): Mode {
  const v = typeof location === 'undefined' ? '' : new URLSearchParams(location.search).get('usage');
  return v === 'stale' || v === 'none' || v === 'unsupported' || v === 'chat' || v === 'nofigures' ? v : 'live';
}

const HOUR = 3_600_000;

export function usageFakeOps(): { prefixes: string[]; handler: FakeOpHandler } {
  const mode = modeOf();
  const t0 = Date.now();
  const snapshot = (): UsageSnapshot => {
    const now = Date.now();
    const at = mode === 'stale' ? now - 40 * 60_000 : mode === 'nofigures' ? now - 7 * 60_000 : mode === 'chat' ? now - 2 * 60_000 : now - 30_000;
    const source = mode === 'chat' ? ('rate_limit_event' as const) : ('control' as const);
    if (mode === 'none') {
      return { readiness: { state: 'inactive', reason: 'No plan usage has been read yet. Try Refresh', actionLabel: 'Open Settings → Usage', actionTarget: 'settings:usage' }, refreshing: false };
    }
    if (mode === 'unsupported') {
      return {
        readiness: { state: 'inactive', reason: 'This Claude Code version did not report plan usage. Update Claude Code, or start a chat: its rate-limit messages fill the meter (Claude Code 1.0.0)', actionLabel: 'Open Settings → Usage', actionTarget: 'settings:usage', binaryVersion: '1.0.0' },
        refreshing: false,
      };
    }
    return {
      reading: {
        plan: 'max',
        fiveHour: { pct: 5, resetsAt: t0 + 4 * HOUR, at, source },
        weekly: { pct: 56, resetsAt: t0 + 50 * HOUR, at, source },
        perModel: mode === 'chat' ? [] : [{ model: 'Fable', pct: 0, resetsAt: t0 + 50 * HOUR, at, source }],
        source,
        fetchedAt: at,
        stale: mode === 'stale',
      },
      readiness:
        mode === 'chat'
          ? { state: 'ready', reason: 'This Claude Code version did not report plan usage; showing the last reading from a chat (Claude Code 1.0.0)', binaryVersion: '1.0.0' }
          : mode === 'nofigures'
            ? { state: 'ready', reason: "Claude Code didn't return usage figures this time; showing the last numbers from 7 min ago." }
            : { state: 'ready', reason: 'Plan usage is up to date.' },
      refreshing: false,
    };
  };
  const handler: FakeOpHandler = (op, a, ctx) => {
    switch (op) {
      case 'usage_get':
        return snapshot();
      case 'usage_refresh':
        setTimeout(() => ctx.emit({ kind: 'plan_usage', ...snapshot() }), 50);
        return { ...snapshot(), refreshing: true };
      case 'usage_cost':
        return costReport(a, t0);
      case 'feedback_report':
        return {
          features: [
            { feature: 'app_list_chats', count: 6, mean: 1.5, histogram: { '-2': 0, '-1': 0, '0': 1, '1': 2, '2': 3 }, kinds: ['existing'], newestNotes: ['Found the chat I needed at once.', '<b>not markup</b> & plain text only'] },
            { feature: 'Settings undo', count: 2, mean: -1, histogram: { '-2': 1, '-1': 1, '0': 0, '1': 0, '2': 0 }, kinds: ['tweak', 'missing'], newestNotes: ['The toast vanished before I could read it.'] },
          ],
        };
      case 'feedback_export':
        return { entries: [{ chatId: 'c1', feature: 'app_list_chats', score: 2, kind: 'existing', note: 'ok', context: null, origin: 'agent', at: t0 }] };
      default:
        throw new ApiError('refused', 'This operation is not available here.');
    }
  };
  return { prefixes: ['usage_', 'feedback_'], handler };
}

// `usage_cost`: sample numbers, the same for any chat; a project lists four chats, one archived,
// and has replies from before cost was recorded.
function costReport(a: Record<string, unknown>, t0: number): CostReport {
  const totals = (input: number, output: number, read: number, write: number, cost: number): CostTotals => ({
    inputTokens: input,
    outputTokens: output,
    cacheReadTokens: read,
    cacheWriteTokens: write,
    totalTokens: input + output + read + write,
    costUsd: cost,
  });
  const helm = 84.2;
  const weekPct = 56;
  const weekly = (cost: number) => ({ weekPct, windowStart: t0 + 50 * HOUR - 7 * 24 * HOUR, resetsAt: t0 + 50 * HOUR, helmCostUsd: helm, costUsd: cost, sharePct: (cost / helm) * weekPct });
  const chat = (chatId: string, title: string, archived: boolean, t: CostTotals, week: number) => ({ chatId, title, archived, totals: t, weekCostUsd: week, weeklyPct: (week / helm) * weekPct });
  if (typeof a.chatId === 'string') {
    const t = totals(18_420, 96_310, 4_812_550, 402_118, 12.84);
    return { scope: 'chat', name: 'Fix the flaky sidebar test', totals: t, weekly: weekly(9.31), chats: [chat(a.chatId, 'Fix the flaky sidebar test', false, t, 9.31)], archivedChats: 0, uncountedReplies: false, countingSince: t0 - 6 * 24 * HOUR };
  }
  const chats = [
    chat('c-1', 'Build the cost dialog', false, totals(31_200, 151_000, 9_120_400, 640_210, 23.18), 23.18),
    chat('c-2', 'Fix the flaky sidebar test', false, totals(18_420, 96_310, 4_812_550, 402_118, 12.84), 9.31),
    chat('c-3', 'Roll over: release notes', true, totals(6_010, 22_800, 1_204_330, 98_400, 3.07), 0),
    chat('c-4', 'Quick question about tokens', false, totals(1_200, 2_400, 38_000, 9_100, 0.12), 0.12),
  ];
  const sum = chats.reduce((s, c) => totals(s.inputTokens + c.totals.inputTokens, s.outputTokens + c.totals.outputTokens, s.cacheReadTokens + c.totals.cacheReadTokens, s.cacheWriteTokens + c.totals.cacheWriteTokens, s.costUsd + c.totals.costUsd), totals(0, 0, 0, 0, 0));
  // A chat on a local model: its Claude figures are zero and its use is in `local`, priced as if on Sonnet.
  const track = { turns: 14, inputTokens: 912_000, outputTokens: 188_000, cacheReadTokens: 96_000, cacheWriteTokens: 4_000, totalTokens: 1_200_000, wouldCostUsd: 4.1, comparedWith: 'sonnet', comparedName: 'Sonnet', pricesRead: '2026-10-29' };
  const localChat = { chatId: 'c-5', title: 'Tidy the notes (Qwen 3.8 Flash)', archived: false, totals: totals(0, 0, 0, 0, 0), weekCostUsd: 0, local: track };
  return { scope: 'project', name: 'Helm', totals: sum, weekly: weekly(chats.reduce((s, c) => s + c.weekCostUsd, 0)), chats: [...chats, localChat], local: track, archivedChats: 1, uncountedReplies: true, countingSince: t0 - 6 * 24 * HOUR };
}
