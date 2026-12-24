// What the graphics-card lock says, from the host's lock view: the sentences Settings and the model
// picker's padlock show. Pure, so it is tested without a window.

import { activeHold } from '../composer/gpuHold.ts';
import type { LockView } from './api.ts';

/** "21:04", in the user's own clock. */
export function clockTime(ms: number): string {
  const d = new Date(ms);
  const two = (n: number) => String(n).padStart(2, '0');
  return `${two(d.getHours())}:${two(d.getMinutes())}`;
}

/** The plain sentence for why local models are unloaded; it leads what the padlock and Settings say. */
export function lockSentence(v: LockView): string {
  if (v.state === 'game') return `Local models are unloaded while ${v.game ?? 'a game'} runs`;
  return v.since !== undefined ? `Local models are unloaded since ${clockTime(v.since)}` : 'Local models are unloaded';
}

/** The sentence under it: when they come back. */
export function comeBackSentence(v: Pick<LockView, 'state' | 'liftMinutes'>): string {
  if (v.state === 'game') {
    const n = v.liftMinutes;
    return `They come back ${n} minute${n === 1 ? '' : 's'} after it closes, or turn them back on here.`;
  }
  return 'They stay off until you turn them back on.';
}

/** The model picker's padlock while the graphics card is reserved. */
export interface PadlockView {
  /** Why, who holds the card and until when, one sentence each. */
  lines: string[];
  /** Local models are unloaded, so the padlock can offer to turn them back on. A chat's note that
   *  it is using the card unloads nothing: there is nothing to turn on. */
  canTurnOn: boolean;
}

/** What the padlock says at `now`, or null while the card is free. */
export function padlock(view: LockView | null, now: number): PadlockView | null {
  if (!view) return null;
  const locked = view.state !== 'on';
  const hold = activeHold(view, now);
  if (!locked && !hold) return null;
  return {
    lines: [
      ...(locked ? [`${lockSentence(view)}.`, comeBackSentence(view)] : []),
      ...(hold ? [`${hold.reason}.`, `Held${view.holdBy ? ` by “${view.holdBy}”` : ''} until ${clockTime(hold.until)}.`] : []),
    ],
    canTurnOn: locked,
  };
}

/** The two lines of the confirm dialog's body. */
export function unloadConfirmLines(restartTask?: string): [string, string] {
  const task = restartTask ? `, the restart task "${restartTask}" is paused` : '';
  return ['This stops all running local-model chats. Unload?', `Strata and Ollama unload their models${task} and nothing loads a model until you turn them back on.`];
}
