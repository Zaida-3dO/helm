// The window's back and forward list, as a browser keeps one: each chat opened is a step, and so is
// a jump to a message. A step remembers where the reader was when they left it. It lives as long
// as the window and is not saved. The new-chat page is no step: going back from it returns to the
// chat it was opened from.

export interface Step {
  chatId: string;
  /** The message to return to; null for the end of the chat. */
  messageId: string | null;
}

export type Direction = -1 | 1;

const MAX_STEPS = 100;

const sameStep = (a: Step | undefined, b: Step): boolean => a?.chatId === b.chatId && a.messageId === b.messageId;

export class ChatHistory {
  private steps: Step[] = [];
  private at = -1;
  /** The window shows something that is no step (the new-chat page). */
  private away = false;

  /** The step on screen. */
  get current(): Step | null {
    return this.away ? null : (this.steps[this.at] ?? null);
  }

  /** The reader is about to leave the step on screen, reading at `messageId`. */
  leave(messageId: string | null): void {
    if (this.current) this.steps[this.at] = { ...this.current, messageId };
  }

  /** Something new is opened (null: the new-chat page). What lay ahead is forgotten. */
  visit(step: Step | null): void {
    this.away = step === null;
    if (!step) return;
    const kept = this.steps.slice(0, this.at + 1);
    if (sameStep(kept[kept.length - 1], step)) kept.pop();
    this.steps = [...kept, step].slice(-MAX_STEPS);
    this.at = this.steps.length - 1;
  }

  peek(dir: Direction): Step | null {
    return this.steps[this.target(dir)] ?? null;
  }

  go(dir: Direction): void {
    if (!this.peek(dir)) return;
    this.at = this.target(dir);
    this.away = false;
  }

  /** The chat goes on under another id (a roll over), or is gone (null). */
  rename(from: string, to: string | null): void {
    const kept: Step[] = [];
    let at = -1;
    this.steps.forEach((s, i) => {
      const step = s.chatId !== from ? s : to === null ? null : { ...s, chatId: to };
      // Two steps that now show the same thing are one.
      if (step && !sameStep(kept[kept.length - 1], step)) kept.push(step);
      if (i <= this.at) at = kept.length - 1;
    });
    if (this.current?.chatId === from && to === null) this.away = true;
    this.steps = kept;
    this.at = at;
  }

  private target(dir: Direction): number {
    return this.away && dir === -1 ? this.at : this.at + dir;
  }
}
