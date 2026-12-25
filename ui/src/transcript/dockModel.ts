// The activity dock's counts. Pure, so it is tested.

import type { MessageRow, ThreadState } from '../api/types.ts';
import { isLocalModelId, isPictureModelId, localWaitLabel, localWorkingLabel, pictureWorkingLabel } from '../state/localModel.ts';
import { toolKind, toolStatus, toolTarget } from './toolKinds.ts';
import { filesEdited } from './recapText.ts';
import { formatElapsed, plainElapsed } from './workBlocks.ts';

/**
 * The dock's right-hand clock. It times the whole turn, while the step line beside the status has its
 * own timer that starts over with every step, so the two never read as one number disagreeing with itself.
 */
export function turnClockText(elapsedMs: number): string {
  return `turn ${formatElapsed(Math.max(0, elapsedMs))}`;
}

/**
 * The background chip's tasks: shells only. Background subagents are counted once, by the
 * subagent roster chip beside it, never again as "background".
 */
export function backgroundShells(thread: Pick<ThreadState, 'backgroundTasks'>): ThreadState['backgroundTasks'] {
  return thread.backgroundTasks.filter((t) => t.kind !== 'agent');
}

/** The dock stays up while a turn runs, a background shell runs or a subagent works. */
export function dockShown(live: boolean, thread: Pick<ThreadState, 'backgroundTasks' | 'subagentsRunning'>): boolean {
  return live || backgroundShells(thread).length > 0 || (thread.subagentsRunning ?? 0) > 0;
}

export interface DockState {
  key: 'loading' | 'held' | 'starting' | 'stopping' | 'compacting' | 'waiting' | 'model-waiting' | 'working' | 'subagents' | 'background';
  /** Line 1's state. */
  label: string;
  /** What follows it, when there is something to say. */
  detail: string | null;
}

/** The chat's own record, only what the dock needs about local model work. */
export interface DockLocal {
  model: string | null;
  /** The model's display name where it is known, so the line names the model it waits on. */
  name?: string | null;
  /** Set by the host while the turn waits queued at the model server; null when it does not. */
  localAhead: number | null;
  /** The turn may not start yet: the waiting message itself says why and offers the way on. */
  hold?: boolean;
}

/** Line 1 of the dock: what the chat is doing now. `local` (the chat's model id and queue state)
 * lets a local chat say it is waiting behind other work, or that the model is on it now. */
export function dockState(
  status: string,
  thread: Pick<ThreadState, 'compacting' | 'interactions' | 'liveTools' | 'subagentsRunning'> & { loading?: ThreadState['loading'] },
  local?: DockLocal,
): DockState {
  // A local model being made ready for the turn ("Loading qwen3:8b…"): the host clears it on the first output.
  if (thread.loading && (status === 'starting' || status === 'running')) return { key: 'loading', label: thread.loading.text, detail: null };
  const onLocal = local !== undefined && isLocalModelId(local.model);
  const picture = local !== undefined && isPictureModelId(local.model);
  if (status === 'starting' && local?.hold) return { key: 'held', label: 'Waiting to start', detail: null };
  if (status === 'starting') return { key: 'starting', label: 'Starting agent', detail: 'Preparing your session' };
  if (status === 'stopping') return { key: 'stopping', label: 'Stopping safely', detail: null };
  if (status === 'running') {
    if (thread.compacting) return { key: 'compacting', label: 'Compacting conversation', detail: thread.compacting.retrying ? 'Retrying' : null };
    // A card the question gate is still checking is not waiting on the user yet: only count
    // cards the user can actually answer.
    if (thread.interactions.some((i) => i.gate?.state !== 'checking')) return { key: 'waiting', label: 'Waiting for you', detail: 'Answer the card to carry on' };
    // The model server answers one request at a time: say when this chat is the one waiting.
    if (onLocal && local.localAhead != null) return { key: 'model-waiting', label: localWaitLabel(local.localAhead, local.name), detail: null };
    // A picture chat runs no agent: its turn is ComfyUI making the picture.
    if (picture) return { key: 'working', label: pictureWorkingLabel(local.name), detail: null };
    const n = thread.subagentsRunning ?? 0;
    return { key: 'working', label: onLocal ? localWorkingLabel(local.name) : 'Working', detail: n > 0 ? `${n} subagent${n === 1 ? '' : 's'} working` : null };
  }
  if ((thread.subagentsRunning ?? 0) > 0) return { key: 'subagents', label: 'Subagents working', detail: 'The turn has ended; its agents carry on' };
  return { key: 'background', label: 'Background work', detail: 'The agent continues when each one exits' };
}

/** What the settled line says about the chat's last turn. */
export interface FinishedTurn {
  /** From the turn's first output to the end of its run (the span the "Worked for" row shows); a one-step reply is timed from the message. */
  elapsedMs: number;
  /** The tool calls the turn made, in order. */
  tools: MessageRow[];
  /** How many different files they changed. */
  edits: number;
  /** The turn has a work group in the transcript, whose line says how long it took. */
  worked: boolean;
}

/**
 * The last turn of a chat, when it ended with a reply: the line the dock keeps once nothing runs.
 * A turn that is still going, failed or was stopped has nothing to settle, so there is no line.
 * The turn ends where its run ended (`runEndedAt`) when that is known and not before its last row,
 * since the final reply streams after its row is stamped.
 */
export function finishedTurn(rows: readonly MessageRow[], runEndedAt: number | null = null): FinishedTurn | null {
  let u = rows.length - 1;
  while (u >= 0 && !(rows[u]!.role === 'user' && rows[u]!.details?.mode !== 'steer')) u--;
  if (u < 0) return null;
  const work = rows.slice(u + 1);
  const failedOrStopped = work.some((r) => r.status === 'error' || r.status === 'interrupted' || r.status === 'streaming' || r.status === 'saved');
  if (work.length === 0 || failedOrStopped || !work.some((r) => r.role === 'assistant' && r.text.trim())) return null;
  const tools = work.filter((r) => r.role === 'toolResult');
  if (tools.some((r) => toolStatus(r) === 'running')) return null;
  const start = (work.length > 1 ? work[0]! : rows[u]!).timestamp;
  const lastRow = work[work.length - 1]!.timestamp;
  return {
    elapsedMs: Math.max(0, (runEndedAt !== null && runEndedAt >= lastRow ? runEndedAt : lastRow) - start),
    tools,
    edits: new Set(tools.filter((r) => toolKind(r.toolName) === 'edit' && toolStatus(r) !== 'failed').map((r) => toolTarget(r) ?? `row:${r.id}`)).size,
    worked: tools.length > 0 || work.some((r) => r.role === 'assistant' && !r.text.trim() && r.thinking.trim() !== ''),
  };
}

/** What the settled line says after "Finished": the time, unless the work group says it, and the files edited. */
export function finishedWords(t: Pick<FinishedTurn, 'elapsedMs' | 'edits' | 'worked'>): string {
  return `${!t.worked && t.elapsedMs >= 1000 ? ` in ${plainElapsed(t.elapsedMs)}` : ''}${t.edits > 0 ? ` · ${filesEdited(t.edits)}` : ''}`;
}

export interface DockActivity {
  /** What the chat is doing while no tool runs. */
  phase: 'thinking' | 'writing' | 'subagents' | 'model';
  /** Line 2's words. */
  label: string;
  /** When this phase began, for the ticking time beside it. */
  since: number;
  /** The newest thing it said or thought, for line 1 (the narration). */
  narration: string | null;
}

/** The last line of a block of text with anything in it, trimmed of list and heading marks. */
export function lastLine(text: string): string | null {
  const lines = text.split(String.fromCharCode(10));
  for (let i = lines.length - 1; i >= 0; i--) {
    const l = lines[i]!.replace(/^(?:[#>*-]+|\d+[.)])\s*/, '').trim();
    if (l) return l.length > 160 ? `${l.slice(0, 159)}…` : l;
  }
  return null;
}

/**
 * What a running chat is doing when no tool runs, so the dock never reads as stalled: thinking,
 * writing the reply, waiting on subagents, or waiting for the model to answer. `since` is when that
 * phase began, so the dock can show a time that keeps ticking.
 */
export function dockActivity(
  rows: readonly MessageRow[],
  thread: Pick<ThreadState, 'subagents' | 'subagentsRunning'>,
  turnStartedAt: number | null,
  /** The host's queue note for a local chat (the chat record's `localAhead`); null or absent
   * when the chat is not waiting at its model server. */
  localAhead?: number | null,
  /** The chat's model by its display name, so a wait names the model it waits on. */
  modelName?: string | null,
): DockActivity {
  const last = rows[rows.length - 1];
  if (last && last.role === 'assistant' && last.status === 'streaming') {
    if (last.text.trim()) return { phase: 'writing', label: 'Writing the reply', since: last.timestamp, narration: lastLine(last.text) };
    if (last.thinking.trim()) return { phase: 'thinking', label: 'Thinking', since: last.timestamp, narration: lastLine(last.thinking) };
  }
  const n = thread.subagentsRunning ?? 0;
  if (n > 0) {
    const running = (thread.subagents ?? []).filter((s) => s.status === 'running');
    const since = running.length > 0 ? Math.min(...running.map((s) => s.startedAt)) : (last?.timestamp ?? turnStartedAt ?? 0);
    return { phase: 'subagents', label: `Waiting on ${n} ${n === 1 ? 'subagent' : 'subagents'}`, since, narration: null };
  }
  // Between steps: a tool just finished, or nothing has come back yet. A local chat the host
  // flagged as queued says so with its place in line, instead of the plain "waiting" sentence.
  const since = last && last.status !== 'streaming' && last.role !== 'user' ? last.timestamp : (turnStartedAt ?? last?.timestamp ?? 0);
  if (localAhead != null) return { phase: 'model', label: localWaitLabel(localAhead, modelName), since, narration: null };
  return { phase: 'model', label: last?.role === 'toolResult' ? 'Thinking about the result' : 'Waiting for the model', since, narration: null };
}
