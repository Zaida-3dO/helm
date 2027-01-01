// The in-flight list's rules. Pure: given the pending submissions and the thread, says how
// each one is shown and which actions it offers. Nothing here waits for a turn to end: a
// message is in flight until Claude has read it or it has been put back to the composer.

import type { Capabilities, ChatState, MessageRow, Submission } from '../api/types.ts';
import { claudeWait } from '../queue/model.ts';
import { toolArgs, toolIdentity, toolLabel, toolStatus } from '../transcript/toolKinds.ts';

export type InFlightState = 'pending' | 'sending' | 'uncertain' | 'failed';

export interface InFlightView {
  submission: Submission;
  /** The stable data-state hook value and the label's basis. */
  state: InFlightState;
  label: string;
  /** Why an unread message waits, in words ("Waiting for Bash to finish"); null for any other state. */
  reason: string | null;
  tone: InFlightTone;
  actions: InFlightAction[];
  /** For `moreWeek`: the share of Claude's week it gives. */
  nextShare?: number;
}

export type InFlightTone = 'muted' | 'amber' | 'error';

export type InFlightAction = 'withdraw' | 'recover' | 'startAnyway' | 'moreWeek' | 'resend';

/** How long a saved message may sit on a chat that is doing nothing before Send again shows. */
export const RESEND_AFTER_MS = 10_000;

/** A rule on Claude's plan limits that holds a start: which one (`full`, `weekShare`, `pace`) and, at
 * the week's share, the share a yes gives next. */
export interface ClaudeHold {
  why: string;
  nextShare?: number;
}

export interface InFlightContext {
  capabilities: Capabilities;
  /** What an unread message is waiting behind (`waitReason`, or a queue hold's line from
   * `holdLine`); defaults to the plain sentence. */
  reason?: string;
  /** Which rule on Claude's limits holds the chat's start (`claudeHold`): each waiting message
   * offers Start anyway, and at the week's share also more of the week. */
  claudeHold?: ClaudeHold | null;
  /** The chat is doing nothing (idle, interrupted or stopped) and the time now: a saved message
   * that has waited this long on such a chat is not on its way, so it offers Send again. */
  quiet?: { now: number };
  /** The rows the transcript holds. A message whose own row is among them is not listed again. */
  rows?: readonly MessageRow[];
  /** The model that will read the message; names it in the plain sentence. Left out means Claude. */
  reader?: Reader;
  /** Its saved messages wait on purpose (a graphics-card hold, a picture being made, or a picture
   * chat's own turn order): they go over when that ends, so Send again is not offered. */
  held?: boolean;
}

/** Whose model reads a waiting message: one that is not Claude is named where its name is known. */
export interface Reader {
  notClaude: boolean;
  name?: string | null;
}

/** The plain waiting sentence. Only a Claude chat says Claude: any other names its model, or says "The model". */
export function nextStepLine(reader?: Reader): string {
  if (!reader?.notClaude) return 'Claude reads it at its next step';
  return `${reader.name || 'The model'} reads it at its next step`;
}

/** The rule on Claude's plan limits that holds a start; null when none does. */
export function claudeHold(state: ChatState | null | undefined): ClaudeHold | null {
  return state?.kind === 'queued' && state.reason === 'claude_capacity' ? { why: state.why ?? 'full', nextShare: state.nextShare } : null;
}

/** The queued state's own waiting line, in plain English: a hold on Claude's limits says why and
 *  when it ends; the app's chat limit says what it is. Any other wait
 *  (and a chat that is not queued) answers null and keeps the generic line. */
export function holdLine(state: ChatState | null | undefined, now: number): string | null {
  if (state?.kind !== 'queued') return null;
  if (state.reason === 'claude_capacity') return claudeWait(state, now);
  if (state.reason === 'at_limit') return 'Waiting for a chat place — Helm is running all its chats at once';
  return null;
}

/**
 * Why a message the model holds unread has not been read yet. It reads a message between steps,
 * so while a tool call is still running the message waits for it; otherwise it waits for the step
 * that is being written to end. Read from the live tool rows, newest first.
 */
export function waitReason(rows: readonly MessageRow[], reader?: Reader): string {
  for (let i = rows.length - 1; i >= 0; i--) {
    const r = rows[i]!;
    if (r.role === 'toolResult' && toolStatus(r) === 'running') return `Waiting for ${waitingFor(r)} to finish`;
    // The turn's own start: tools before it are history.
    if (r.role === 'user' && r.details?.mode !== 'steer') break;
  }
  return nextStepLine(reader);
}

/** The running call, in words a user knows: Helm's own tools are "a Helm tool", and a call made
 *  through `app_mcp_call` is named by the MCP tool it reaches. */
function waitingFor(r: MessageRow): string {
  const { source, server, tool } = toolIdentity(r);
  if (source === 'host' && tool === 'app_mcp_call') {
    const target = toolArgs(r).name;
    if (typeof target === 'string' && target && !target.startsWith('app_')) return toolLabel(`mcp__${target}`);
  }
  if (source === 'host') return 'a Helm tool';
  return source === 'mcp' ? `${server} · ${tool}` : toolLabel(r.toolName);
}

/** In flight in the order they were sent. The host's list already excludes settled rows. */
export function orderInFlight(pending: Submission[]): Submission[] {
  return pending.filter((s) => s.state !== 'withdrawn' && s.state !== 'superseded' && s.state !== 'delivered' && s.state !== 'complete').sort((a, b) => a.createdAt - b.createdAt);
}

export function itemState(s: Submission): InFlightState {
  if (s.state === 'uncertain') return 'uncertain';
  if (s.state === 'rejected') return 'failed';
  if (s.state === 'dispatching') return 'sending';
  // Saved or accepted: sent to Claude, not read by it yet.
  return 'pending';
}

const LABELS: Record<InFlightState, string> = {
  pending: 'Pending',
  sending: 'Sending',
  uncertain: 'Not sent',
  failed: 'Not delivered',
};

function toneOf(state: InFlightState): InFlightTone {
  if (state === 'pending') return 'muted';
  return state === 'failed' ? 'error' : 'amber';
}

/**
 * The messages on their way whose own user row is already in the transcript. A prompt that opens a
 * turn gets its row the moment it is handed over (status "saved"), and a steer gets its row when
 * Claude reads it, but the host keeps listing the message until Claude has read it, which for a
 * cold start is seconds later. From the row on, the row is the message: listing it too shows it
 * twice. Only messages still on their way drop out; a message known unsent keeps its bubble, which
 * carries Recover.
 */
function shownAsRow(pending: Submission[], rows: readonly MessageRow[] | undefined): Set<string> {
  const shown = new Set<string>();
  if (!rows?.length) return shown;
  const onTheirWay = new Set(pending.filter((s) => ['pending', 'sending'].includes(itemState(s))).map((s) => s.id));
  if (onTheirWay.size === 0) return shown;
  for (const r of rows) {
    const id = r.role === 'user' ? r.details?.submissionId : undefined;
    if (id && onTheirWay.has(id)) shown.add(id);
  }
  return shown;
}

export function inFlightView(pending: Submission[], ctx: InFlightContext): InFlightView[] {
  const shown = shownAsRow(pending, ctx.rows);
  return orderInFlight(pending).filter((s) => !shown.has(s.id)).map((s) => {
    const state = itemState(s);
    const actions: InFlightAction[] = [];
    // Saved but never handed over, on a chat with no turn coming.
    const kept = s.state === 'saved' && !!ctx.quiet && ctx.quiet.now - s.createdAt >= RESEND_AFTER_MS;
    // Withdraw while Claude holds it unread, or while Helm keeps it for a chat that is not running
    // (its last try failed, say); Recover only once it is known unsent.
    if (state === 'pending' && ((s.state === 'accepted' && ctx.capabilities.withdraw) || kept)) actions.push('withdraw');
    if (state === 'uncertain' || state === 'failed') actions.push('recover');
    // A start the plan windows hold: the user may force this one send through.
    if (state === 'pending' && ctx.claudeHold) actions.push('startAnyway');
    const nextShare = state === 'pending' ? ctx.claudeHold?.nextShare : undefined;
    if (nextShare != null) actions.push('moreWeek');
    // With no wait in the queue either, it can be handed over again now.
    if (kept && !ctx.claudeHold && !ctx.held) actions.push('resend');
    return { submission: s, state, label: LABELS[state], reason: state === 'pending' ? (ctx.reason ?? nextStepLine(ctx.reader)) : null, tone: toneOf(state), actions, ...(nextShare != null ? { nextShare } : {}) };
  });
}
