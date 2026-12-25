// The notices, top right of the chat: the newest first, three at most, then "and 2 more". A notice
// stays 6 s, or 12 s when it carries a button, and waits while the pointer or the keyboard is on it;
// a failure stays until it is closed. A newer notice about the same thing (its `key`) takes the old
// one's place. Show one only when the person can act on it, asked for it, or something failed.

import type { Tone } from './parts.tsx';

export type ToastKind = 'error' | 'info' | 'restored' | 'undo' | 'reorganize';

export const TOAST_MS = 6_000;
export const TOAST_WITH_BUTTON_MS = 12_000;
export const TOASTS_SHOWN = 3;
/** More than this many failures nobody closed: the oldest go. */
const TOASTS_KEPT = 20;

/** The kinds of which only the newest is ever worth showing. */
const ONE_AT_A_TIME: readonly ToastKind[] = ['restored', 'undo', 'reorganize'];

export interface ToastSpec {
  kind: ToastKind;
  /** The glyph: a failure draws a warning and the rest an info mark by default. */
  icon?: 'archive' | 'settings';
  /** What it says of itself by colour; a failure is always `danger`. */
  tone?: Tone;
  /** The bold line. */
  text: string;
  /** One muted line under it. */
  detail?: string;
  /** Where pressing the bold line goes. */
  open?: () => void;
  action?: { label: string; hint?: string; run: () => void };
  /** What the notice is about: a newer one with the same key replaces it. Its text by default. */
  key?: string;
  /** How long it stays, when neither usual time fits. */
  ttlMs?: number;
}

export interface LiveToast extends ToastSpec {
  id: number;
  expiresAt: number;
}

export interface ToastView {
  shown: readonly LiveToast[];
  /** How many more wait behind them. */
  more: number;
}

type Listener = () => void;
const NONE: ToastView = { shown: [], more: 0 };

export class ToastSlot {
  /** Newest first. */
  private live: LiveToast[] = [];
  private seq = 0;
  private readonly listeners = new Set<Listener>();
  private snapshot: ToastView = NONE;
  private timer: ReturnType<typeof setTimeout> | undefined;
  private heldAt: number | null = null;
  private readonly now: () => number;

  constructor(now: () => number = Date.now) {
    this.now = now;
  }

  subscribe = (l: Listener): (() => void) => {
    this.listeners.add(l);
    return () => {
      this.listeners.delete(l);
    };
  };

  /** What is on screen. */
  view = (): ToastView => this.snapshot;

  /** The newest notice, or null. */
  current = (): LiveToast | null => this.snapshot.shown[0] ?? null;

  private recompute(): void {
    const t = this.now();
    if (this.heldAt === null) this.live = this.live.filter((x) => x.expiresAt > t);
    const shown = this.live.slice(0, TOASTS_SHOWN);
    const more = this.live.length - shown.length;
    if (more !== this.snapshot.more || shown.length !== this.snapshot.shown.length || shown.some((x, i) => x !== this.snapshot.shown[i])) {
      this.snapshot = shown.length === 0 ? NONE : { shown, more };
      for (const l of [...this.listeners]) l();
    }
    clearTimeout(this.timer);
    const next = Math.min(...this.live.map((x) => x.expiresAt));
    if (this.heldAt === null && Number.isFinite(next)) this.timer = setTimeout(() => this.recompute(), Math.max(0, next - t) + 5);
  }

  /** Show a notice. Returns its id. */
  show(spec: ToastSpec): number {
    const id = ++this.seq;
    const about = (x: ToastSpec) => (ONE_AT_A_TIME.includes(x.kind) ? x.kind : (x.key ?? x.text));
    const ttl = spec.ttlMs ?? (spec.kind === 'error' ? Infinity : spec.action || spec.open ? TOAST_WITH_BUTTON_MS : TOAST_MS);
    this.live = [{ ...spec, id, expiresAt: (this.heldAt ?? this.now()) + ttl }, ...this.live.filter((x) => about(x) !== about(spec))].slice(0, TOASTS_KEPT);
    this.recompute();
    return id;
  }

  dismiss(id: number): void {
    this.live = this.live.filter((x) => x.id !== id);
    if (this.live.length === 0) this.heldAt = null;
    this.recompute();
  }

  dismissAll(): void {
    this.live = [];
    this.heldAt = null;
    this.recompute();
  }

  /** The pointer or the keyboard is on the notices: their time stands still until it leaves. */
  hold(on: boolean): void {
    if (on === (this.heldAt !== null)) return;
    if (on) this.heldAt = this.now();
    else {
      const waited = this.now() - this.heldAt!;
      this.heldAt = null;
      this.live = this.live.map((x) => ({ ...x, expiresAt: x.expiresAt + waited }));
    }
    this.recompute();
  }

  /** Re-check expiry (the timer does this; tests call it with a fake clock). */
  tick(): void {
    this.recompute();
  }
}

/** The app's notices. `toast.show({kind: 'error', text})` from anywhere. */
export const toast = new ToastSlot();
