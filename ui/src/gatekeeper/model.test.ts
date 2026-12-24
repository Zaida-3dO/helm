import assert from 'node:assert/strict';
import { test } from 'node:test';
import type { GateAsk } from './types.ts';
import {
  agoText,
  askIdOfRow,
  barNote,
  canChangeAnswer,
  canReview,
  changeToSend,
  channelLabel,
  decisionOptions,
  decisionStatus,
  detailRows,
  frequencyLabel,
  gateLine,
  reviewLabel,
  reviewParts,
  stateLabel,
  stopCheckLine,
  stopClass,
  stopKindLabel,
  tookText,
  verdictLabel,
} from './model.ts';

const T = 1_763_000_000_000; // a fixed "now"
const MIN = 60_000;

const ask = (over: Partial<GateAsk> = {}): GateAsk => ({
  id: 'a1',
  profileId: 'p',
  chatId: 'c1',
  chatTitle: 'Notes app cleanup',
  channel: 'question',
  requestRef: 'r1',
  askedAt: T - 2 * 60 * MIN,
  question: 'Which export format?',
  verdict: 'decided',
  state: 'open',
  review: 'pending',
  ...over,
});

test('the review list and card lines: wording per verdict, state, channel and mark', () => {
  for (const [got, want] of [
    [agoText(T, T - 30_000), 'just now'],
    [agoText(T, T - 5 * MIN), '5 min ago'],
    [agoText(T, T - 2 * 60 * MIN), '2 h ago'],
    [agoText(T, T - 9 * 24 * 60 * MIN), '9 d ago'],
    [agoText(T, T - 1000), 'just now'], // a small clock skew reads as just now, never negative
  ] as const)
    assert.equal(got, want);
  assert.equal(tookText(2100), '2.1 s');
  assert.equal(tookText(450), '450 ms');
  assert.equal(tookText(null), null);
  assert.equal(tookText(undefined), null);

  assert.equal(gateLine('checking'), 'Checking whether this needs you…');
  assert.equal(gateLine('failed'), "Helm couldn't check this one.");
  assert.equal(gateLine('failed', 'The judgement ran out of time.'), 'The judgement ran out of time.');
  assert.equal(gateLine('failed', '   '), "Helm couldn't check this one.");
  assert.equal(gateLine('escalated'), null);
  assert.equal(gateLine('decided'), null);

  for (const [got, want] of [
    [verdictLabel('checking'), 'Checking'],
    [verdictLabel('decided'), 'Decided for you'],
    [verdictLabel('escalated'), 'Asked you'],
    [verdictLabel('failed'), "Couldn't check"],
    [verdictLabel('passed'), 'Left for you'],
    [channelLabel('telegram_ask'), 'Telegram ask'],
    [channelLabel('board_pick'), 'Board pick'],
    [channelLabel('plan'), 'Plan'],
    [stateLabel('parked'), 'Waiting for your answer'],
    [stateLabel('kept'), 'You left it'],
    [stateLabel('vetoed'), 'You changed the answer'],
    [stateLabel('open'), null],
    [reviewLabel('fine'), 'Fine'],
    [reviewLabel('should_have_asked'), 'Should have asked me'],
    [reviewLabel('didnt_need_me'), "Didn't need me"],
    [reviewLabel('pending'), null],
    [frequencyLabel('less'), 'Less'],
    [frequencyLabel('balanced'), 'Balanced'],
    [frequencyLabel('more'), 'More'],
    [channelLabel('stop'), 'Stop'],
    [stopCheckLine(), 'Checking whether this stop needs you…'],
    [stopKindLabel('stopBlocker'), 'Blocker'],
    [stopKindLabel('stopLimit'), 'Plan limit'],
    [stopKindLabel('stopFailure'), 'Failure'],
    [stopKindLabel('stopAsked'), 'Stopped to ask'],
    [stopKindLabel('gatekeeper'), null],
    [stopClass('stopBlocker'), 'blocker'],
    [stopClass('stopLimit'), 'limit'],
    [stopClass('stopFailure'), 'failure'],
    [stopClass('stopAsked'), 'asked'],
  ] as const)
    assert.equal(got, want);

  for (const [choice, reason, answer, why] of [
    ['CSV', 'it opens in a spreadsheet', 'CSV', 'It opens in a spreadsheet.'],
    ['CSV (Recommended)', 'It only stops the files moving..', 'CSV', 'It only stops the files moving.'],
    ['CSV', 'iOS opens it!', 'CSV', 'iOS opens it!'], // a name keeps its own capitals
    ['CSV', 'export.csv is already there', 'CSV', 'export.csv is already there.'], // so does a file
    ['CSV', 'the rest can wait...', 'CSV', 'The rest can wait...'],
    ['CSV', '  ', 'CSV', null],
    [undefined, undefined, 'An answer', null],
  ] as const)
    assert.deepEqual(reviewParts(ask({ choice, reason })), { question: 'Which export format?', answer, reason: why }, `reviewParts ${reason}`);

  assert.equal(barNote({ askFrequency: 'balanced', bar: 0.75 }), 'Helm answers safe questions when it is at least 75% sure.');
  assert.match(barNote({ askFrequency: 'less', bar: 0.6 }), /comes to you rarely/);
  assert.match(barNote({ askFrequency: 'more', bar: 0.9 }), /comes to you more often/);
});

test('what stands on a row: marks on decided and answered-asked rows only while pending; Change answer on any unsettled decided row, marked or not', () => {
  for (const [a, review, change] of [
    [ask(), true, true],
    [ask({ review: 'fine' }), false, true], // a mark judges the decision; it never locks the answer
    [ask({ review: 'should_have_asked' }), false, true],
    [ask({ state: 'kept' }), true, true], // a kept row still accepts a mark or a change
    [ask({ state: 'vetoed' }), false, false],
    [ask({ verdict: 'escalated', state: 'answered' }), true, false], // "didn't need me" marks an answered ask
    [ask({ verdict: 'failed' }), false, false],
    [ask({ verdict: 'passed' }), false, false],
    [ask({ verdict: 'decided', state: 'answered' }), false, false],
  ] as const) {
    assert.equal(canReview(a), review, `canReview ${a.verdict}/${a.state}/${a.review}`);
    assert.equal(canChangeAnswer(a), change, `canChangeAnswer ${a.verdict}/${a.state}/${a.review}`);
  }
});

test('the decision card under a transcript row: the record it names, its options, what Send sends and its status line', () => {
  for (const [key, want] of [
    ['c:abc', 'abc'],
    ['m:1', null], // a row that names no record
    ['row-3', null],
    ['c:', null],
    [undefined, null],
  ] as const)
    assert.equal(askIdOfRow(key), want, `askIdOfRow ${key}`);

  const card = { options: ['A', 'B (Recommended)'], optionDescriptions: ['the quick one', 'the safe one'], allowOther: true };
  const opts = decisionOptions(ask({ choice: 'B (Recommended)', card }));
  assert.equal(opts.length, 2);
  assert.deepEqual(opts[0], { option: 'A', label: 'A', desc: 'the quick one', recommended: false, helm: false, yours: false });
  assert.deepEqual(opts[1], { option: 'B (Recommended)', label: 'B', desc: 'the safe one', recommended: true, helm: true, yours: false });
  // No card: the one answer Helm picked stands alone. No choice at all: nothing to show.
  assert.deepEqual(decisionOptions(ask({ choice: 'CSV' })), [
    { option: 'CSV', label: 'CSV', desc: undefined, recommended: false, helm: true, yours: false },
  ]);
  assert.deepEqual(decisionOptions(ask({ choice: undefined })), []);
  // A changed answer marks the option the user picked as theirs.
  const vetoed = decisionOptions(
    ask({ choice: 'A', state: 'vetoed', answer: 'B', card: { options: ['A', 'B'], optionDescriptions: [], allowOther: true } }),
  );
  assert.deepEqual(vetoed[0], { option: 'A', label: 'A', desc: undefined, recommended: false, helm: true, yours: false });
  assert.deepEqual(vetoed[1], { option: 'B', label: 'B', desc: undefined, recommended: false, helm: false, yours: true });

  const row = ask({ choice: 'A' });
  assert.equal(changeToSend(row, 'A', ''), null, "sending the answer Helm gave is not a change");
  assert.equal(changeToSend(row, null, '   '), null, "nothing picked and nothing typed sends nothing");
  assert.equal(changeToSend(row, 'B', ''), 'B', "the picked option sends");
  assert.equal(changeToSend(row, 'B', '  my own  '), 'my own', "typed text wins over the pick, trimmed");

  assert.equal(decisionStatus(ask({ state: 'vetoed', answer: 'Keep it' })), 'You changed this to «Keep it».');
  assert.equal(
    decisionStatus(ask({ state: 'vetoed', answer: 'Keep it', answerNote: 'the old name links from other notes' })),
    'You changed this to «Keep it», because the old name links from other notes.',
  );
  assert.equal(decisionStatus(ask({ verdict: 'failed', state: 'withdrawn' })), 'This answer can no longer be changed.');
  assert.equal(decisionStatus(ask()), null, "an answer still standing and changeable says nothing");
});

test('the History detail lists only the facts that are there, in reading order', () => {
  const rows = detailRows(
    ask({
      tookMs: 2100,
      model: 'sonnet',
      confidence: 0.9,
      risk: 'low',
      reason: 'it opens in a spreadsheet',
      choice: 'CSV',
      answer: 'No, use JSON',
      answeredVia: 'helm',
      review: 'should_have_asked',
      reviewNote: 'I read these in a text editor',
    }),
  );
  const labels = rows.map((r) => r.label);
  assert.deepEqual(labels, ['Asked', 'Judged in', 'Judged by', 'Confidence', 'Risk', 'Because', 'Chose', 'Answer', 'Answered', 'Your mark']);
  assert.equal(rows.find((r) => r.label === 'Confidence')!.value, '90%');
  assert.equal(rows.find((r) => r.label === 'Risk')!.value, 'Low');
  assert.equal(rows.find((r) => r.label === 'Chose')!.value, '«CSV»');
  assert.equal(rows.find((r) => r.label === 'Answered')!.value, 'From Helm');
  assert.equal(rows.find((r) => r.label === 'Your mark')!.value, 'Should have asked me — I read these in a text editor');

  const bare = detailRows(ask({ tookMs: null }));
  assert.deepEqual(
    bare.map((r) => r.label),
    ['Asked'],
  );
  const parked = detailRows(ask({ verdict: 'escalated', state: 'parked' }));
  assert.ok(parked.some((r) => r.label === 'Status' && r.value === 'Waiting for your answer'));
});
