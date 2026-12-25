// Words an input method is still working on: Windows voice typing, an East Asian keyboard. The
// browser writes them into the box itself and finds them again by the text nodes they stand in.
// Replace those nodes meanwhile and the unfinished words stay behind while the finished ones go in
// beside them, so the sentence is there twice. While words are open nothing may write to the box:
// a write waits, and is made as they close, before the next words open.

export class Composition {
  private open = false;
  private closing: ReturnType<typeof setTimeout> | null = null;
  /** In the order they were asked for; the same function asked for twice runs once. */
  private readonly waiting = new Set<() => void>();

  /** Run `write` now, or as the open words close. */
  whenClosed(write: () => void): void {
    if (this.open) this.waiting.add(write);
    else write();
  }

  isOpen(): boolean {
    return this.open;
  }

  /**
   * Follow the words written into `root`. An Enter pressed over open words is for the finished
   * sentence: left to the browser it breaks the line through them, so it is kept and handed to
   * `onEnter` once they are final. An Enter the input method takes for itself (key code 229) is
   * not one. Returns the detacher.
   */
  attach(root: EventTarget, onEnter: (e: KeyboardEvent) => void): () => void {
    let enters: KeyboardEvent[] = [];
    const start = () => {
      this.close();
      this.open = true;
    };
    const end = () => {
      enters.splice(0).forEach(onEnter);
      // The browser still places the caret after this event, so the writes follow it.
      this.closing ??= setTimeout(() => this.close(), 0);
    };
    const key = (e: Event) => {
      const k = e as KeyboardEvent;
      if (!this.open || this.closing !== null || k.key !== 'Enter' || k.keyCode === 229) return;
      k.preventDefault();
      if (!k.repeat) enters.push(k);
    };
    // The browser can erase inside open words without losing them; the editor cannot.
    const erase = (e: Event) => {
      if (this.open && this.closing === null && (e as InputEvent).inputType.startsWith('delete')) e.stopImmediatePropagation();
    };
    // `start` and `erase` run ahead of the editor's own listeners, `end` after them.
    root.addEventListener('compositionstart', start, true);
    root.addEventListener('compositionend', end);
    // Without the focus no words are open, whatever the input method last said.
    root.addEventListener('blur', end);
    root.addEventListener('keydown', key);
    root.addEventListener('beforeinput', erase, true);
    return () => {
      root.removeEventListener('compositionstart', start, true);
      root.removeEventListener('compositionend', end);
      root.removeEventListener('blur', end);
      root.removeEventListener('keydown', key);
      root.removeEventListener('beforeinput', erase, true);
      enters = [];
      this.close();
    };
  }

  private close(): void {
    if (this.closing !== null) clearTimeout(this.closing);
    this.closing = null;
    this.open = false;
    const writes = [...this.waiting];
    this.waiting.clear();
    writes.forEach((write) => write());
  }
}
