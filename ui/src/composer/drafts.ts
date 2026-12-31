// Draft saving. The draft is saved DRAFT_DEBOUNCE_MS after the last edit,
// with revision max(now, prev + 1). The host refuses anything not newer than what it holds, so a
// stale writer cannot overwrite newer text. A send clears the draft unless a newer revision was
// written after the send began.

export const DRAFT_DEBOUNCE_MS = 250;

export function nextRevision(prev: number, now: number): number {
  return Math.max(now, prev + 1);
}

export interface Timers {
  now(): number;
  set(f: () => void, ms: number): unknown;
  clear(h: unknown): void;
}

export const realTimers: Timers = {
  now: () => Date.now(),
  set: (f, ms) => setTimeout(f, ms),
  clear: (h) => clearTimeout(h as ReturnType<typeof setTimeout>),
};

export type SaveFn = (text: string, revision: number) => Promise<unknown>;

export class DraftSaver {
  /** The newest revision this composer has assigned. */
  revision: number;
  private text: string;
  /** The text the host was last given, or gave. */
  saved: string;
  private timer: unknown = null;
  private dirty = false;
  private readonly save: SaveFn;
  private readonly timers: Timers;

  constructor(initialText: string, initialRevision: number, save: SaveFn, timers: Timers = realTimers) {
    this.save = save;
    this.timers = timers;
    this.text = initialText;
    this.saved = initialText;
    this.revision = initialRevision;
  }

  /** Record an edit; the save fires DRAFT_DEBOUNCE_MS after the last one. */
  edit(text: string): void {
    this.text = text;
    this.revision = nextRevision(this.revision, this.timers.now());
    this.dirty = true;
    if (this.timer !== null) this.timers.clear(this.timer);
    this.timer = this.timers.set(() => void this.flush(), DRAFT_DEBOUNCE_MS);
  }

  /** Save now if anything is unsaved (used on quit and on chat switch). */
  async flush(): Promise<void> {
    if (this.timer !== null) {
      this.timers.clear(this.timer);
      this.timer = null;
    }
    if (!this.dirty) return;
    this.dirty = false;
    this.saved = this.text;
    try {
      await this.save(this.text, this.revision);
    } catch {
      // A stale refusal means a newer draft is stored; nothing to do. Other failures retry on the
      // next edit.
    }
  }

  /** The text typed but not yet saved, or null when everything typed is saved. */
  unsaved(): string | null {
    return this.dirty ? this.text : null;
  }

  /** Start a send: returns a token to pass to `sent`. */
  beginSend(): number {
    return this.revision;
  }

  /**
   * The send succeeded. Clears the draft (returns true) unless a newer revision exists than the one
   * the send began at, in which case the newer text stays. `sameText` says the editor still holds
   * exactly the sent text: an edit event that landed after the send began without changing the
   * text (the editor reports changes asynchronously) does not count as newer text.
   */
  sent(token: number, sameText = false): boolean {
    if (this.revision !== token && !sameText) return false;
    this.text = '';
    this.revision = nextRevision(this.revision, this.timers.now());
    this.dirty = true;
    void this.flush();
    return true;
  }

  dispose(): void {
    if (this.timer !== null) this.timers.clear(this.timer);
    this.timer = null;
  }
}

/**
 * `base` was to become `next`, but the box holds `typed` by now: the words typed since stay. They
 * stay alone where `next` clears the draft (a send took `base` with it), and stand before whatever
 * `next` adds to `base` (a recovered message). Any other `next` is older than what was typed.
 */
export function withTyped(base: string, next: string, typed: string): string {
  if (typed === base || typed === '') return next;
  if (next === '') return typed.startsWith(base) ? typed.slice(base.length).trimStart() : typed;
  if (!next.startsWith(base) || typed.startsWith(next)) return typed;
  return base.trim() ? typed + next.slice(base.length) : `${typed}\n\n${next}`;
}

/**
 * A draft the host holds under a newer revision than the composer's own (Recover to draft,
 * Withdraw, a roll over's hand-over). Returns the text the editor should now show, or null when
 * the editor keeps what it has: the chat has rolled over and the reader typed in the last
 * moments before the host moved the draft on. That text is saved again as newer than the host's
 * revision, so it survives in the old chat for the window to carry to the successor as it
 * follows. The host's emptying of a rolled-over chat's draft leaves the box as it is too: the
 * box goes on to the successor, and must not blink empty on the way. Nothing newer than the
 * composer's revision: null as well.
 *
 * `composing` is the box's text while an input method holds unfinished words in it, else null.
 * They are the newest text there is, so the host's draft is fitted around them.
 */
export function takeHostDraft(
  saver: DraftSaver,
  chat: { draft: string; draftRevision: number; nextSessionId: string | null },
  composing: string | null = null,
): string | null {
  if (chat.draftRevision <= saver.revision) return null;
  const shown = composing === null ? chat.draft : withTyped(saver.saved, chat.draft, composing);
  const typed = chat.nextSessionId ? (composing ?? saver.unsaved()) : shown === composing ? composing : null;
  saver.revision = chat.draftRevision;
  saver.saved = chat.draft;
  if (typed !== null) {
    saver.edit(typed);
    return null;
  }
  return chat.nextSessionId && chat.draft === '' ? null : shown;
}
