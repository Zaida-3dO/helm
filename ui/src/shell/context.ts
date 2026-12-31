// The shell context: what every top-level component reaches through
// `useShell()`. One `ShellController` per app holds the selection, the command registry and the
// open dialog; it is plain TypeScript so its rules are tested under node:test.
//
// `selection` is persisted in the `selection` preference and restored at launch.
// A chat the person opens (a row, the tray, a notice, a search hit) goes through `chooseChat`; one
// Helm moves to by itself, through `select`.

import { createContext, createElement, useContext, useSyncExternalStore, type ReactNode } from 'react';
import type { Api } from '../api/client.ts';
import type { EventBus } from '../api/events.ts';
import type { ChatOps } from '../api/ops.ts';
import { panelStore } from '../panel/registry.ts';
import type { ChatStore } from '../state/store.ts';
import { keys } from '../ui/keys.ts';
import { resolveChat } from './follow.ts';
import { ChatHistory, type Direction } from './history.ts';

export interface Selection {
  chatId: string | null;
  projectId: string | null;
}

export interface SelectOptions {
  /** Open the chat scrolled to this message (search hits, saved items). */
  messageId?: string;
  /** The project the selection belongs to, when the caller knows it. */
  projectId?: string | null;
}

export interface ShellCommand {
  title: string;
  /** A chord such as "Ctrl+K" (Mod and Cmd read as Ctrl). */
  keys?: string;
  run: () => void;
}

/** A pending scroll target, read once by the chat view that opens. */
export interface FocusRequest {
  chatId: string;
  /** Null for the end of the chat. */
  messageId: string | null;
}

export const SELECTION_PREF = 'selection';
const PERSIST_DELAY_MS = 300;

export const EMPTY_SELECTION: Selection = { chatId: null, projectId: null };

/** Parse a stored selection; anything malformed reads as nothing selected. */
export function parseSelection(v: unknown): Selection {
  if (!v || typeof v !== 'object') return EMPTY_SELECTION;
  const o = v as Record<string, unknown>;
  const s = (x: unknown) => (typeof x === 'string' && x.length > 0 && x.length <= 200 ? x : null);
  return { chatId: s(o.chatId), projectId: s(o.projectId) };
}

type Listener = () => void;

export class ShellController {
  private sel: Selection = EMPTY_SELECTION;
  private dialog: string | null = null;
  private focus: FocusRequest | null = null;
  /** Changes with the chat on screen, except when the same chat goes on under another id. */
  private view = 0;
  private readonly history = new ChatHistory();
  private stepping: Promise<void> = Promise.resolve();
  /** Where the reader is in the chat on screen, answered by its view: a message, or null at the end. */
  readingAt: (() => string | null) | null = null;
  private readonly listeners = new Set<Listener>();
  private persistTimer: ReturnType<typeof setTimeout> | undefined;
  private restored = false;
  private restoreDone = false;

  readonly api: Api;
  readonly bus: EventBus;
  readonly store: ChatStore;
  readonly ops: ChatOps;

  constructor(api: Api, bus: EventBus, store: ChatStore, ops: ChatOps) {
    this.api = api;
    this.bus = bus;
    this.store = store;
    this.ops = ops;
  }

  subscribe = (l: Listener): (() => void) => {
    this.listeners.add(l);
    return () => {
      this.listeners.delete(l);
    };
  };

  private changed(): void {
    for (const l of [...this.listeners]) l();
  }

  get selection(): Selection {
    return this.sel;
  }

  /** What the chat view is keyed by: a roll over keeps it, so the view carries on as it is. */
  get viewKey(): number {
    return this.view;
  }

  get openDialogId(): string | null {
    return this.dialog;
  }

  /** Restore the persisted selection once at launch; a selection made meanwhile wins. */
  async restore(): Promise<void> {
    if (this.restored) return;
    this.restored = true;
    try {
      const v = await this.api<unknown>('preference_get', { key: SELECTION_PREF });
      if (this.sel === EMPTY_SELECTION) {
        this.sel = parseSelection(v);
        if (this.sel.chatId) this.history.visit({ chatId: this.sel.chatId, messageId: null });
        this.changed();
      }
    } catch {
      // A missing or unreadable preference means nothing selected.
    }
    this.restoreDone = true;
  }

  select = (chatId: string | null, opts: SelectOptions = {}): void => {
    const projectId = opts.projectId !== undefined ? opts.projectId : chatId === this.sel.chatId ? this.sel.projectId : null;
    const next: Selection = { chatId, projectId };
    const focus = chatId && opts.messageId ? { chatId, messageId: opts.messageId } : null;
    if (next.chatId === this.sel.chatId && next.projectId === this.sel.projectId && !focus) {
      this.focus = null;
      return;
    }
    if (chatId !== (this.history.current?.chatId ?? null) || focus) {
      this.leaveStep();
      this.history.visit(chatId ? { chatId, messageId: opts.messageId ?? null } : null);
    }
    this.focus = focus;
    this.show(next);
  };

  private show(next: Selection): void {
    if (next.chatId !== this.sel.chatId) this.view++;
    this.sel = next;
    this.changed();
    this.schedulePersist();
  }

  /** Note where the reader is. A chat they leave before it is on screen keeps the place it had. */
  private leaveStep(): void {
    if (this.readingAt && !this.focus) this.history.leave(this.readingAt());
  }

  /** Whether there is a step to go back (-1) or forward (1) to. */
  canStep(dir: Direction): boolean {
    return this.history.peek(dir) !== null;
  }

  /**
   * Back or forward, to where the reader was in that chat. A chat that rolled over since opens where
   * it lives now, and one that is gone is passed over; one that cannot be asked about opens as it
   * is. Steps asked for quickly are taken in turn.
   */
  step = (dir: Direction): Promise<void> => (this.stepping = this.stepping.then(() => this.takeStep(dir)));

  private async takeStep(dir: Direction): Promise<void> {
    for (;;) {
      const step = this.history.peek(dir);
      if (!step) break;
      const now = await resolveChat(this.ops, step.chatId).catch((e: unknown) => ((e as { code?: unknown } | null)?.code === 'not_found' ? null : step.chatId));
      if (this.history.peek(dir) !== step) return;
      if (now !== step.chatId) {
        this.history.rename(step.chatId, now);
        continue;
      }
      this.leaveStep();
      this.history.go(dir);
      this.focus = step.messageId || step.chatId === this.sel.chatId ? { ...step } : null;
      this.show({ chatId: step.chatId, projectId: null });
      panelStore.revealChat();
      return;
    }
    this.changed();
  }

  /** A chat goes on under another id: its steps go with it, and so does the window if it is on it. */
  follow(from: string, to: string): void {
    this.history.rename(from, to);
    if (this.focus?.chatId === from) this.focus = { ...this.focus, chatId: to };
    if (this.sel.chatId !== from) return;
    this.sel = { ...this.sel, chatId: to };
    this.changed();
    this.schedulePersist();
  }

  /**
   * The user picked a chat by hand (a sidebar row, a search hit, a notice's Open): show it, and make
   * room if the side panel covers it. This runs for the chat already selected too, which
   * `select` treats as no change. Selections the app makes itself go through `select` and leave the
   * panel as it is.
   */
  chooseChat = (chatId: string, opts: SelectOptions = {}): void => {
    this.select(chatId, opts);
    panelStore.revealChat();
  };

  /** Take (and clear) the scroll target for `chatId`, if one is pending. */
  takeFocus(chatId: string): FocusRequest | null {
    if (this.focus?.chatId !== chatId) return null;
    const f = this.focus;
    this.focus = null;
    return f;
  }

  private schedulePersist(): void {
    clearTimeout(this.persistTimer);
    this.persistTimer = setTimeout(() => void this.flush(), PERSIST_DELAY_MS);
  }

  /** Write the selection now (also a quit flusher). */
  async flush(): Promise<void> {
    clearTimeout(this.persistTimer);
    this.persistTimer = undefined;
    // Until the stored selection has been read, writing would replace it with an empty one.
    if (!this.restoreDone && this.sel === EMPTY_SELECTION) return;
    try {
      await this.api('preference', { key: SELECTION_PREF, value: this.sel });
    } catch {
      // Losing the selection on a failed write is harmless; the next change retries.
    }
  }

  /** Register a command in the app's one key registry (ui/keys.ts). */
  registerCommand = (id: string, cmd: ShellCommand): (() => void) =>
    keys.register({ id, title: cmd.title, defaultKeys: cmd.keys ?? null, run: cmd.run });

  openDialog = (id: string): void => {
    if (this.dialog === id) return;
    this.dialog = id;
    this.changed();
  };

  closeDialog = (id?: string): void => {
    if (this.dialog === null || (id !== undefined && this.dialog !== id)) return;
    this.dialog = null;
    this.changed();
  };
}

const ShellReactContext = createContext<ShellController | null>(null);

export function ShellProvider({ shell, children }: { shell: ShellController; children?: ReactNode }) {
  return createElement(ShellReactContext.Provider, { value: shell }, children);
}

/** The shell controller. Throws outside the frame, which is a wiring bug. */
export function useShell(): ShellController {
  const s = useContext(ShellReactContext);
  if (!s) throw new Error('useShell() outside <ShellProvider>');
  return s;
}

/** The current selection, re-rendering on change. */
export function useSelection(): Selection {
  const s = useShell();
  return useSyncExternalStore(s.subscribe, () => s.selection);
}

/** Whether dialog `id` is open, plus a closer. */
export function useDialog(id: string): { open: boolean; close: () => void } {
  const s = useShell();
  const open = useSyncExternalStore(s.subscribe, () => s.openDialogId === id);
  return { open, close: () => s.closeDialog(id) };
}
