// What following a roll over touches in the running window (follow.ts holds the rules).

import { panelStore } from '../panel/registry.ts';
import { scrollMemory } from '../transcript/scrollMemory.ts';
import type { ChatRecord, ThreadState } from '../api/types.ts';
import type { ShellController } from './context.ts';
import type { RollOverDeps } from './follow.ts';
import type { Flushers } from './quit.ts';

const taken = new Set<string>();

/**
 * The side panel tabs and the reading place of the old session become the successor's. Once for
 * a pair, so a restored old chat keeps whatever is opened in it afterwards.
 */
export function inherit(from: string, to: string): void {
  const pair = `${from}>${to}`;
  if (taken.has(pair)) return;
  taken.add(pair);
  scrollMemory.carry(from, to);
  panelStore.carry(from, to);
}

export function rollOverDeps(shell: ShellController, flushers: Flushers): RollOverDeps<{ chat: ChatRecord; thread: ThreadState }> {
  return {
    load: (id) => shell.ops.get(id),
    flush: () => flushers.flushAll(),
    saveDraft: (id, text, revision) => shell.ops.saveDraft(id, text, revision),
    // All in one go: React draws them together.
    move: (from, next) => {
      shell.store.carry(from, next.chat, next.thread);
      inherit(from, next.chat.id);
      shell.follow(from, next.chat.id);
    },
  };
}
