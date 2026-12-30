// Who a user row is from, and what it says. A row the person typed in Helm's own composer has no
// sender line. Any other row names its sender by side, colour and icon: the person writing from
// somewhere else, another chat, a schedule, someone else in the household, or Helm itself. The
// notes the host puts around such a message are for the agent; they stay in the stored text and
// are left out here, so the reader sees only what was said.

import type { MessageRow } from '../api/types.ts';
import type { Tone } from '../ui/parts.tsx';

export type SenderKind = 'telegram' | 'voice' | 'speaker' | 'pc' | 'page' | 'person' | 'chat' | 'schedule' | 'helm';

export interface Sender {
  kind: SenderKind;
  /** The person's own messages sit on the right, everyone else's on the left. */
  side: 'me' | 'them';
  tone: Tone;
  name: string;
  /** What follows the name: where it was sent from. Empty for a chat on this PC: its message is always for the chat it sits in. */
  rest: string;
  /** The page's name, after `rest`. */
  place?: string;
  /** The chat the name opens. */
  chatId?: string;
  scheduleId?: string;
  /** The chat that made the schedule. */
  madeBy?: { chatId: string; title: string };
  /** The hover text: what this kind of sender means for the reader. */
  tip: string;
  /** What the message says. */
  text: string;
}

/** The notes the host puts in front of a Telegram message (bracketed lines). */
const TELEGRAM_NOTE = /^\[Sent from Telegram:[^\]\n]*\]\n(\[Sent to the user on Telegram by other chats[^\]\n]*\]\n)?/;

/**
 * The notes in front of a voice message: the primer (first message of a conversation, ending where
 * the host's text does), the mode line, and a line for each reply the user did not hear.
 */
const VOICE_NOTE = /^(\[Voice chat: you are[\s\S]*?If not, answer exactly \[quiet\]\.\]\n)?\[Voice · [^\]\n]*\]\n(\[Not heard by the user:[^\]\n]*\]\n)*/;

/**
 * The notes in front of a room speaker's message: the line naming the speaker and its room, a
 * pointer to the talk that ended just before, and what the speaker said before a turn it handed over.
 */
const SPEAKER_NOTE = /^\[Speaker · ([^\]\n·]*)[^\]\n]*\]\n(?:\[Previous conversation ended:[^\]\n]*\]\n)?(?:\[Said on the speaker just before:[^\]\n]*\]\n)?/;

/**
 * The line in front of the user's own words when they were typed on another PC: exactly
 * `[Typed on <name>]` and a newline, the name without brackets or control characters and at most
 * 40 characters.
 */
// eslint-disable-next-line no-control-regex
const TYPED_ON = /^\[Typed on ([^[\]\u0000-\u001f\u007f]{1,40})\]\n/u;

/** The line under a page's words, and the data the page attached after it. */
const PAGE_NOTE = /\n*\[Sent from the page "[^"\n]*" in Helm's side panel\.[^\]\n]*\][\s\S]*$/;

// The frames of a message carried for someone else: a header line, one fixed paragraph, a blank
// line, then the sender's own text.
const CHAT_FRAME = /^\[Message from another chat: "([^"\n]*)" \(([^)\s]+)\)\]\n[^\n]*\n\n([\s\S]*)$/;
const HUB_AGENT_FRAME = /^\[Message from another agent: "([^"\n]*)" via the Helm hub\]\n[^\n]*\n\n([\s\S]*)$/;
const HUB_PERSON_FRAME = /^\[Message from an agent acting for "([^"\n]*)", through the Helm hub\]\n[^\n]*\n\n([\s\S]*)$/;
const HOUSEHOLD_FRAME = /^\[Message from ([^[\]\n]{1,60}) \(household\), sent from their own device, typed on ([^[\]\n]{1,60})\]\n[^\n]*\n\n([\s\S]*)$/;
const SCHEDULE_FRAME = /^\[Scheduled prompt\] "([^"\n]*)"(?: \(schedule ([^)\n]*)\))?\n([^\n]*)\n\n([\s\S]*)$/;
/** The line a message of the person's own from their phone (or the hub's web page) arrives under. */
const REMOTE_FRAME = /^\[Message from [^\]\n]*, on the hub's Remote page\]\n[^\n]*\n\n([\s\S]*)$/;
/** Inside the schedule paragraph: the chat that created the schedule, when an agent did. */
const SCHEDULE_CREATOR = /It was created by another chat, "([^"\n]*)" \(([^)\s]+)\)\./;
/** The instruction after a schedule's own text, when it ends on a condition the chat judges. */
const SCHEDULE_ENDING = /\n\nEnd condition: when you have finished this occurrence,[\s\S]*$/;

/** The bracketed label Helm's own notes to an agent start with. */
const HELM_LABEL = /^\[Helm\b[^\]\n]*\]\s*/;

/**
 * A note Helm wrote for the agent alone: the voice chat's `[Attention]` news, a `[Wait finished]`
 * line that carries no kind (older chats), and the note that carries a turn on after the model or
 * effort changed (a notice row says what happened). The transcript does not draw it, and it opens
 * no turn.
 */
export function isHelmNote(row: MessageRow): boolean {
  if (row.role !== 'user' || row.details?.origin !== 'app' || row.details.kind) return false;
  return /^\[(?:Attention|Wait finished|Model changed|Effort changed)\]/.test(row.text);
}

/** An agent's answer of `[quiet]`: a voice chat's way of saying a note needs no word to the user. Never drawn. */
export function isQuietReply(row: MessageRow): boolean {
  return row.role === 'assistant' && row.text.replace(/\s+/g, '').toLowerCase() === '[quiet]';
}

/** What a finished wait happened to, in words. */
const WAIT_VERB: Record<string, string> = {
  idle: 'is idle',
  gone: 'is gone',
  finished: 'finished',
  changed: 'changed',
  exited: 'exited',
  timeout: 'timed out',
  'checks failed': 'failed',
  'checks passed': 'passed',
  'review changed': 'changed',
};
const WAIT_FRAME = /^\[Wait finished\] Wait \S+ on (.+?): ([a-z ]+)\./;

/** "Release checks is idle", or null when the text is not a watcher's news. */
function waitWords(row: MessageRow): string | null {
  const m = row.details?.kind === 'wait-finished' ? WAIT_FRAME.exec(row.text) : null;
  if (!m) return null;
  // A watched chat is framed by its id, which is never shown: its title comes with the row.
  const what = row.details?.waitChat?.title || (/^chat \S+$/.test(m[1] as string) ? 'The watched chat' : (m[1] as string).trim());
  return `${what.charAt(0).toUpperCase()}${what.slice(1)} ${WAIT_VERB[m[2] as string] ?? m[2]}`;
}

/**
 * What a note from Helm to the agent says, for the one quiet line it is drawn as: news of a wait,
 * an answered request, a nudge to carry on. Null for anything else.
 */
export function helmLine(row: MessageRow): string | null {
  if (row.role !== 'user' || row.details?.origin !== 'app' || isHelmNote(row)) return null;
  const wait = waitWords(row);
  if (wait) return wait;
  return HELM_LABEL.test(row.text) ? row.text.replace(HELM_LABEL, '').trim() : null;
}

const you = (kind: SenderKind, rest: string, text: string, tip: string, place?: string): Sender => ({ kind, side: 'me', tone: 'accent', name: 'You', rest, text, tip, ...(place ? { place } : {}) });
const CHAT_TIP = 'Another chat sent this. It does not count as your approval.';
const chat = (name: string, rest: string, text: string, chatId?: string): Sender => ({ kind: 'chat', side: 'them', tone: 'second', name, rest, text, tip: CHAT_TIP, ...(chatId ? { chatId } : {}) });

function carried(text: string): Sender {
  const phone = REMOTE_FRAME.exec(text);
  if (phone) return you('pc', 'on Phone', phone[1] as string, 'Written on your phone');
  const peer = CHAT_FRAME.exec(text);
  if (peer) return chat((peer[1] as string).trim() || 'Untitled', '', peer[3] as string, peer[2] as string);
  const agent = HUB_AGENT_FRAME.exec(text);
  if (agent) return chat((agent[1] as string).trim() || 'An agent outside Helm', 'through the hub', agent[2] as string);
  const forPerson = HUB_PERSON_FRAME.exec(text);
  if (forPerson) return chat(`${(forPerson[1] as string).trim() || 'Someone'}’s agent`, 'through the hub', forPerson[2] as string);
  const household = HOUSEHOLD_FRAME.exec(text);
  if (household) {
    const name = (household[1] as string).trim();
    return { kind: 'person', side: 'them', tone: 'accent', name, rest: `on ${(household[2] as string).trim()}`, text: household[3] as string, tip: `${name} wrote this. It does not count as your approval.` };
  }
  return chat('Another chat', '', text);
}

function scheduled(text: string): Sender {
  const m = SCHEDULE_FRAME.exec(text);
  const by = m ? SCHEDULE_CREATOR.exec(m[3] as string) : null;
  return {
    kind: 'schedule',
    side: 'them',
    tone: 'timer',
    name: m?.[1]?.trim() || 'A schedule',
    rest: '',
    text: m ? (m[4] as string).replace(SCHEDULE_ENDING, '') : text,
    tip: 'A schedule sent this',
    ...(m?.[2] ? { scheduleId: m[2] } : {}),
    ...(by ? { madeBy: { chatId: by[2] as string, title: (by[1] as string).trim() || 'another chat' } } : {}),
  };
}

/** The sender to name above a message, or null for one the person sent from here, and for a row that is not a message. */
export function senderOf(row: MessageRow): Sender | null {
  if (row.role !== 'user') return null;
  const text = row.text;
  switch (row.details?.origin) {
    case 'telegram':
      return you('telegram', 'on Telegram', text.replace(TELEGRAM_NOTE, ''), 'Sent from Telegram');
    case 'voice':
      return you('voice', 'by voice', text.replace(VOICE_NOTE, ''), 'Said in a voice chat');
    case 'speaker': {
      const room = SPEAKER_NOTE.exec(text)?.[1]?.split(' / ')[0]?.trim();
      const where = room && room !== 'the house' ? `on the ${room} speaker` : 'on a speaker';
      return you('speaker', where, text.replace(SPEAKER_NOTE, ''), 'Said to a speaker');
    }
    case 'remote': {
      const pc = TYPED_ON.exec(text)?.[1]?.trim();
      return pc ? you('pc', `on ${pc}`, text.replace(TYPED_ON, ''), `Typed on ${pc}`) : null;
    }
    case 'page': {
      const page = (row.details.pageTitle ?? '').trim();
      return you('page', page ? 'on the page' : 'on a page', text.replace(PAGE_NOTE, ''), 'The page wrote this from what you chose on it', page);
    }
    case 'other_chat':
      return carried(text);
    case 'schedule':
      return scheduled(text);
    case 'app':
      return isHelmNote(row) ? null : { kind: 'helm', side: 'them', tone: 'plain', name: 'Helm', rest: '', text: helmLine(row) ?? text, tip: 'Helm wrote this for the agent' };
    default:
      return null;
  }
}

/** Whether a sender is only the reader's own PC, which goes without saying. */
export function isHere(sender: Sender, selfDevice: string | undefined): boolean {
  return sender.kind === 'pc' && !!selfDevice && sender.rest === `on ${selfDevice}`;
}

/** What a message says, without the notes around it that are for the agent. */
export function saidText(row: MessageRow): string {
  return senderOf(row)?.text ?? row.text;
}

/** How much of a message is shown before "Show all". */
const LONG_CHARS = 420;
const LONG_LINES = 6;

export function isLong(text: string): boolean {
  return text.length > LONG_CHARS || text.trim().split('\n').length > LONG_LINES;
}

/** The one line a long message is summarised by: its first sentence, at most 160 characters. For
 * a report that is what it finished or is taking on; the rest stays behind "Show all". */
export function summaryOf(text: string): string | null {
  const raw = text.trim();
  if (!raw) return null;
  const line = raw.split('\n')[0]!.trim();
  const m = /^(.{0,200}?[.!?])(?=\s|$)/.exec(line);
  const first = m ? m[1]! : line;
  const flat = first.replace(/\s+/g, ' ').trim();
  if (flat.length <= 160) return flat;
  return `${flat.slice(0, 160).replace(/\s+\S*$/, '')}…`;
}
