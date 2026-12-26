// The dev fake host's board reads (`board_read`, `board_cancel`): a small board with four columns,
// history, evidence and open loops, so the Tasks view and Ctrl+K's Board group
// can be looked at in a plain browser (open it with `?board=1`, which also saves a connection).
// Dev builds only.

import { ApiError } from '../api/client.ts';
import type { FakeOpHandler } from './fakeHost.ts';

interface FakeItem {
  id: string;
  title: string;
  state: string;
  column: string;
  priority: string;
  project: string;
  headline: string | null;
  /** What it waits for, when a person has to answer. */
  asks: string | null;
  updatedAt: string;
}

const HOUR = 3_600_000;
const PROJECTS = [
  { id: 'b-helm', title: 'Helm', total: 26, finished: 18 },
  { id: 'b-site', title: 'Client Website', total: 48, finished: 41 },
  { id: 'b-life', title: 'Life Admin', total: 19, finished: 5 },
  { id: 'fb-house', title: 'House repairs', total: 12, finished: 9 },
  { id: 'fb-empty', title: 'House repairs', total: 0, finished: 0 },
  { id: 'b-launch', title: 'Launch checklist', total: 3, finished: 3 },
];

/** `[project, state, priority, title, headline, what it asks]`, newest first. */
const TASKS: [string, string, string, string, string?, string?][] = [
  ['b-helm', 'blocked', 'P0', 'Which bed do the tomatoes go in?', undefined, 'West bed or the one by the wall?'],
  ['b-site', 'plan_review', 'P1', 'Pick the photo for the front page', 'Three photos are ready to choose from'],
  ['b-life', 'blocked', 'P2', 'Sign in to the seed shop', undefined, 'The shop wants a code from your phone.'],
  ['b-helm', 'executing', 'P1', 'Draw the shed plan', 'Door on the south side, room for two bikes'],
  ['b-helm', 'planning', 'P2', 'Watering times for July'],
  ['b-site', 'in_review', 'P2', 'Fix the merge queue', 'The queue stalls when two changes land at once'],
  ['b-site', 'paused', 'P3', 'Move the old blog posts across', 'After the new menu is live'],
  ['fb-house', 'on_deck', 'P1', 'Find out why the hose reel leaks'],
  ['b-helm', 'on_deck', 'P2', 'Measure the west bed'],
  ['b-helm', 'someday', 'P3', 'Photo of every bed'],
  ['b-helm', 'merged', 'P2', 'Soil test results', 'Clay, a little acid'],
  ['b-site', 'merged', 'P3', 'List what grew last year'],
  ['b-life', 'cancelled', 'P3', 'Order bark chips'],
];
const COLUMN: Record<string, string> = { on_deck: 'backlog', someday: 'backlog', planning: 'in_progress', plan_review: 'in_progress', executing: 'in_progress', in_review: 'in_progress', paused: 'waiting', blocked: 'waiting' };

const items = (): FakeItem[] =>
  [...TASKS, ...Array.from({ length: 34 }, (_, i): (typeof TASKS)[number] => [PROJECTS[i % 4]!.id, 'on_deck', `P${2 + (i % 2)}`, `Job ${i + 1} on the list`])].map(([project, state, priority, title, headline, asks], n) => ({
    id: `${(0x5c9e2a01 + n).toString(16)}-0f0b-4d6e-9d1f-0a7c1e3b9a10`,
    title,
    state,
    column: COLUMN[state] ?? 'completed',
    priority,
    project,
    headline: headline ?? null,
    asks: asks ?? null,
    updatedAt: new Date(Date.now() - (n + 1) * (n + 2) * HOUR * 0.6).toISOString(),
  }));

const BODY = 'A plan to scale with the door on the south side, room for two bikes and a bench.\n\nIt needs:\n\n- the size of the slab\n- a **list of timber** to order\n- a check of the height rule';

export function boardFakeOps(): { prefixes: string[]; handler: FakeOpHandler } {
  const all = items();
  const slim = (i: FakeItem) => ({
    id: i.id,
    title: i.title,
    state: i.state,
    headline: i.headline,
    kind: 'task',
    priority: i.priority,
    blockedReason: i.asks,
    blockedOnType: i.asks ? 'person' : null,
    updatedAt: i.updatedAt,
    project: PROJECTS.find((p) => p.id === i.project),
    links: i.state === 'executing' ? [{ key: 'pr', url: 'https://github.com/example/garden/pull/12' }, { key: 'notes', url: 'javascript:alert(1)' }] : [],
  });
  const page = <T,>(list: T[], limit: number, cursor?: string, key: (x: T) => string = (x) => String((x as { id: string }).id)) => {
    const start = cursor ? list.findIndex((x) => key(x) === cursor) + 1 : 0;
    const part = list.slice(start, start + limit);
    return { part, next: start + limit < list.length ? key(part[part.length - 1]!) : null };
  };
  const find = (id: string) => all.find((i) => i.id.startsWith(String(id).toLowerCase()));

  const read = (a: Record<string, unknown>): unknown => {
    const action = String(a.action);
    const limit = Number(a.limit ?? 30);
    switch (action) {
      case 'projects':
        return {
          projects: PROJECTS.map((p, n) => ({
            ...p,
            lastActivity: new Date(Date.now() - n * n * 5 * HOUR).toISOString(),
            counts: Object.fromEntries(['planning', 'executing', 'in_review'].map((s) => [s, all.filter((i) => i.project === p.id && i.state === s).length])),
          })),
          complete: true,
        };
      case 'board_page': {
        const col = String(a.column);
        const mine = all.filter((i) => i.column === col && (!a.project || i.project === a.project));
        const { part, next } = page(mine, limit, a.cursor as string | undefined);
        const section = { entries: part.map((i) => ({ item: slim(i), column: col })), total: mine.length, nextCursor: next, withheld: false };
        return { board: { columns: { [col]: section }, notice: null } };
      }
      case 'item': {
        const i = find(String(a.id));
        if (!i) throw new ApiError('board_error', 'Agent Standup answered with an error (404); showing the last sync.');
        return { item: { ...slim(i), checkpointHeadline: i.column === 'in_progress' ? 'The slab is measured; drawing the side view.' : null } };
      }
      case 'detail': {
        const i = find(String(a.id));
        if (!i) throw new ApiError('board_error', 'Agent Standup answered with an error (404); showing the last sync.');
        return { detail: { item: { ...slim(i), body: i.column === 'completed' ? '' : BODY } } };
      }
      case 'history': {
        const rows = Array.from({ length: 25 }, (_, k) => ({ id: String(100 - k), ts: new Date(Date.now() - k * 3_600_000).toISOString(), type: k % 3 === 0 ? 'checkpoint' : 'state_changed', headline: k % 3 === 0 ? `Checkpoint ${25 - k}` : null, body: k % 3 === 0 ? 'Progress noted.' : null }));
        const { part, next } = page(rows, limit, a.cursor as string | undefined);
        return { entries: part, total: rows.length, nextCursor: next };
      }
      case 'artifacts': {
        const rows = [{ id: 'ar1', kind: 'review', verdict: 'lgtm', ref: 'https://github.com/example/garden/pull/12', createdAt: new Date().toISOString(), body: 'Looks right.', bodyTruncated: true }];
        return { artifacts: rows, total: rows.length, nextCursor: null };
      }
      case 'loops': {
        const rows = ['Draw it to scale', 'List the timber', 'Check the height rule'].map((text, n) => ({ loopId: `lp${n}`, kind: 'work', status: 'open', openedAt: new Date().toISOString(), text, textTruncated: n === 2 }));
        return { loops: rows, total: rows.length, nextCursor: null };
      }
      case 'loop':
        return { loopId: String(a.loopId), text: 'Check the height rule: 2.5 metres within two metres of the fence.' };
      case 'search': {
        const q = String(a.query).toLowerCase();
        return { matches: all.filter((i) => i.title.toLowerCase().includes(q)).slice(0, limit).map(slim) };
      }
    }
    throw new ApiError('bad_args', 'That Agent Standup request was not sent.');
  };

  const handler: FakeOpHandler = (op, a) => {
    if (op === 'board_cancel') return { cancelled: false };
    if (op === 'board_read') return { action: a.action, data: read(a) };
    throw new ApiError('refused', 'This operation is not available here.');
  };
  return { prefixes: ['board_read', 'board_cancel'], handler };
}
