// Turn work blocks. A turn opens at a message that starts the agent working: the person's (typed,
// voice, Telegram, an action button), another chat's, a schedule's or Helm's news that woke the
// chat. A message read while the agent works (a steer) stays inside the running turn.
//
// A turn shows as: its opening message, then everything meant for the reader, in order: notes the
// agent wrote, messages that arrived mid-turn, subagent cards, errors, interruptions, retries,
// context rows, the cards an agent puts in the chat (pictures, an option board, a message it sent),
// Helm's nudges to carry on, and the turn's final reply with its recap.
// Under all of that sits ONE collapsed work group holding the turn's whole working life: every tool
// call (failed calls fold like passed ones), thinking blocks with no text of their own, the rules
// Helm added to a call, the agent's short aside notes ("(Correct)") with their thinking, and, in a
// chat on another model than Claude, its working notes: text written in the same response as the tool calls
// after it ("Reading the config next:"), which is the agent working out loud. The turn's last text
// never folds, whatever it is, and neither does a note that leads into a question for the person.
// A note's own thinking stays with its row, folded by its own toggle. Consecutive Agent calls are
// drawn as one group of cards.
//
// Live, that bottom group is the working indicator: its header names what the agent is doing now
// and counts the work folded under it. The transcript does not jump at settle: only the header's
// words change.
//
// A declared progress line (an app_progress call) sits under that group as the turn's newest
// visible thing. A newer line, a real agent message or the reply folds the old one into the group
// as a thought-style row; when a message arrives mid-turn, the line that was current at that moment
// stays in the flow above it, as the mark of where the agent was.
//
// A nudge from Helm ("Carry on without asking") is one quiet line where it fired, so the reader
// sees which reply it answered. Nudges with nothing visible between them share one line with a
// count, and they keep the turn going.
//
// A row with nothing to show (the empty message each tool call is saved under) is never drawn at
// all, closed or opened: hidden tool activity takes no space rather than leaving an empty gap.

import type { MessageRow } from '../api/types.ts';
import { isCardRow, isSentCardRow, progressText } from './cards.ts';
import { buildRecap, type Recap } from './recap.ts';
import { isHelmNote, isQuietReply } from './sender.ts';
import { isAgentRow } from './subagents/model.ts';
import { toolStatus } from './toolKinds.ts';
import { ESTIMATE, estimateHeight, type EstimateInput } from './virtual.ts';

/** How a row sits in its turn, for spacing and the final-answer hairline. */
export interface RowFlags {
  /** The turn's final answer, after work (tool calls) in the same turn. */
  final?: boolean;
  /** The row directly after a tool row. */
  afterTool?: boolean;
  /** An opened work group's row, drawn under a left rule. */
  indent?: boolean;
  /** The row directly after a closed group row, whose rule already separates it. */
  afterFold?: boolean;
  /** In an opened turn, a note straight above a tool row: its bottom padding is tightened. */
  beforeTool?: boolean;
  /** The newest notice, and the transcript's last row: the only notice row that is a live region. */
  noticeLive?: boolean;
  /** On a settled turn's final reply: the recap drawn under it. */
  recap?: Recap;
}

export type Item =
  | ({ kind: 'row'; row: MessageRow } & RowFlags)
  | {
      kind: 'fold';
      key: string;
      turnKey: string;
      rows: MessageRow[];
      /** How long the agent worked on the turn, without the time it sat idle. */
      elapsedMs: number;
      /** How many of the grouped tool calls failed. */
      failed: number;
      /** The tool calls of the whole turn, the ones drawn above the group too. */
      tools: number;
      /** The rules Helm added, when the group holds nothing else. */
      rules: number;
      /** The reader has opened this group, so its rows follow the header. */
      open: boolean;
      /** The turn is still running: the header carries the working line. */
      live: boolean;
      /** While live: a few words on what the agent is doing now. */
      working: string;
    }
  // Agent calls that follow one another, drawn as one header over a grid of subagent cards.
  | { kind: 'agents'; key: string; rows: MessageRow[]; flags: RowFlags[] }
  // Helm's nudges to carry on, one line where they fired; `rows` are the ones that share it, oldest
  // first, and `row` is the first of them.
  | { kind: 'nudges'; key: string; row: MessageRow; rows: MessageRow[] }
  // A declared progress line (an app_progress call): one short line on what the agent is doing.
  // The newest one stands under the turn's work group, the newest thing in the turn; `pinned`
  // marks one kept in the flow above the person's mid-turn message, as the mark of where the
  // agent was when they spoke.
  | { kind: 'progress'; key: string; row: MessageRow; text: string; pinned?: boolean }
  // Where a roll-over stack's sessions meet in one transcript: a thin divider, no content.
  | { kind: 'divider'; key: string; sessionId: string; rolledOverAt: number };

/** The expanded-set key that opens every group of a turn at once (a jump into folded work). */
export function revealKey(turnKey: string): string {
  return `turn:${turnKey}`;
}

/** The group header's words: how long the agent worked and in how many steps; live, what it is doing now. */
export function foldLabel(g: { tools: number; elapsedMs: number; rules?: number; working?: string }): string {
  if (!g.working && g.tools === 0 && g.rules) return g.rules === 1 ? 'Helm added a rule' : `Helm added ${g.rules} rules`;
  const parts: string[] = [];
  if (g.working) parts.push(g.working);
  else if (g.elapsedMs >= 1000) parts.push(`${g.tools > 0 ? 'Worked' : 'Thought'} for ${plainElapsed(g.elapsedMs)}`);
  else if (g.tools === 0) parts.push('Thought');
  if (g.tools > 0) parts.push(`${g.tools} step${g.tools === 1 ? '' : 's'}`);
  return parts.join(' · ');
}

/** A message that starts the agent working. A steer joins the running turn, and Helm's nudge carries the turn before it on. */
export function opensTurn(r: MessageRow): boolean {
  return r.role === 'user' && r.details?.mode !== 'steer' && !isHelmNote(r) && !isHelmNudge(r);
}

/** A nudge Helm itself sent (the working mode telling the agent to carry on), not one another chat wrote. */
export function isHelmNudge(r: MessageRow): boolean {
  return r.role === 'user' && r.details?.origin === 'app' && r.details.kind === 'nudge';
}

/** A notice row: what a refusal or a give-back leaves in the transcript (the default kind), and the roll-over's notice. */
function isNoticeRow(r: MessageRow): boolean {
  return r.role === 'context' && ['notice', 'rollover'].includes(r.details?.contextKind ?? 'notice');
}

/** An assistant row with nothing to show (the host saves each tool call's message as one). */
function isBlank(r: MessageRow): boolean {
  return r.role === 'assistant' && !r.text.trim() && !r.thinking.trim();
}

/**
 * A row the transcript never draws. A blank assistant row has no content once its tool call sits
 * in a group, and an empty row would only stand between the messages as a tall gap; rows that
 * speak for themselves (an error, a retry, a stop) still show. A note the app wrote for the
 * agent alone is never drawn either.
 */
function undrawn(r: MessageRow): boolean {
  return (isBlank(r) && !alwaysShown(r)) || isQuietReply(r) || isHelmNote(r);
}

function alwaysShown(r: MessageRow): boolean {
  if (r.role === 'user') return true;
  if (r.status === 'error' || r.status === 'interrupted') return true;
  if (r.role === 'context') return true;
  if (r.details?.retry) return true;
  return false;
}

/** A note: what the agent wrote between tool calls (and the reply itself). */
function isNote(r: MessageRow): boolean {
  return r.role === 'assistant' && r.text.trim() !== '';
}

/**
 * An aside note: its whole text is one parenthesised or bracketed run ("(Correct)", "[skipped]"),
 * or it carries no letter or digit at all. Shape decides, not length: a short aside folds into the
 * work group with its thinking, while a note that speaks to the reader stays in the flow.
 */
function isStubNote(r: MessageRow): boolean {
  if (r.role !== 'assistant' || alwaysShown(r) || isQuietReply(r)) return false;
  const t = r.text.trim();
  if (!t) return false;
  return /^[([][\s\S]*[)\]]$/.test(t) || !/[\p{L}\p{N}]/u.test(t);
}

/** Tools that put a question to the person: the note written just before one frames the question. */
const ASKS_PERSON = /(^|__)(AskUserQuestion|ExitPlanMode|app_offer_options|app_telegram_ask)$/;

/** A working note this long is an answer in its own right (the agent wrote it, then went on to
 * save a memory or send it somewhere), so it stays in the flow however its response ended. */
const LONG_NOTE = 400;

/**
 * A working note: text the agent wrote in the same response as the tool calls that follow it (the
 * response stopped to run them), such as "Reading the config next:" or "Hand-over received,
 * handling it now". It is the agent working out loud between steps, so it folds into the turn's
 * work group with the calls it led to, its thinking with it. The response's own stop reason
 * decides, never its wording. Only a chat on another model than Claude folds them: those write one
 * before almost every call, while Claude writes few, and those few are milestones the reader
 * keeps. Three kinds always stay in the flow: the turn's last text (the layout keeps the reply out
 * of the group, so a turn's answer is never hidden), a note leading into a question for the
 * person, since it frames the question, and a long note, which is an answer however its response
 * ended (the size of the text decides, not its words).
 */
function isWorkingNote(r: MessageRow): boolean {
  if (!isNote(r) || r.details?.stopReason !== 'tool_use' || alwaysShown(r) || isQuietReply(r)) return false;
  if (r.text.trim().length >= LONG_NOTE) return false;
  return !(r.details.tools ?? []).some((t) => ASKS_PERSON.test(t.name));
}

/**
 * A row that belongs in the turn's work group rather than standing in the flow on its own: tool
 * calls (passed and failed alike), the blank messages tool calls are saved under, thinking blocks
 * with no text of their own, short aside notes, and the rules Helm added to a message or a call (a
 * working notes of a chat that is not on Claude join them in `layout`). Every message, the cards an agent puts in the
 * chat, subagent calls, notes, the other context rows, stopped calls and failures stay visible.
 */
function groupable(r: MessageRow): boolean {
  if (r.role === 'context') return r.details?.contextKind === 'rules';
  if (r.role === 'toolResult') return r.status !== 'interrupted' && !isCardRow(r) && !isSentCardRow(r) && !isAgentRow(r);
  if (r.role === 'assistant') return !alwaysShown(r) && !isQuietReply(r) && (isBlank(r) || (!!r.thinking.trim() && !isNote(r)) || isStubNote(r));
  return false;
}

/**
 * How long the agent worked over these rows: the time between them, leaving out the waits: after a
 * finished, failed or stopped reply, and before a schedule's message, when the chat sat idle until
 * something woke it.
 */
export function workedMs(rows: readonly MessageRow[]): number {
  let ms = 0;
  let prev: MessageRow | undefined;
  for (const r of rows) {
    const over = prev?.role === 'assistant' && (prev.details?.stopReason === 'end_turn' || prev.status === 'error' || prev.status === 'interrupted');
    const idle = over || r.details?.origin === 'schedule';
    if (prev && !idle) ms += Math.max(0, r.timestamp - prev.timestamp);
    prev = r;
  }
  return ms;
}

const recaps = new WeakMap<MessageRow, { rows: number; recap: Recap | null }>();

/** A settled turn's recap, remembered per final reply so a long transcript is not re-scanned on every update. */
function recapFor(reply: MessageRow, work: MessageRow[]): Recap | null {
  const kept = recaps.get(reply);
  if (kept && kept.rows === work.length) return kept.recap;
  const recap = reply.status === 'complete' ? buildRecap(work) : null;
  recaps.set(reply, { rows: work.length, recap });
  return recap;
}

/**
 * Agent calls that follow one another become one item. A closed group row sitting between two
 * Agent calls does not split them: it moves ahead of the merged cards, as it did before the plain
 * call folded away. An opened group does split them — its rows are on screen in between.
 */
function groupAgents(items: Item[]): Item[] {
  const out: Item[] = [];
  for (const it of items) {
    const prev = out[out.length - 1];
    if (it.kind !== 'row' || !isAgentRow(it.row)) {
      out.push(it);
      continue;
    }
    const { kind: _kind, row, ...flags } = it;
    if (prev?.kind === 'agents') {
      prev.rows.push(row);
      prev.flags.push(flags);
      continue;
    }
    const before = out[out.length - 2];
    if (prev?.kind === 'fold' && !prev.open && before?.kind === 'agents') {
      const fold = out.splice(out.length - 1, 1)[0]!;
      const ai = out.length - 1;
      out.splice(ai, 0, fold);
      const merged = out[ai + 1]!;
      if (merged.kind === 'agents') {
        merged.rows.push(row);
        merged.flags.push(flags);
      }
      continue;
    }
    out.push({ kind: 'agents', key: `agents:${row.id}`, rows: [row], flags: [flags] });
  }
  return out;
}

/** Whether a reply is laid out as a hand-off: three of the headings the request asks for start a line. */
function laidOut(text: string): boolean {
  const starts = text.split('\n').map((l) => l.replace(/^[^\p{L}]+/u, '').toLowerCase());
  const named = (h: string) => starts.some((l) => l.startsWith(h) && !/^[\p{L}\p{N}]/u.test(l.slice(h.length)));
  return ['goal', 'done', 'left to do', 'key files', 'open problems'].filter(named).length >= 3;
}

/**
 * The hand-offs a later one replaced, which fold with the work. Some models, asked to hand over,
 * write the hand-off, go on calling tools and write it again, over and over: only the last one
 * says anything.
 */
function replacedHandoffs(rows: readonly MessageRow[]): Set<number> {
  const out = new Set<number>();
  let asked = false;
  let last: MessageRow | undefined;
  for (const r of rows) {
    if (r.role === 'user' && r.details?.kind === 'roll-over' && r.text.startsWith('This chat is being rolled over')) {
      asked = true;
    } else if (r.role === 'user' && !isHelmNote(r) && !isHelmNudge(r)) {
      asked = false;
      last = undefined;
    } else if (asked && isNote(r) && !alwaysShown(r) && laidOut(r.text)) {
      if (last) out.add(last.id);
      last = r;
    }
  }
  return out;
}

/**
 * Lay out rows as items. `live` says whether the newest turn is still running; `expanded` lists
 * the group keys the reader has opened (a turn's `revealKey` opens its group); `dividers` carries
 * when each roll-over happened (keyed by the older session's id) so the meeting of two sessions
 * gets a divider row. `notClaude` says the chat runs on another model now: its working notes
 * fold with the work. A Claude chat keeps them in the flow, where they are sparse milestones.
 */
export function layout(
  rows: MessageRow[],
  live: boolean,
  expanded: ReadonlySet<string> = new Set(),
  dividers: ReadonlyMap<string, { rolledOverAt: number }> = new Map(),
  notClaude = false,
): Item[] {
  const items: Item[] = [];
  const replaced = replacedHandoffs(rows);
  const folds = (r: MessageRow): boolean => groupable(r) || replaced.has(r.id) || (notClaude && isWorkingNote(r));
  let i = 0;
  // A page read across a roll-over stack: where the rows change session, put up a divider where
  // the older session the reader meets going up ends.
  let lastChatId = '';
  const boundary = (r: MessageRow): void => {
    if (lastChatId !== '' && r.chatId !== lastChatId) {
      const meta = dividers.get(lastChatId);
      items.push({
        kind: 'divider',
        // By the row under it: an earlier session written to again later meets the next one twice.
        key: `div:${r.id}`,
        sessionId: lastChatId,
        rolledOverAt: meta?.rolledOverAt ?? 0,
      });
    }
    lastChatId = r.chatId;
  };
  while (i < rows.length) {
    // Rows before the first opening message (a page that starts mid-turn) make a turn of their own.
    const user = opensTurn(rows[i]!) ? rows[i] : undefined;
    const first = rows[i]!;
    boundary(first);
    if (user) {
      i++;
      items.push({ kind: 'row', row: user });
    }
    const work: MessageRow[] = [];
    while (i < rows.length && !opensTurn(rows[i]!)) work.push(rows[i++]!);
    const isLast = i >= rows.length;
    const turnKey = (user ?? first).sourceKey;
    const revealed = expanded.has(revealKey(turnKey));
    // The final reply: the last assistant row with text that is not just an aside.
    let reply = -1;
    for (let j = work.length - 1; j >= 0; j--) {
      const r = work[j]!;
      if (r.role === 'assistant' && r.text.trim() && !isQuietReply(r) && !isStubNote(r)) {
        reply = j;
        break;
      }
    }
    const settled = !(isLast && live);
    const hadTools = work.some((r) => r.role === 'toolResult');
    // Declared progress lines (app_progress calls): the newest stands under the group as the
    // turn's live line. A message the person sends mid-turn keeps the line that was current at
    // that moment above it, as the mark of where the agent was; every other progress row folds
    // into the group with the rest of the work. The newest line stops being the live one the
    // moment a real agent message follows it — a note or the reply takes over from it.
    let lastUnpinned = -1;
    let latestProg = -1;
    const pinned = new Set<number>();
    for (let j = 0; j < work.length; j++) {
      const r = work[j]!;
      if (progressText(r)) {
        latestProg = j;
        lastUnpinned = j;
      } else if (r.role === 'user' && !isHelmNote(r) && !isHelmNudge(r) && lastUnpinned >= 0) {
        pinned.add(lastUnpinned);
        lastUnpinned = -1;
      } else if (isNote(r) && !isStubNote(r) && !isQuietReply(r)) {
        // A real agent message replaces the line before it: nothing is left to pin above a steer.
        lastUnpinned = -1;
      }
    }
    // Only a running turn keeps its newest line under the group; once it settles (with or
    // without a reply) the line folds into the group like the rest.
    const currentProg = !settled && latestProg >= 0 && latestProg > reply && !pinned.has(latestProg) ? latestProg : -1;
    // The reply never folds, even when it is a working note: the last text of a turn always shows.
    // Only while the turn runs can a newer progress line take over from a working note, as it
    // takes over from any note.
    const keepReply = reply >= 0 && currentProg < reply && !replaced.has(work[reply]!.id) ? reply : -1;
    const inGroup = (j: number): boolean => j !== keepReply && folds(work[j]!);
    // One work group per turn, under the whole turn: every groupable row of it in time order,
    // however scattered it arrived among the visible rows. A run of nothing but the blank
    // messages tool calls hide under is no work to show: no header over those alone.
    const group: number[] = [];
    for (let j = 0; j < work.length; j++) {
      if (inGroup(j) && j !== currentProg && !pinned.has(j)) group.push(j);
    }
    const hasWork = group.some((j) => !isBlank(work[j]!));
    const groupKey = hasWork ? `cg:${turnKey}:${work[group[0]!]!.id}` : '';
    const groupOpen = hasWork && (revealed || expanded.has(groupKey));
    const recap = settled && reply >= 0 ? recapFor(work[reply]!, work) : null;
    const elapsedMs = hasWork ? workedMs(work) : 0;
    // Live, the group's header is the working indicator: a few words on the newest internal row.
    let working = '';
    if (!settled && hasWork) {
      const last = work[group[group.length - 1]!]!;
      if (last.role === 'toolResult' && last.status === 'streaming') working = last.details?.toolSummary || last.toolName || 'Working';
      else if (last.role === 'assistant' && !last.text.trim() && last.thinking.trim()) working = 'Thinking';
      else working = 'Working';
    }
    // The visible rows first, in time order; the group follows them as one item.
    let prevShown: MessageRow | undefined;
    const nextShown = (j: number) => {
      for (let k = j + 1; k < work.length; k++) {
        if (!inGroup(k) && !undrawn(work[k]!) && !pinned.has(k) && k !== currentProg) return work[k]!;
      }
      return undefined;
    };
    for (let j = 0; j < work.length; j++) {
      const r = work[j]!;
      // A progress line kept in the flow: it marks where the agent was, just above the
      // message the person sent at that moment.
      if (pinned.has(j)) {
        items.push({ kind: 'progress', key: `prog:${r.id}`, row: r, text: progressText(r), pinned: true });
        continue;
      }
      if (j === currentProg || inGroup(j) || undrawn(r)) continue;
      if (isHelmNudge(r)) {
        const above = items[items.length - 1];
        if (above?.kind === 'nudges') above.rows.push(r);
        else items.push({ kind: 'nudges', key: `ng:${r.id}`, row: r, rows: [r] });
        prevShown = r;
        continue;
      }
      const next = nextShown(j);
      items.push({
        kind: 'row',
        row: r,
        ...(recap && j === reply ? { recap } : {}),
        // Live, the reply being written after the last tool already wears its final look, so
        // settling changes nothing about it.
        final: j === reply && hadTools,
        afterTool: prevShown?.role === 'toolResult',
        indent: false,
        afterFold: false,
        beforeTool: next !== undefined && next.role === 'toolResult' && !isAgentRow(next),
      });
      prevShown = r;
    }
    if (hasWork) {
      const grp = group.map((j) => work[j]!);
      items.push({
        kind: 'fold',
        key: groupKey,
        turnKey,
        rows: grp,
        elapsedMs,
        failed: grp.filter((r) => r.role === 'toolResult' && toolStatus(r) === 'failed').length,
        tools: work.filter((r) => r.role === 'toolResult').length,
        rules: grp.every((r) => isBlank(r) || r.role === 'context') ? grp.filter((r) => r.role === 'context').length : 0,
        open: groupOpen,
        live: !settled,
        working,
      });
      if (groupOpen) {
        // Opened: the group's rows follow the header, in time order, under its rule.
        let prevGroup: MessageRow | undefined;
        for (let k = 0; k < grp.length; k++) {
          const r = grp[k]!;
          if (undrawn(r)) continue;
          let nextGroup: MessageRow | undefined;
          for (let m = k + 1; m < grp.length; m++) {
            if (!undrawn(grp[m]!)) {
              nextGroup = grp[m]!;
              break;
            }
          }
          items.push({
            kind: 'row',
            row: r,
            indent: true,
            afterTool: prevGroup?.role === 'toolResult',
            beforeTool: nextGroup !== undefined && nextGroup.role === 'toolResult' && !isAgentRow(nextGroup),
          });
          prevGroup = r;
        }
      }
    }
    // The turn's live progress line under everything: the newest visible thing, until a newer
    // progress line, a real message or the reply takes its place.
    if (currentProg >= 0) {
      const r = work[currentProg]!;
      items.push({ kind: 'progress', key: `prog:${r.id}`, row: r, text: progressText(r) });
    }
  }
  const laid = groupAgents(items);
  // Only the newest notice is a live region for screen readers, and only while it is still the
  // transcript's last row. The list mounts rows as the reader scrolls, and a live region is read
  // out when it is inserted: making every old notice live would announce the chat's whole history
  // of refusals over again.
  const last = laid[laid.length - 1];
  if (last?.kind === 'row' && isNoticeRow(last.row)) last.noticeLive = true;
  return laid;
}

export function formatElapsed(ms: number): string {
  const s = Math.round(ms / 1000);
  if (s < 60) return `${s}s`;
  const m = Math.floor(s / 60);
  if (m < 60) return `${m}m ${s % 60}s`;
  return `${Math.floor(m / 60)}h ${m % 60}m`;
}

/** "40 s", "2 min", "1 h 5 min": a finished stretch of work, no finer than anyone reads. */
export function plainElapsed(ms: number): string {
  const s = Math.max(1, Math.round(ms / 1000));
  if (s < 60) return `${s} s`;
  const m = Math.round(s / 60);
  if (m < 60) return `${m} min`;
  return `${Math.floor(m / 60)} h${m % 60 ? ` ${m % 60} min` : ''}`;
}

const estimates = new WeakMap<MessageRow, number>();

/**
 * A height guess for an item the transcript has not measured yet (virtual.ts), by kind and text
 * length. Remembered per row object, so a long transcript is not re-scanned on every render.
 */
export function estimateItem(item: Item | undefined): number {
  if (!item) return ESTIMATE;
  if (item.kind === 'fold') return estimateHeight({ kind: 'fold', chars: 0, lines: 0 });
  if (item.kind === 'divider') return 34;
  if (item.kind === 'nudges') return 28;
  // A single muted line, capped short by the tool.
  if (item.kind === 'progress') return 36;
  // A header and two cards a line.
  if (item.kind === 'agents') return 44 + 96 * Math.ceil(item.rows.length / 2);
  const row = item.row;
  // A roll-over's own words: one line, however long the text behind it.
  if (row.details?.kind === 'roll-over') return 34;
  let h = estimates.get(row);
  if (h === undefined) {
    const kind: EstimateInput['kind'] = row.role === 'user' || row.role === 'toolResult' || row.role === 'context' ? row.role : 'assistant';
    let lines = 0;
    for (let i = row.text.indexOf('\n'); i >= 0; i = row.text.indexOf('\n', i + 1)) lines++;
    h = estimateHeight({ kind, chars: row.text.length, lines });
    estimates.set(row, h);
  }
  return h;
}
