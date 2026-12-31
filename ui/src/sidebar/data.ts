// The sidebar's data holder: projects and the chat rows the window holds, per-view paging, and
// the event wiring (the `project`, `sidebar`, `board_sync` and `chat` events).
// React reads it through useSyncExternalStore; every change replaces `snapshot`.

import type { EventBus } from '../api/events.ts';
import { isLocalModelId } from '../state/localModel.ts';
import type { ProjectNode, ProjectOps, SidebarRow, SidebarView, BoardSyncState } from '../api/projects.ts';
import type { AttentionSummary, ChatRecord } from '../api/types.ts';
import { rowAttention } from './status.ts';
import { loadMore } from './paging.ts';

export interface ViewPaging {
  cursor: string | null;
  complete: boolean;
  loading: boolean;
  error: string | null;
  started: boolean;
}

export interface SidebarSnapshot {
  projects: ProjectNode[];
  rows: SidebarRow[];
  paging: Record<SidebarView, ViewPaging>;
  /** Closed projects: their chats are not drawn, and a row in one is never a loose row. */
  closed: ReadonlySet<string>;
  sync: BoardSyncState | null;
  error: string | null;
  needsYou: ReadonlySet<string>;
  /** Quiet chats the idle check thinks still need you, by chat id, with its reason. */
  flagged: ReadonlyMap<string, string>;
  /** The whole attention summary (null until the first read), for the nav count, the Workspace
   *  status popover and the Needs attention inbox. */
  attention: AttentionSummary | null;
}

const freshPaging = (): ViewPaging => ({ cursor: null, complete: false, loading: false, error: null, started: false });

export class SidebarData {
  private projects = new Map<string, ProjectNode>();
  private projectOrder: string[] = [];
  private closedIds = new Set<string>();
  private rows = new Map<string, SidebarRow>();
  private paging: Record<SidebarView, ViewPaging> = {
    projects: freshPaging(),
    activity: freshPaging(),
    archived: freshPaging(),
  };
  private sync: BoardSyncState | null = null;
  private needsYou: ReadonlySet<string> = new Set();
  private flagged: ReadonlyMap<string, string> = new Map();
  private summary: AttentionSummary | null = null;
  private error: string | null = null;
  private listeners = new Set<() => void>();
  snapshot: SidebarSnapshot = this.make();

  private readonly ops: ProjectOps;

  constructor(ops: ProjectOps) {
    this.ops = ops;
  }

  subscribe = (l: () => void): (() => void) => {
    this.listeners.add(l);
    return () => this.listeners.delete(l);
  };

  getSnapshot = (): SidebarSnapshot => this.snapshot;

  private make(): SidebarSnapshot {
    return {
      projects: this.projectOrder.map((id) => this.projects.get(id)!).filter(Boolean),
      rows: [...this.rows.values()],
      paging: { ...this.paging },
      closed: this.closedIds,
      sync: this.sync,
      error: this.error,
      needsYou: this.needsYou,
      flagged: this.flagged,
      attention: this.summary,
    };
  }

  private emit(): void {
    this.snapshot = this.make();
    for (const l of this.listeners) l();
  }

  async loadProjects(): Promise<void> {
    try {
      const all = await this.ops.list(true, true);
      const list = all.filter((p) => !p.closed);
      this.projects = new Map(list.map((p) => [p.id, p]));
      this.projectOrder = list.map((p) => p.id);
      this.closedIds = new Set(all.filter((p) => p.closed).map((p) => p.id));
      this.dropClosedRows();
      this.error = null;
    } catch (e) {
      this.error = errorText(e);
    }
    this.emit();
  }

  project(p: ProjectNode): void {
    const prev = this.projects.get(p.id);
    if (prev && prev.revision > p.revision) return;
    // A closed project is hidden everywhere with its chats; reopening brings them back from the
    // host, so every view starts again.
    if (p.closed) {
      this.projects.delete(p.id);
      this.closedIds = new Set(this.closedIds).add(p.id);
      this.dropClosedRows();
      this.emit();
    } else {
      this.projects.set(p.id, p);
      if (this.closedIds.has(p.id)) {
        this.closedIds = new Set([...this.closedIds].filter((id) => id !== p.id));
        for (const v of ['projects', 'activity', 'archived'] as SidebarView[]) this.paging[v] = freshPaging();
        this.emit();
      }
    }
    // Order or nesting may have changed: re-read the list for the host's order.
    void this.loadProjects();
  }

  private dropClosedRows(): void {
    for (const [id, r] of this.rows) if (this.closedIds.has(r.groupProjectId)) this.rows.delete(id);
  }

  mergeRows(rows: SidebarRow[]): void {
    let unknownGroup = false;
    for (const r of rows) {
      if (this.closedIds.has(r.groupProjectId)) {
        this.rows.delete(r.chatId);
        continue;
      }
      const prev = this.rows.get(r.chatId);
      if (!prev || prev.revision <= r.revision) this.rows.set(r.chatId, r);
      if (!this.projects.has(r.groupProjectId)) unknownGroup = true;
    }
    this.emit();
    // A new chat can create its folder project (chat_create), which sends no project event.
    if (unknownGroup && !this.reloading) {
      this.reloading = true;
      void this.loadProjects().finally(() => (this.reloading = false));
    }
  }

  private reloading = false;

  /** A chat record from the `chat` event: patch what the row shows, or fetch a new row. */
  chat(c: ChatRecord): void {
    const prev = this.rows.get(c.id);
    // Kept out of every list: a group that only captures messages writes all day.
    if (c.listHidden) {
      if (this.rows.delete(c.id)) this.emit();
      return;
    }
    if (!prev || prev.archived !== c.archived || prev.parentChatId !== c.parentChatId || c.sideSourceId) {
      void this.refetch([c.id]);
      return;
    }
    const unread = c.unread.markToken !== null || c.unread.completionId !== null;
    const next: SidebarRow = {
      ...prev,
      title: c.title,
      status: c.status,
      updatedAt: c.updatedAt,
      pinned: c.pinned,
      unread,
      muted: c.muted,
      tags: c.tags,
      stalled: c.stalled,
      local: isLocalModelId(c.model),
      model: c.model,
      localAhead: c.localAhead,
      state: c.state ?? undefined,
      hasDraft: c.draft.trim() !== '',
      lastActivityAt: c.lastActivityAt,
      // The chat's own open item, so expanding it here shows expanded on every PC.
      expanded: c.sidebarState?.expanded === true,
      // The hover card's summary rides along with the record, so a card opened after the
      // host made one shows it at once instead of asking the host again.
      summary: c.summary,
      summaryAt: c.summaryAt,
      // Whose it is and who else sees it: the list and the menu's tick go by the row's own word.
      ...(c.profileId ? { profileId: c.profileId, sharedWith: c.sharedWith } : {}),
    };
    next.attention = rowAttention({ status: c.status, unread, lingering: false, pinned: c.pinned });
    if (JSON.stringify(next) === JSON.stringify(prev)) return;
    this.rows.set(c.id, next);
    this.emit();
  }

  /** Chats waiting on the user, from the attention summary. */
  attention(summary: AttentionSummary): void {
    this.needsYou = new Set(summary.needsYou.map((r) => r.chatId));
    this.flagged = new Map(summary.flagged.map((r) => [r.chatId, r.reason]));
    this.summary = summary;
    this.emit();
    // A waiting or flagged chat the window has not loaded (beyond the first page, or inside a
    // collapsed group) is read now, so its row can carry the flag.
    // Each is asked for once: the host leaves out chats in a closed project, which stay unheld.
    const wanted = new Set([...this.needsYou, ...this.flagged.keys()]);
    const missing = [...wanted].filter((id) => !this.rows.has(id) && !this.asked.has(id));
    this.asked = new Set([...this.asked].filter((id) => wanted.has(id)));
    for (const id of missing) this.asked.add(id);
    if (missing.length > 0) void this.refetch(missing);
  }

  private asked = new Set<string>();

  async refetch(chatIds: string[]): Promise<void> {
    for (let i = 0; i < chatIds.length; i += 200) {
      const ids = chatIds.slice(i, i + 200);
      try {
        const rows = await this.ops.rows(ids);
        const got = new Set(rows.map((r) => r.chatId));
        for (const id of ids) if (!got.has(id)) this.rows.delete(id);
        this.mergeRows(rows);
      } catch (e) {
        this.error = errorText(e);
        this.emit();
      }
    }
  }

  /** The first page of a view (once), or one "Load more chats" click. */
  async page(view: SidebarView): Promise<void> {
    const p = this.paging[view];
    if (p.loading || p.complete) return;
    this.paging[view] = { ...p, loading: true, error: null };
    this.emit();
    try {
      const r = await loadMore<SidebarRow>({
        cursor: p.started ? p.cursor : null,
        held: (row) => this.rows.has(row.chatId),
        heldCount: this.rows.size,
        fetch: (cursor) => this.ops.page(view, cursor ?? undefined),
        merge: (rows) => this.mergeRows(rows),
      });
      this.paging[view] = { cursor: r.cursor, complete: r.complete, loading: false, error: null, started: true };
    } catch (e) {
      this.paging[view] = { ...this.paging[view], loading: false, error: errorText(e) };
    }
    this.emit();
  }

  /** More of a view, counted from its top again. A cursor is a place in the list, so after a row has
   *  left the list the next page from it would skip one; the pages already held are read past. */
  moreFromTop(view: SidebarView): Promise<void> {
    this.paging[view] = { ...this.paging[view], cursor: null };
    return this.page(view);
  }

  /** Changes that move chats in paging order send unfinished views back to the start. */
  invalidatePaging(): void {
    for (const v of ['projects', 'activity', 'archived'] as SidebarView[]) {
      if (!this.paging[v].complete) this.paging[v] = freshPaging();
    }
    this.emit();
  }

  setSync(s: BoardSyncState): void {
    this.sync = s;
    this.emit();
  }

  row(chatId: string): SidebarRow | undefined {
    return this.rows.get(chatId);
  }

  connect(bus: EventBus): () => void {
    const offs = [
      bus.on('project', (e) => this.project(e.project as ProjectNode)),
      bus.on('sidebar', (e) => void this.refetch((e.chatIds as string[]) ?? [])),
      bus.on('chat', (e) => this.chat(e.chat as ChatRecord)),
      bus.on('attention', (e) => this.attention(e.summary as AttentionSummary)),
      bus.on('chat_removed', (e) => void this.refetch([String(e.chatId)])),
      // The chat counts behind the boards follow the profile on show.
      bus.on('profiles_changed', () => void this.loadProjects()),
      bus.on('board_sync', (e) => {
        this.setSync(e.state as BoardSyncState);
        void this.loadProjects();
      }),
    ];
    return () => offs.forEach((o) => o());
  }
}

export function errorText(e: unknown): string {
  return String((e as Error)?.message ?? e);
}
