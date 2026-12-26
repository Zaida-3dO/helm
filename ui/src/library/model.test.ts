import { test } from 'node:test';
import assert from 'node:assert/strict';
import type { LibraryItem } from './api.ts';
import {
  ALL_ALBUMS,
  DEFAULT_FILTER,
  FROM_CHATS,
  INBOX,
  NO_SELECTION,
  badgeText,
  blockedText,
  choose,
  drawnOrder,
  emptyWords,
  expiryMark,
  fileBadge,
  formatBytes,
  gridStep,
  groupByMonth,
  inboxRule,
  listArgs,
  personChoices,
  pruneSelection,
  showsGrid,
  sortAlbums,
  sourceText,
  stepSelect,
  wantsPreview,
  type Selection,
} from './model.ts';

const at = (y: number, m: number, d: number, h = 12) => new Date(y, m - 1, d, h).getTime();
const NOW = at(2026, 12, 23, 15);

function item(id: string, createdAt: string | number, extra: Partial<LibraryItem> = {}): LibraryItem {
  return {
    id,
    name: `${id}.jpg`,
    caption: '',
    albums: [],
    owner: { personId: 1, name: 'Sam' },
    mine: true,
    scope: 'everyone',
    mime: 'image/jpeg',
    size: 1,
    createdAt,
    source: { kind: 'phone', label: '' },
    local: false,
    readable: true,
    ...extra,
  };
}

const ORDER = ['a', 'b', 'c', 'd', 'e'];
const sel = (ids: string[], anchor: string | null, focus = anchor): Selection => ({ ids, anchor, focus });
// Two rows of three 100 px tiles, then a month heading, then one row of two.
const RECTS = [0, 1, 2, 3, 4, 5, 6, 7].map((i) => (i < 6 ? { x: (i % 3) * 110, y: Math.floor(i / 3) * 110, width: 100, height: 100 } : { x: (i - 6) * 110, y: 260, width: 100, height: 100 }));

test('the Library model: months, expiry, selection, the grid keys, filters and words', () => {
  const items = [
    item('old', new Date(at(2025, 3, 2)).toISOString()),
    item('today2', at(2026, 12, 23, 9)),
    item('yest', new Date(at(2026, 12, 22, 20)).toISOString()),
    item('today1', new Date(at(2026, 12, 23, 14)).toISOString()),
    item('mon', at(2026, 12, 21)),
    item('dec1', at(2026, 12, 1)),
    item('notime', 'not a date'),
  ];
  const groups = groupByMonth(items, NOW, 'en-GB');

  const rows: [string, unknown, unknown][] = [
    // Months: newest first, one group per local month, with the year only when it is another one,
    // unreadable times last.
    ['month labels', groups.map((g) => g.label), ['December', 'March 2025', 'Earlier']],
    ['month members, newest first', groups.map((g) => g.items.map((i) => i.id).join(',')), ['today1,today2,yest,mon,dec1', 'old', 'notime']],
    ['drawn order follows the groups', drawnOrder(groups), ['today1', 'today2', 'yest', 'mon', 'dec1', 'old', 'notime']],
    ['month key is the local month', groups[0]!.key, '2026-12'],

    // Expiry: calendar days, only within five; past due reads as today; none without a time.
    ['expires later today', expiryMark(new Date(at(2026, 12, 23, 23)).toISOString(), NOW), { short: 'Today', long: 'Removed today', days: 0 }],
    ['expires tomorrow, even 1 h away past midnight', expiryMark(at(2026, 12, 24, 0) + 3_600_000, NOW)?.long, 'Removed tomorrow'],
    ['expires in 5 days', expiryMark(at(2026, 12, 28, 8), NOW)?.long, 'Removed in 5 days'],
    ['6 days away: no mark yet', expiryMark(at(2026, 12, 29, 8), NOW), null],
    ['already past: today', expiryMark(at(2026, 12, 20), NOW)?.short, 'Today'],
    ['no expiry', expiryMark(undefined, NOW), null],

    // Choosing: a tick adds or removes, Shift adds the run from the anchor (kept); the arrow keys
    // only move, and with Shift choose the run.
    ['the first tick', choose(NO_SELECTION, ORDER, 'c', false), sel(['c'], 'c')],
    ['a tick adds, in drawn order', choose(sel(['d'], 'd'), ORDER, 'b', false), sel(['b', 'd'], 'b')],
    ['a tick removes', choose(sel(['b', 'd'], 'b'), ORDER, 'd', false), sel(['b'], 'd')],
    ['a run backwards keeps the anchor', choose(sel(['d'], 'd'), ORDER, 'b', true), sel(['b', 'c', 'd'], 'd', 'b')],
    ['a run adds to what was chosen', choose(sel(['a'], 'c'), ORDER, 'e', true), sel(['a', 'c', 'd', 'e'], 'c', 'e')],
    ['a run with no anchor is just it', choose(NO_SELECTION, ORDER, 'b', true), sel(['b'], 'b')],
    ['the arrows leave what is chosen', stepSelect(sel(['a', 'b'], 'a', 'b'), ORDER, 'c', false), sel(['a', 'b'], 'c')],
    ['shift+arrow extends from the anchor', stepSelect(sel(['b'], 'b'), ORDER, 'd', true), sel(['b', 'c', 'd'], 'b', 'd')],
    ['a re-read drops gone items', pruneSelection(sel(['b', 'x', 'd'], 'x', 'd'), ORDER), sel(['b', 'd'], null, 'd')],

    // The grid keys: left and right through the order, up and down to the nearest tile in the
    // nearest row (across the day heading's uneven row), staying put at the edges.
    ['right wraps to the next row', gridStep(RECTS, 2, 'ArrowRight'), 3],
    ['left stops at the start', gridStep(RECTS, 0, 'ArrowLeft'), 0],
    ['down keeps the column', gridStep(RECTS, 1, 'ArrowDown'), 4],
    ['down into a shorter row takes the nearest', gridStep(RECTS, 5, 'ArrowDown'), 7],
    ['down from the last row stays', gridStep(RECTS, 7, 'ArrowDown'), 7],
    ['up from the short row', gridStep(RECTS, 6, 'ArrowUp'), 3],
    ['home and end', [gridStep(RECTS, 4, 'Home'), gridStep(RECTS, 4, 'End')], [0, 7]],
    ['nothing focused starts at the first', gridStep(RECTS, -1, 'ArrowDown'), 0],

    // Filters: All and Everyone leave their arguments out; a person is named; the query is trimmed.
    ['default filter', listArgs(DEFAULT_FILTER), { limit: 100 }],
    ['album, query, me and a cursor', listArgs({ album: 'alb1', query: '  receipts ', person: 'me' }, 'c2'), { limit: 100, album: 'alb1', query: 'receipts', person: 'me', cursor: 'c2' }],
    ['what chats filed, and everything', [listArgs({ ...DEFAULT_FILTER, album: FROM_CHATS }), listArgs({ ...DEFAULT_FILTER, album: ALL_ALBUMS }, null, 6)], [{ limit: 100, source: 'chat' }, { limit: 6 }]],
    ['pictures show for a list or a search', [showsGrid(DEFAULT_FILTER), showsGrid({ ...DEFAULT_FILTER, query: 'x' }), showsGrid({ ...DEFAULT_FILTER, album: ALL_ALBUMS })], [false, true, true]],
    ['a named person', listArgs({ album: ALL_ALBUMS, query: '', person: 'person:Ana' }).person, 'Ana'],
    [
      'person choices: hub people and owners seen, without me, deduped and sorted',
      personChoices([{ name: 'Sam', you: true }, { name: 'ben' }], [item('x', NOW, { mine: false, owner: { personId: 2, name: 'Ana' } }), item('y', NOW, { mine: false, owner: { personId: 3, name: 'Ben' } })]).map((c) => c.value),
      ['everyone', 'me', 'person:Ana', 'person:Ben'],
    ],
    [
      'empty lists: only where files can go is there a button',
      [DEFAULT_FILTER, { ...DEFAULT_FILTER, album: 'a1' }, { ...DEFAULT_FILTER, query: 'x' }, { ...DEFAULT_FILTER, album: INBOX }].map((f) => [emptyWords(f).title, emptyWords(f).adds ?? false]),
      [
        ['No pictures here yet', true],
        ['No pictures here yet', true],
        ['Nothing matches', false],
        ['Nothing from your phone', false],
      ],
    ],

    // Words and states.
    ['no hub', blockedText({ configured: false, reachable: false, peerAccess: false, seq: 0, unseen: 0 }, true), 'Your pictures and files are kept on a hub, and this computer has none yet.'],
    ['no library on this host', blockedText(null, false), 'Your pictures and files are kept on a hub, and this computer has none yet.'],
    ['no household access', blockedText({ configured: true, reachable: true, peerAccess: false, seq: 0, unseen: 0 }, true)?.startsWith("This computer's hub access"), true],
    ['hub away still shows', blockedText({ configured: true, reachable: false, peerAccess: true, seq: 0, unseen: 0 }, true), null],
    ['inbox rule', [inboxRule(30), inboxRule(1), inboxRule(0), inboxRule(undefined)], ['Kept 30 days unless filed in an album', 'Kept 1 day unless filed in an album', 'Kept until removed', null]],
    ['albums: inbox first, then by name', sortAlbums([{ name: 'b', builtin: null }, { name: 'inbox', builtin: 'inbox' }, { name: 'A', builtin: null }]).map((a) => a.name), ['inbox', 'A', 'b']],
    ['sources', [sourceText({ kind: 'phone', label: 'x' }), sourceText({ kind: 'pc', label: 'Desk' }), sourceText({ kind: 'chat', label: 'Taxes' })], ['Phone', 'Desk', 'Chat: Taxes']],
    ['file badges', [fileBadge('report.pdf', 'application/pdf'), fileBadge('notes', 'text/plain'), fileBadge('blob', 'application/octet-stream')], ['PDF', 'PLAIN', 'FILE']],
    ['previews asked for', [wantsPreview({ mime: 'video/mp4' }), wantsPreview({ mime: 'text/plain' }), wantsPreview({ mime: 'image/png', preview: false })], [true, false, false]],
    ['bytes', [formatBytes(812), formatBytes(49_152), formatBytes(2.4 * 1024 ** 2), formatBytes(20 * 1024 ** 3)], ['812 bytes', '48 KB', '2.4 MB', '20.0 GB']],
    ['badge', [badgeText(0), badgeText(3), badgeText(140)], [null, '3', '99+']],
  ];
  for (const [name, got, want] of rows) assert.deepEqual(got, want, name);
});
