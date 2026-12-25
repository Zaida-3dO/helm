// A chat that archives itself ends its turn, but not while the rest of its step is still running:
// the interrupt would cut those calls off (a hand-off message sent beside the archive call, say).
// This holds the interrupt back until every other call has returned. The host decides whether the
// chat is archived once the turn is over, from what those calls returned; when one of them failed
// the turn is not ended at all, so the chat sees the failure and can put it right.

/** What the hold needs to know about the turn's tool calls. */
export interface StepView {
  /** The tool calls running now. */
  open(): Iterable<string>;
  /** The calls of the assistant message that made `id`, itself included. */
  stepOf(id: string): readonly string[];
  /** An assistant message is still being written, so it may yet name more calls. */
  streaming(): boolean;
  /** The call ended with an error. */
  failed(id: string): boolean;
}

export interface HoldOptions {
  /** How long nothing else may be running before the turn is ended (default 100 ms). */
  settleMs?: number;
  /** How long to wait for the archive call itself to show up as a running call (default 3 s). */
  graceMs?: number;
}

export class SelfArchiveHold {
  private call: string | undefined;
  /** The archive call has been seen running, so what comes after it is its step. */
  private seen = false;
  private graceOver = false;
  private settleTimer: NodeJS.Timeout | undefined;
  private graceTimer: NodeJS.Timeout | undefined;

  private readonly view: StepView;
  private readonly endTurn: (toolCallId: string | undefined) => void;
  private readonly o: HoldOptions;

  constructor(view: StepView, endTurn: (toolCallId: string | undefined) => void, o: HoldOptions = {}) {
    this.view = view;
    this.endTurn = endTurn;
    this.o = o;
  }

  /** A self-archive call has been answered with `archivePending`: end the turn when its step is done. */
  request(toolCallId: string | undefined): void {
    this.clear();
    // Without the call's id there is no telling which calls are its own: end the turn as it always did.
    if (!toolCallId) return this.endTurn(undefined);
    this.call = toolCallId;
    this.graceTimer = setTimeout(() => {
      this.graceOver = true;
      this.check();
    }, this.o.graceMs ?? 3000);
    this.graceTimer.unref();
    this.check();
  }

  /** Something changed (a call started or ended, a message finished): look again. */
  check(): void {
    const id = this.call;
    if (!id) return;
    clearTimeout(this.settleTimer);
    this.settleTimer = undefined;
    if (!this.quiet(id)) return;
    // Quiet for a moment, so a call of the same message that is still on its way is seen first.
    this.settleTimer = setTimeout(() => this.finish(), this.o.settleMs ?? 100);
    this.settleTimer.unref();
  }

  /** The turn ended, the chat read a message it has to answer first, or the worker is going: nothing is held any more. */
  clear(): void {
    this.call = undefined;
    this.seen = false;
    this.graceOver = false;
    clearTimeout(this.settleTimer);
    clearTimeout(this.graceTimer);
    this.settleTimer = undefined;
    this.graceTimer = undefined;
  }

  /** No other call is running, no message is being written, and the archive call itself is known. */
  private quiet(id: string): boolean {
    const open = [...this.view.open()];
    if (open.includes(id)) this.seen = true;
    if (!this.seen && !this.graceOver) return false;
    return !this.view.streaming() && open.every((c) => c === id);
  }

  private finish(): void {
    const id = this.call;
    if (!id || !this.quiet(id)) return;
    this.clear();
    // A call of the step failed: the turn goes on, so the chat reads the error itself.
    if (this.view.stepOf(id).some((c) => c !== id && this.view.failed(c))) return;
    this.endTurn(id);
  }
}
