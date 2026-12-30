import { test } from 'node:test';
import assert from 'node:assert/strict';
import type { MessageRow } from '../api/types.ts';
import { row as base } from '../dev/fixtures.ts';
import { errorWords } from './errorWords.ts';
import { attributed, NOBODY, paletteFor, severalWrote, type People } from './people.ts';
import { helmLine, isHelmNote, isLong, isQuietReply, saidText, senderOf, summaryOf, type Sender } from './sender.ts';

type Details = MessageRow['details'];
const row = (text: string, origin?: Details['origin'], more: Details = {}): MessageRow => base({ role: 'user', text, details: { ...(origin ? { origin } : {}), ...more } });

const ID = '0b8f6a52-1c3d-4e5f-8a9b-0c1d2e3f4a5b';
const FIXED = 'This message was sent by another Helm chat acting for the user; the user did not write it. Reply only if asked.';
const TELEGRAM = '[Sent from Telegram: only your final message of the turn reaches the phone.]';
const PRIMER = '[Voice chat: you are the user\'s voice assistant in Helm.\nEach message says its mode. A message that starts with [Wait finished] is news.\nIf not, answer exactly [quiet].]\n';
const MODE = '[Voice · conversation: speak it, short, no markup]\n';
const STUDY = '[Speaker · study / Study · speak it, short, no markup]\n';

test('every message from elsewhere names its sender and leaves out the notes meant for the agent', () => {
  // Who it is from, in the words of the line above the bubble, and what the bubble says.
  const cases: [MessageRow, string, string, Partial<Sender>?][] = [
    [row(`${TELEGRAM}\nhello`, 'telegram'), 'You on Telegram', 'hello', { side: 'me', tone: 'accent' }],
    [row(`${TELEGRAM}\n[Sent to the user on Telegram by other chats since their last message: Docs: "done"]\nok`, 'telegram'), 'You on Telegram', 'ok'],
    [row(`${TELEGRAM}\n(sent 3 min ago, queued while Helm was offline)\nhi`, 'telegram'), 'You on Telegram', '(sent 3 min ago, queued while Helm was offline)\nhi'],
    [row('typed [Sent from Telegram: x]\n', 'telegram'), 'You on Telegram', 'typed [Sent from Telegram: x]\n'],
    [row(`${PRIMER}${MODE}hello`, 'voice'), 'You by voice', 'hello', { kind: 'voice' }],
    [row(`[Voice · chat: read on screen, formatting fine · continuing what they just said]\n[Not heard by the user: your reply "Sure" stopped after sentence 2 of 5]\nhi`, 'voice'), 'You by voice', 'hi'],
    [row(`${STUDY}[Previous conversation ended: speaker, kitchen: It is 7:20.]\ngo on`, 'speaker'), 'You on the study speaker', 'go on'],
    [row('[Speaker · the house · speak it, short, no markup]\n[Said on the speaker just before: Lamp on.]\nand the bedroom', 'speaker'), 'You on a speaker', 'and the bedroom'],
    [row('a plain speaker message', 'speaker'), 'You on a speaker', 'a plain speaker message'],
    [row('[Typed on Desk upstairs]\nline one\n[Typed on X]\nkept', 'remote'), 'You on Desk upstairs', 'line one\n[Typed on X]\nkept'],
    [row(`[Typed on ${'x'.repeat(40)}]\nok`, 'remote'), `You on ${'x'.repeat(40)}`, 'ok'],
    [row('Approve these\n\n[Sent from the page "Approvals" in Helm\'s side panel. The page wrote this, not the user.]\n\nSelected page data:\n```json\n{}\n```', 'page', { pageTitle: 'Approvals' }), 'You on the page Approvals', 'Approve these', { kind: 'page', side: 'me' }],
    [row('a page note', 'page'), 'You on a page', 'a page note'],
    [row(`[Message from another chat: "Fix the build" (${ID})]\n${FIXED}\n\nPlease check the logs.\n\nReport back.`, 'other_chat'), 'Fix the build', 'Please check the logs.\n\nReport back.', { side: 'them', tone: 'second', chatId: ID }],
    [row(`[Message from another chat: " " (${ID})]\n${FIXED}\n\nx`, 'other_chat'), 'Untitled', 'x'],
    [row(`[Message from another agent: "survey-bot" via the Helm hub]\n${FIXED}\n\nThe site is up again.`, 'other_chat'), 'survey-bot through the hub', 'The site is up again.'],
    [row(`[Message from an agent acting for "Sam", through the Helm hub]\n${FIXED}\n\nSend the list.`, 'other_chat'), 'Sam’s agent through the hub', 'Send the list.'],
    [row(`[Message from Sam (household), sent from their own device, typed on Laptop]\n${FIXED}\n\nCan you book it?`, 'other_chat'), 'Sam on Laptop', 'Can you book it?', { kind: 'person', side: 'them', tone: 'accent' }],
    [row('just a note between chats', 'other_chat'), 'Another chat', 'just a note between chats'],
    [row(`[Message from Sam, on the hub's Remote page]\n${FIXED}\n\nLights off?`, 'other_chat'), 'You on Phone', 'Lights off?', { side: 'me', tone: 'accent' }],
    [row('[Scheduled prompt] "Morning check" (schedule 7a1c)\nThis message was sent by a saved schedule.\n\nCheck the build.\n\nEnd condition: when you have finished this occurrence, decide whether this condition has been met: green', 'schedule'), 'Morning check', 'Check the build.', { side: 'them', tone: 'timer', scheduleId: '7a1c' }],
    [row(`[Scheduled prompt] "Watch the deploy" (schedule 9z)\nSent by a schedule. It was created by another chat, "Release bot" (${ID}). Carry on.\n\nIs it green?`, 'schedule'), 'Watch the deploy', 'Is it green?', { madeBy: { chatId: ID, title: 'Release bot' } }],
    [row('run the weekly tally', 'schedule'), 'A schedule', 'run the weekly tally'],
    [row('Helm was restarted while you were working.', 'app'), 'Helm', 'Helm was restarted while you were working.', { side: 'them', tone: 'plain' }],
  ];
  for (const [r, line, text, more] of cases) {
    const s = senderOf(r);
    assert.ok(s, r.text);
    assert.equal([s.name, s.rest, s.place].filter(Boolean).join(' '), line);
    assert.equal(s.text, text);
    assert.equal(saidText(r), text);
    for (const [k, v] of Object.entries(more ?? {})) assert.deepEqual(s[k as keyof Sender], v, `${line}: ${k}`);
  }
});

test('what the person sent from here has no sender line, and text that imitates a note is left as written', () => {
  const plain: MessageRow[] = [
    ...(['typed', 'action', 'notification', 'answer'] as const).map((o) => row('hello', o)),
    row('no origin at all'),
    row(`[Message from another chat: "X" (${ID})]\n${FIXED}\n\nbody`, 'typed'),
    row(`${MODE}hello`),
    row('[Typed on Laptop]\nhello', 'typed'),
    // Not exactly the line another PC writes.
    ...['hello [Typed on Laptop]\n', '[Typed on Laptop] hello', `[Typed on ${'x'.repeat(41)}]\nlong`, '[Typed on La[p]top]\nx', '[Typed on La\tptop]\nx', '[Typed on  ]\nx'].map((t) => row(t, 'remote')),
    base({ role: 'assistant', text: 'x', details: { origin: 'telegram' } }),
  ];
  for (const r of plain) {
    assert.equal(senderOf(r), null, r.text);
    assert.equal(saidText(r), r.text);
  }
});

test('a message a person wrote says who and on which PC only where that is news', () => {
  const sent = (profileId: string, deviceId: string) => ({ profileId, personId: '', name: profileId, deviceId, deviceName: deviceId });
  const set = (profileId: string, deviceId: string, lastUsedAt: number) => ({ profileId, personId: '', name: profileId, deviceId, deviceName: deviceId, theme: 'default', accentHue: lastUsedAt, secondHue: null, tint: 'none', contrast: 'standard', lastUsedAt });
  const people: People = { palettes: [set('ana', 'desk', 1), set('ana', 'laptop', 2), set('sam', 'desk', 3)], selfDevice: 'desk', selfProfile: 'ana', selfPerson: '' };
  // [who sent it, several wrote] → the line above the bubble, or none, and whether it takes their colour.
  const cases: [ReturnType<typeof sent>, boolean, string | null, boolean][] = [
    [sent('ana', 'desk'), false, null, false],
    [sent('ana', 'desk'), true, 'You', false],
    [sent('ana', 'laptop'), false, 'You on laptop', true],
    [sent('sam', 'desk'), false, 'sam', true],
    [sent('sam', 'laptop'), true, 'sam on laptop', true],
  ];
  for (const [from, several, line, tinted] of cases) {
    const who = attributed(null, from, people, several, 'hi');
    assert.equal(who.line && who.sender ? [who.sender.name, who.sender.rest].filter(Boolean).join(' ') : null, line, `${from.profileId} on ${from.deviceId}`);
    assert.equal(who.tinted, tinted, `${from.profileId} on ${from.deviceId}`);
  }
  assert.equal(attributed(null, sent('ana', 'laptop'), NOBODY, true, 'hi').sender, null, 'nothing is said before the reader is known');
  assert.equal(paletteFor(people, sent('ana', 'phone'))?.deviceId, 'laptop', 'the phone takes the colours last used');
  assert.equal(paletteFor(people, sent('sam', 'laptop')), undefined);
  assert.equal(severalWrote([{ details: { from: sent('ana', 'desk') } }, { details: { from: sent('ana', 'laptop') } }, { details: null }]), false);
  assert.equal(severalWrote([{ details: { from: sent('ana', 'desk') } }, { details: { from: sent('sam', 'desk') } }]), true);
});

test("Helm's notes to the agent: hidden, one quiet line, or a message", () => {
  const app = (text: string, more: Details = {}) => row(text, 'app', more);
  const wait = (text: string, more: Details = {}) => app(text, { kind: 'wait-finished', ...more });
  // [row, hidden, the quiet line]
  const cases: [MessageRow, boolean, string | null][] = [
    [app('[Attention] Build: Waiting for an approval\n'), true, null],
    [app('[Wait finished] The build is done.'), true, null],
    [app('[Model changed] Carry on with the task.'), true, null],
    [app('[Effort changed] Carry on with the task.'), true, null],
    [row('[Attention] typed by hand'), false, null],
    [row('[Attention] from the phone', 'telegram'), false, null],
    [app('Something else'), false, null],
    [app('[Helm · Run to completion] Carry on without asking.', { kind: 'nudge' }), false, 'Carry on without asking.'],
    [app('[Helm] The request to post expired unanswered.', { kind: 'request-expired' }), false, 'The request to post expired unanswered.'],
    [wait(`[Wait finished] Wait w9 on chat ${ID}: idle.`, { waitChat: { chatId: ID, title: 'Release checks' } }), false, 'Release checks is idle'],
    [wait(`[Wait finished] Wait w9 on chat ${ID}: idle.`), false, 'The watched chat is idle'],
    [wait('[Wait finished] Wait w3 on file C:/w/out.txt: changed.'), false, 'File C:/w/out.txt changed'],
    [wait('[Wait finished] Wait w3 on the checks on https://example.com/pull/7: checks failed.'), false, 'The checks on https://example.com/pull/7 failed'],
    [wait('[Wait finished] something else entirely'), false, null],
  ];
  for (const [r, hidden, line] of cases) {
    assert.equal(isHelmNote(r), hidden, r.text);
    assert.equal(helmLine(r), line, r.text);
  }
  // A voice chat's "[quiet]" answer is a signal, however it is spaced or cased; only the agent's.
  const said = (text: string) => base({ role: 'assistant', text });
  for (const [r, want] of [[said('[quiet]'), true], [said(' [Quiet]\n'), true], [said('[quiet] but here is more'), false], [row('[quiet]'), false]] as const) assert.equal(isQuietReply(r), want, r.text);
});

test('a long message is cut, and an error reads as a sentence with its code kept aside', () => {
  assert.deepEqual([isLong('short'), isLong('x'.repeat(421)), isLong('a\nb\nc\nd\ne\nf\ng')], [false, true, true]);
  // A carried message's one line is its first sentence, and never longer than 160 characters.
  assert.equal(summaryOf('Phase 6 done and verified. Starting the tests now.\nMore text'), 'Phase 6 done and verified.');
  assert.equal(summaryOf('  '), null);
  const cut = summaryOf(`Word `.repeat(80).trimEnd());
  assert.ok(cut !== null && cut.length <= 161 && cut.endsWith('…'), cut ?? '');
  const cases: [string | undefined, string, boolean][] = [
    [undefined, 'Claude stopped with an error', false],
    ['error_during_execution', 'Claude stopped with an error', true],
    ['API Error: 529 {"type":"overloaded_error"}', 'Claude is busy right now', true],
    ['fetch failed: ECONNRESET', 'Claude could not be reached', true],
    ['Claude Code process exited with code 1', 'Claude stopped with an error', true],
    ['Request failed with status code 502', 'Claude had a problem on its side', true],
    ['spawn tool.exe ENOENT', 'Claude stopped with an error', true],
    // A sentence stands, whatever numbers and names are in it.
    ...['The model server is not running. Start it in Settings.', 'There is not enough disk space: 512 MB free.', 'The folder C:\\work\\my_project is gone. Pick another folder.', 'The run was stopped at 10:30, after 500 steps.'].map((t): [string, string, boolean] => [t, t, false]),
  ];
  for (const [message, text, kept] of cases) assert.deepEqual(errorWords(message, 'Claude'), kept ? { text, raw: message } : { text }, message);
});
