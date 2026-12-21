// What the reader does with a message while it is on screen, reported once per view: a row shown
// in Spanish for at least four seconds with the window in front counts as seen, and the words
// looked up and the selections translated ride along. A view ends when the row leaves the
// screen, the chat closes, or a minute has passed.

import type { EsViewEvent } from './api.ts';

export const SEEN_MS = 4_000;
export const VIEW_MAX_MS = 60_000;

interface Entry {
  chatId: string;
  rowId: number;
  started: number;
  /** When the row last became visible with the window in front; null while it is not. */
  since: number | null;
  /** Milliseconds counted before `since`. */
  acc: number;
  hovered: Set<string>;
  spans: string[];
}

export class ViewTracker {
  private readonly entries = new Map<number, Entry>();
  private focused = true;
  private readonly send: (e: EsViewEvent) => void;
  private readonly now: () => number;

  constructor(send: (e: EsViewEvent) => void, now: () => number = Date.now) {
    this.send = send;
    this.now = now;
  }

  private open(chatId: string, rowId: number): Entry {
    let e = this.entries.get(rowId);
    if (!e) {
      const t = this.now();
      e = { chatId, rowId, started: t, since: this.focused ? t : null, acc: 0, hovered: new Set(), spans: [] };
      this.entries.set(rowId, e);
    }
    return e;
  }

  private close(e: Entry): void {
    const t = this.now();
    const shown = e.acc + (e.since !== null ? t - e.since : 0);
    const seen = shown >= SEEN_MS;
    if (!seen && e.hovered.size === 0 && e.spans.length === 0) return;
    this.send({ chatId: e.chatId, messageId: e.rowId, seen, hovered: [...e.hovered], spans: [...e.spans] });
  }

  /** The row came on screen. */
  enter(chatId: string, rowId: number): void {
    this.open(chatId, rowId);
  }

  /** The row left the screen (or was drawn away): its view ends. */
  leave(rowId: number): void {
    const e = this.entries.get(rowId);
    if (!e) return;
    this.entries.delete(rowId);
    this.close(e);
  }

  /** The reader looked a word up; once per dictionary form per view. */
  hover(chatId: string, rowId: number, lemma: string): void {
    if (lemma) this.open(chatId, rowId).hovered.add(lemma);
  }

  /** The reader translated a selection. */
  span(chatId: string, rowId: number, text: string): void {
    const e = this.open(chatId, rowId);
    if (text && !e.spans.includes(text)) e.spans.push(text);
  }

  /** The window came to the front or went behind: time only counts while it is in front. */
  setFocused(focused: boolean): void {
    if (focused === this.focused) return;
    this.focused = focused;
    const t = this.now();
    for (const e of this.entries.values()) {
      if (!focused && e.since !== null) {
        e.acc += t - e.since;
        e.since = null;
      } else if (focused && e.since === null) {
        e.since = t;
      }
    }
  }

  /** Ends the views that have run a minute and starts the next ones. Called now and then. */
  sweep(): void {
    const t = this.now();
    for (const e of [...this.entries.values()]) {
      if (t - e.started < VIEW_MAX_MS) continue;
      this.entries.delete(e.rowId);
      this.close(e);
      const next = this.open(e.chatId, e.rowId);
      next.started = t;
    }
  }

  /** Ends every view (the page is going away). */
  endAll(): void {
    for (const id of [...this.entries.keys()]) this.leave(id);
  }

  /** Ends the views of one chat (the chat closed). */
  endChat(chatId: string): void {
    for (const e of [...this.entries.values()]) if (e.chatId === chatId) this.leave(e.rowId);
  }
}

// ---- The browser side: one observer for every row shown in Spanish ----

interface Watched {
  tracker: ViewTracker;
  chatId: string;
  rowId: number;
}

const watched = new Map<Element, Watched>();
let observer: IntersectionObserver | null = null;

function shared(): IntersectionObserver | null {
  if (observer) return observer;
  if (typeof IntersectionObserver === 'undefined') return null;
  observer = new IntersectionObserver(
    (changes) => {
      for (const c of changes) {
        const w = watched.get(c.target);
        if (!w) continue;
        if (c.isIntersecting) w.tracker.enter(w.chatId, w.rowId);
        else w.tracker.leave(w.rowId);
      }
    },
    { threshold: 0.3 },
  );
  return observer;
}

/** Watches one row element until the returned function is called, which ends its view. */
export function observeRow(el: Element, tracker: ViewTracker, chatId: string, rowId: number): () => void {
  const o = shared();
  if (!o) return () => {};
  watched.set(el, { tracker, chatId, rowId });
  o.observe(el);
  return () => {
    o.unobserve(el);
    watched.delete(el);
    tracker.leave(rowId);
  };
}

/** Keeps a tracker's clock honest: window focus, a minute's sweep, and the page closing. Returns the stop. */
export function runTracker(tracker: ViewTracker): () => void {
  const focus = () => tracker.setFocused(document.hasFocus() && document.visibilityState === 'visible');
  const end = () => tracker.endAll();
  focus();
  window.addEventListener('focus', focus);
  window.addEventListener('blur', focus);
  document.addEventListener('visibilitychange', focus);
  window.addEventListener('pagehide', end);
  const timer = window.setInterval(() => tracker.sweep(), 5_000);
  return () => {
    window.removeEventListener('focus', focus);
    window.removeEventListener('blur', focus);
    document.removeEventListener('visibilitychange', focus);
    window.removeEventListener('pagehide', end);
    window.clearInterval(timer);
  };
}
