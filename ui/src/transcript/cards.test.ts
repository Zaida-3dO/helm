import { test } from 'node:test';
import assert from 'node:assert/strict';
import { askedChoice, autoOpenPicks, boardRef, cardKind, forwardRef, galleryRef, isSentCardRow, loopbackLink, mediaFacts, mediaRef, mediaStep, mediaSummary, optionForKey, optionMessage, panelRef, roundColumns, roundKey, roundProgress, roundTiles, sentRef } from './cards.ts';
import type { PictureRound } from '../api/generated/index.ts';
import type { PaidRunItem } from '../api/paid.ts';
import { stepImage } from './messageImages.ts';
import { swipeStep, wheelStep, WHEEL_COOLDOWN_MS } from './swipe.ts';
import { row } from '../dev/fixtures.ts';

const tool = (name: string, text: string, extra: Partial<Parameters<typeof row>[0]> = {}) => row({ role: 'toolResult', toolName: `mcp__helm__${name}`, text, ...extra });

test('a card exists only for a finished, well-formed call of its tool', () => {
  const gallery = tool('app_show_images', '{"galleryId":"g1","count":3}');
  const board = tool('app_offer_options', '{"boardId":"b1","next":"wait"}');
  assert.deepEqual(galleryRef(gallery), { galleryId: 'g1', count: 3 });
  assert.deepEqual(boardRef(board), { boardId: 'b1' });
  // A paid run: only the call that asked for it is its card, not one that looks at it or stops it.
  const media = (args: object, answer: object) => tool('app_make_media', JSON.stringify(answer), { details: { toolArgs: JSON.stringify(args) } });
  const asked = media({ action: 'make', title: 'Harbour' }, { runId: 'r1', state: 'waiting', priceUsd: 4.7 });
  const lateMedia = tool('app_background_result', JSON.stringify({ state: 'done', callId: 'k9', tool: 'app_make_media', result: { runId: 'r2', state: 'waiting', priceUsd: 1 } }));
  assert.deepEqual([mediaRef(asked), mediaRef(lateMedia)], [{ runId: 'r1' }, { runId: 'r2' }]);
  assert.deepEqual([cardKind(gallery), cardKind(board), cardKind(asked)], ['gallery', 'board', 'media']);
  // A gallery call that finished in the background still makes its card, from the answer in the
  // app_background_result row.
  const late = tool('app_background_result', JSON.stringify({ state: 'done', callId: 'k1', tool: 'app_show_images', result: { galleryId: 'g3', count: 4 } }));
  assert.deepEqual(galleryRef(late), { galleryId: 'g3', count: 4 });
  // The household library's show action is a gallery too, whether the merged tool or its member
  // answered it; the other actions carry no galleryId and stay ordinary rows.
  const lib = tool('app_library', '{"galleryId":"g4","count":2}');
  const libMember = tool('app_show_library_items', '{"galleryId":"g5","count":1}');
  assert.deepEqual([galleryRef(lib), galleryRef(libMember)], [{ galleryId: 'g4', count: 2 }, { galleryId: 'g5', count: 1 }]);
  const plain = [
    tool('app_background_result', JSON.stringify({ state: 'done', callId: 'k2', tool: 'app_list_chats', result: { galleryId: 'g3' } })),
    tool('app_background_result', JSON.stringify({ state: 'running', callId: 'k1', tool: 'app_show_images' })),
    tool('app_background_result', 'app_show_images failed in the background', { status: 'error' }),
    tool('app_show_images', '{"galleryId":"g1","count":3}', { status: 'streaming' }),
    tool('app_show_images', 'Refused: no pictures', { status: 'error' }),
    tool('app_show_images', '{"count":3}'),
    tool('app_library', '{"items":[],"albums":[]}'),
    media({ action: 'status', runId: 'r1' }, { runId: 'r1', state: 'making', items: [] }),
    media({ action: 'stop', runId: 'r1' }, { runId: 'r1', state: 'stopped', priceUsd: 4.7 }),
    media({ action: 'models' }, { models: [] }),
    tool('app_offer_options', 'not json'),
    tool('app_list_chats', '{"galleryId":"g1"}'),
    row({ role: 'toolResult', toolName: 'Bash', text: '{"galleryId":"g1"}' }),
    row({ role: 'assistant', text: '1. Red\n2. Blue' }),
  ];
  assert.deepEqual(plain.map(cardKind), plain.map(() => null));
});

test('a paid run says what it waits for, how far it is and what it came to', () => {
  const item = (state: PaidRunItem['state'], priceUsd = 1): PaidRunItem => ({ index: 0, kind: 'video', modelName: 'Kling 4', prompt: '', resolution: '1080p', priceUsd, state });
  for (const [state, items, line, price] of [
    ['waiting', [item('waiting'), item('waiting')], 'Waits for your yes', 9],
    ['declined', [item('waiting')], 'Not approved, so nothing was made or charged', null],
    ['making', [item('ready'), item('making')], '1 of 2 ready', 9],
    ['making', [item('making')], '', 9],
    ['done', [item('ready', 2), item('ready', 3)], '', 5],
    // One that failed costs nothing, so the sum is what was made.
    ['done', [item('ready', 2), item('failed', 3)], '1 of 2 made', 2],
    ['done', [item('failed')], '', null],
    // What had begun may still be charged: no sum is claimed.
    ['stopped', [item('ready'), item('stopped')], 'Stopped · 1 of 2 made', null],
  ] as const) assert.deepEqual(mediaSummary({ state, priceUsd: 9, items: [...items] }), { line, price }, `${state} ${line}`);
  assert.equal(mediaFacts({ modelName: 'Kling 4', seconds: 5, resolution: '1080p' }), 'Kling 4 · 5 s · 1080p');
  assert.equal(mediaFacts({ modelName: 'Seedream 5.5', resolution: '2K' }), 'Seedream 5.5 · 2K');
  assert.deepEqual([mediaStep('queued', '3s'), mediaStep('making', '1m 20s'), mediaStep('making', null)], ['In the queue', 'Making · 1m 20s', 'Making']);
});

test('a finished app_send_message is the message it sent, naming its target; an unfinished or odd call is not', () => {
  const args = JSON.stringify({ chatId: 'aaaa1111', message: 'Board tidy-up done.\n\nThe rows match reality now.', mode: 'steer', kind: 'completed' });
  const local = tool('app_send_message', JSON.stringify({ delivered: true, mode: 'steer', kind: 'completed', chatId: 'aaaa1111', link: 'helm://chats/aaaa1111', title: 'Coordinator' }), { details: { toolArgs: args } });
  assert.deepEqual(sentRef(local), { chatId: 'aaaa1111', title: 'Coordinator', text: 'Board tidy-up done.\n\nThe rows match reality now.' });
  assert.equal(isSentCardRow(local), true);
  // An answer from another PC sometimes carries no title.
  const mirror = tool('app_send_message', JSON.stringify({ delivered: true, mode: 'steer', chatId: 'aaaa1111', link: 'helm://chats/aaaa1111', title: '' }), { details: { toolArgs: args } });
  assert.deepEqual(sentRef(mirror), { chatId: 'aaaa1111', title: 'Another chat', text: 'Board tidy-up done.\n\nThe rows match reality now.' });
  // A held send is still a sent message as far as this side wrote it.
  const held = tool('app_send_message', JSON.stringify({ delivered: false, mode: 'steer', kind: 'update', chatId: 'aaaa1111', link: 'l', title: 'T', held: 'a GPU hold runs' }), { details: { toolArgs: args } });
  assert.equal(sentRef(held) !== null, true);
  const none = [
    // Running or failed calls stay ordinary tool rows.
    tool('app_send_message', JSON.stringify({ delivered: true, chatId: 'aaaa1111' }), { status: 'streaming', details: { toolArgs: args } }),
    tool('app_send_message', 'Refused: that chat is archived.', { details: { isError: true, toolArgs: args } }),
    // No target in the answer, or no answer to read at all.
    tool('app_send_message', JSON.stringify({ delivered: true, title: 'Coordinator' }), { details: { toolArgs: args } }),
    tool('app_send_message', 'ok'),
    // Another tool's shape is not this card.
    tool('app_list_chats', JSON.stringify({ chatId: 'aaaa1111', title: 'Coordinator' })),
    row({ role: 'toolResult', toolName: 'Bash', text: '{"chatId":"aaaa1111"}' }),
  ];
  assert.deepEqual(none.map(sentRef), none.map(() => null));
});

test('a choice goes out as "<question>: <choice>", with a picked tile\'s detail, and number keys pick tiles', () => {
  const board = {
    question: ' Which colour? ',
    options: [
      { index: 0, label: 'Red', detail: 'warm', hasImage: false },
      { index: 1, label: 'Blue', detail: null, hasImage: true },
    ],
  };
  assert.equal(optionMessage(board, ['Red']), 'Which colour?: Red (warm)');
  assert.equal(optionMessage(board, ['Blue', 'Red']), 'Which colour?: Blue, Red (warm)');
  assert.equal(optionMessage(board, [], ' teal, please '), 'Which colour?: teal, please');
  assert.deepEqual(['1', '2', '3', '0', 'a', '10'].map((k) => optionForKey(k, 2)), [0, 1, null, null, null, null]);
});

test('a drag or a touchpad scroll steps once, and mostly-vertical movement does not', () => {
  assert.deepEqual([-80, 80, -30, 80, -80].map((dx, i) => swipeStep(dx, [0, 10, 0, 0, 90][i]!)), [1, -1, 0, -1, 0]);
  assert.equal(wheelStep(60, 4, 1000, -Infinity), 1);
  assert.equal(wheelStep(-60, 4, 1000, -Infinity), -1);
  assert.equal(wheelStep(8, 0, 1000, -Infinity), 0);
  assert.equal(wheelStep(4, 60, 1000, -Infinity), 0);
  // One flick is one step: the rest of its scroll events arrive inside the cool-down.
  assert.equal(wheelStep(60, 0, 1000 + WHEEL_COOLDOWN_MS - 1, 1000), 0);
  assert.equal(wheelStep(60, 0, 1000 + WHEEL_COOLDOWN_MS, 1000), 1);
  assert.deepEqual([stepImage(0, 3, -1), stepImage(2, 3, 1)], [2, 0]);
});

test('panel and forward results are read from their JSON, and anything odd is no card', () => {
  const file = tool('app_open_panel', JSON.stringify({ opened: { kind: 'file', path: 'C:/work/site/src/app.ts', line: 12 }, link: 'helm://files/x', note: 'shown' }));
  assert.deepEqual(panelRef(file), { kind: 'file', target: { kind: 'helm', href: 'helm://files/C%3A%2Fwork%2Fsite%2Fsrc%2Fapp.ts:12' }, label: 'app.ts' });
  const page = tool('app_open_panel', JSON.stringify({ opened: { kind: 'page', pageId: 'ab12', path: 'C:/p/x.html', title: 'Progress' } }));
  assert.deepEqual(panelRef(page), { kind: 'page', target: { kind: 'helm', href: 'helm://pages/ab12' }, label: 'Progress' });
  const forward = tool('app_forward_port', JSON.stringify({ forward: { port: 5173, title: 'Site preview' }, typedOn: 'Laptop', samePc: false, note: 'n' }));
  assert.deepEqual(forwardRef(forward), { port: 5173, title: 'Site preview', samePc: false, typedOn: 'Laptop' });
  assert.deepEqual(forwardRef(tool('app_forward_port', '{"forward":{"port":3000},"typedOn":null,"samePc":true}')), { port: 3000, title: '', samePc: true, typedOn: null });
  const junk = [
    tool('app_open_panel', JSON.stringify({ opened: { kind: 'file', path: String.raw`\\host\share\x.ts` } })),
    tool('app_open_panel', JSON.stringify({ opened: { kind: 'file', path: 'C:x.ts' } })),
    tool('app_open_panel', JSON.stringify({ opened: { kind: 'file', path: `C:/a${String.fromCharCode(0)}b` } })),
    tool('app_open_panel', JSON.stringify({ opened: { kind: 'page', pageId: '../x' } })),
    tool('app_open_panel', JSON.stringify({ opened: { kind: 'chat', chatId: 'c2' } })),
    tool('app_open_panel', JSON.stringify({ link: 'helm://pages/ab12' })),
    tool('app_open_panel', 'Refused: that file is outside the project'),
    tool('app_open_panel', JSON.stringify({ opened: { kind: 'file', path: 'C:/a.ts' } }), { status: 'streaming' }),
    tool('app_list_pages', JSON.stringify({ opened: { kind: 'page', pageId: 'ab12' } })),
    tool('app_forward_port', '{"forward":{"port":0}}'),
    tool('app_forward_port', '{"forward":{"port":"5173"}}'),
    tool('app_forward_port', '{"forward":{"port":70000}}'),
    tool('app_forward_port', '{"port":5173}'),
    row({ role: 'toolResult', toolName: 'Bash', text: '{"forward":{"port":5173}}' }),
  ];
  assert.deepEqual(junk.map((r) => panelRef(r) ?? forwardRef(r)), junk.map(() => null));
});

test('only rows newer than the last full read act, once each: one panel per batch and every offered port', () => {
  const open = (id: number, path: string) => tool('app_open_panel', JSON.stringify({ opened: { kind: 'file', path } }), { id });
  const fwd = (id: number, port: number, samePc = false) => tool('app_forward_port', JSON.stringify({ forward: { port }, typedOn: 'Laptop', samePc }), { id });
  const done = new Set<number>();
  const picks = (rows: Parameters<typeof autoOpenPicks>[0], remote = true, after = 10) => {
    const p = autoOpenPicks(rows, { after, done, remote });
    return [p.panel?.rowId ?? null, p.forwards.length ? p.forwards.map((f) => f.rowId).join('+') : null];
  };
  // History (at or before the last full read) never acts, and is not marked either.
  assert.deepEqual(picks([open(9, 'C:/a.ts'), fwd(10, 5173)]), [null, null]);
  // A live batch acts on its last panel and on every port offered; earlier panels are spent.
  assert.deepEqual(picks([open(11, 'C:/a.ts'), open(12, 'C:/b.ts'), fwd(13, 5173), fwd(14, 3000)]), [12, '13+14']);
  // The same rows again (a later revision of them) never act twice.
  assert.deepEqual(picks([open(11, 'C:/a.ts'), open(12, 'C:/b.ts'), fwd(14, 3000)]), [null, null]);
  assert.deepEqual([...done].sort((a, b) => a - b), [11, 12, 13, 14]);
  // A forward needs a chat on another PC, and a person who is not at that PC already.
  assert.deepEqual(picks([fwd(15, 8080)], false), [null, null]);
  assert.deepEqual(picks([fwd(16, 8080, true)]), [null, null]);
  // One port offered twice is forwarded once.
  assert.deepEqual(picks([fwd(17, 8080), fwd(21, 8080), open(18, 'C:/c.ts')]), [18, '21']);
  // A running call or another row is not a pick and is not spent, so it can act once it finishes.
  const running = tool('app_open_panel', JSON.stringify({ opened: { kind: 'file', path: 'C:/d.ts' } }), { id: 19, status: 'streaming' });
  assert.deepEqual(picks([running, row({ id: 20, role: 'assistant', text: 'helm://pages/ab12' })]), [null, null]);
  assert.equal(done.has(19), false);
  assert.deepEqual(picks([{ ...running, status: 'complete' }]), [19, null]);
});

test('a localhost link is recognised and put back on the forwarded port', () => {
  const at = (href: string) => {
    const l = loopbackLink({ kind: 'url', href });
    return l && [l.port, l.rebase(6000)];
  };
  assert.deepEqual(at('http://localhost:5173/admin?x=1#y'), [5173, 'http://127.0.0.1:6000/admin?x=1#y']);
  assert.deepEqual(at('https://127.0.0.1/'), [443, 'https://127.0.0.1:6000/']);
  assert.deepEqual(['http://example.com:5173/', 'http://localhost.example.com/', 'file:///C:/a', 'nonsense'].map(at), [null, null, null, null]);
});

test('a picture round draws one tile per planned picture: landed, being made, or never made', () => {
  const stored = (index: number, caption = 'a red fox') => ({ index, name: `p${index}.png`, caption, mime: 'image/png', width: 1024, height: 1024 });
  const round = (ready: number, state: PictureRound['state']): PictureRound => ({
    prompt: ' a red fox ',
    count: 4,
    size: { width: 1024, height: 1024 },
    seeds: [11, 22, 33, 44],
    files: Array.from({ length: ready }, (_, i) => `f${i}.png`),
    slots: [11, 22, 33, 44].map((seed, index) => ({ index, seed, state: index < ready ? ('ready' as const) : state === 'making' ? ('waiting' as const) : ('missing' as const) })),
    state,
  });
  const states = (r: PictureRound, count: number) => roundTiles(r, { images: Array.from({ length: count }, (_, i) => stored(i)), count: 4 }).map((t) => t.state);
  // Nothing stored yet is a round making its first picture, not a lost gallery.
  assert.deepEqual(states(round(0, 'making'), 0), ['waiting', 'waiting', 'waiting', 'waiting']);
  assert.deepEqual(states(round(1, 'making'), 1), ['ready', 'waiting', 'waiting', 'waiting']);
  assert.deepEqual(states(round(4, 'done'), 4), ['ready', 'ready', 'ready', 'ready']);
  // A stopped or failed round leaves no spinner behind, and no empty boxes: only the pictures made are drawn.
  assert.deepEqual(states(round(2, 'stopped'), 2), ['ready', 'ready']);
  assert.deepEqual(states(round(0, 'failed'), 0), []);
  // What a screen reader hears while it is made, and the note under a round that ended short.
  const said = (r: PictureRound, n: number) => roundProgress(r, roundTiles(r, { images: Array.from({ length: n }, (_, i) => stored(i)), count: 4 }));
  assert.equal(said(round(2, 'making'), 2).live, '2 of 4 pictures ready');
  assert.deepEqual([said(round(2, 'making'), 2).short, said(round(4, 'done'), 4).short, said(round(1, 'stopped'), 1).short], [null, null, '1 of 4 pictures made']);
  assert.equal(said(round(1, 'stopped'), 1).live, '1 picture ready');
  // Hover text: the prompt, then the seed and size; no caption line is drawn from the stored caption.
  const tiles = roundTiles(round(1, 'making'), { images: [stored(0)], count: 4 });
  assert.equal(tiles[0]!.tip, 'a red fox\nSeed 11 · 1024×1024');
  assert.equal(tiles[1]!.image, undefined);
  // A row from before rounds were tracked has no plan: only the stored pictures, the old caption as hover text.
  const old: PictureRound = { prompt: 'a cat', count: 0, seeds: [], files: ['a.png'], slots: [] };
  const oldTiles = roundTiles(old, { images: [stored(0, 'seed 7 · 1024×1024')] });
  assert.deepEqual(oldTiles.map((t) => [t.state, t.tip]), [['ready', 'a cat\nseed 7 · 1024×1024']]);
  // The card re-reads the gallery when a picture lands or the round ends, and not otherwise.
  assert.notEqual(roundKey(round(1, 'making')), roundKey(round(2, 'making')));
  assert.notEqual(roundKey(round(4, 'making')), roundKey(round(4, 'done')));
  assert.equal(roundKey(round(2, 'making')), roundKey(round(2, 'making')));
  assert.equal(roundKey(undefined), '');
  assert.deepEqual([1, 2, 3, 4, 5, 6].map(roundColumns), [1, 2, 3, 2, 3, 3]);
});

test('a popup answer marks the options it names, and anything else is the person\'s own words', () => {
  const options = [{ label: 'Red' }, { label: 'Blue' }];
  const rows: [boolean, string | undefined, { picked: string[]; typed?: string }][] = [
    [false, 'Red', { picked: ['Red'] }],
    [true, 'Red, Blue', { picked: ['Red', 'Blue'] }],
    [false, 'Red, Blue', { picked: [], typed: 'Red, Blue' }],
    [true, 'Red, but darker', { picked: [], typed: 'Red, but darker' }],
    [false, undefined, { picked: [] }],
  ];
  for (const [multiSelect, answer, want] of rows) assert.deepEqual(askedChoice({ question: 'Which?', multiSelect, options, answer }), want);
});
