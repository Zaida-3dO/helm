// What Tasks shows: the board's projects, and the four columns of the whole board or of one project,
// refreshed by polling (when Tasks opens, when the window is focused, every minute while it shows, and
// on Refresh). A refresh is all-settled: every read runs even if one fails, and each column keeps what it
// did read. Answers from an older generation are dropped. It also holds where in Tasks the user is: the
// overview, a list, or one task. Plain TypeScript, tested under node:test.

import type { Api } from '../api/client.ts';
import { BOARD_COLUMNS, boardOps, type BoardColumnId, type BoardEntry, type BoardProjectRow } from '../api/board.ts';
import { mergeEntries, readError, type Columns } from './model.ts';
import { BoardReader, toBoardError } from './reader.ts';
import { TaskStore } from './task.ts';

/** How many tasks one read asks for. What waits and what is in progress is short and counted; the rest pages. */
export const COLUMN_PAGE: Columns<number> = { backlog: 30, in_progress: 100, waiting: 100, completed: 50 };
export const REFRESH_EVERY_MS = 60_000;

export interface ColumnState {
  entries: BoardEntry[];
  total: number | null;
  nextCursor: string | null;
  started: boolean;
  loading: boolean;
  error: string | null;
}

export interface TasksState {
  /** `unknown` until the saved connection has been looked at. */
  connection: 'unknown' | 'ready' | 'missing';
  reading: boolean;
  /** Something has been read at least once. */
  loaded: boolean;
  /** The sentence for the latest refresh that did not fully succeed: what shows may be old. */
  error: string | null;
  projects: { rows: BoardProjectRow[]; started: boolean; error: string | null; includeFinished: boolean };
  /** The open list: one project's tasks, or every project's (null). */
  list: { project: string | null } | null;
  /** Which column the list shows where they do not fit side by side. */
  tab: BoardColumnId;
  /** The columns of the open list's project, or of the whole board. */
  columns: Columns<ColumnState>;
  taskId: string | null;
}

const emptyColumn = (): ColumnState => ({ entries: [], total: null, nextCursor: null, started: false, loading: false, error: null });
const emptyColumns = (): Columns<ColumnState> => ({ backlog: emptyColumn(), in_progress: emptyColumn(), waiting: emptyColumn(), completed: emptyColumn() });

export class TasksStore {
  private state: TasksState = {
    connection: 'unknown',
    reading: false,
    loaded: false,
    error: null,
    projects: { rows: [], started: false, error: null, includeFinished: false },
    list: null,
    tab: 'in_progress',
    columns: emptyColumns(),
    taskId: null,
  };
  private readonly listeners = new Set<() => void>();
  /** The columns last read for each project (and for the whole board, under ''), shown at once on return. */
  private readonly read = new Map<string, Columns<ColumnState>>();
  private gen = 0;
  private abort: AbortController | null = null;
  private openTaskStore: TaskStore | null = null;
  private readonly ops: ReturnType<typeof boardOps>;
  readonly reader: BoardReader;
  /** Where the saved connection is looked at: this PC's board, or the board of the PC that
   * runs a mirrored chat. */
  private readonly connection: () => Promise<{ url: string; hasToken: boolean }>;

  constructor(api: Api, reader?: BoardReader, connection?: () => Promise<{ url: string; hasToken: boolean }>) {
    this.ops = boardOps(api);
    this.reader = reader ?? new BoardReader(api);
    this.connection = connection ?? (() => this.ops.connection());
  }

  subscribe = (l: () => void): (() => void) => {
    this.listeners.add(l);
    return () => {
      this.listeners.delete(l);
    };
  };

  snapshot = (): TasksState => this.state;

  get task(): TaskStore | null {
    return this.openTaskStore;
  }

  private set(patch: Partial<TasksState>): void {
    this.state = { ...this.state, ...patch };
    for (const l of [...this.listeners]) l();
  }

  private get project(): string | undefined {
    return this.state.list?.project ?? undefined;
  }

  private setColumn(col: BoardColumnId, patch: Partial<ColumnState>): void {
    const columns = { ...this.state.columns, [col]: { ...this.state.columns[col], ...patch } };
    this.read.set(this.project ?? '', columns);
    this.set({ columns });
  }

  /** Whether a board address and token are saved; the Tasks entry shows only when they are. */
  async checkConnection(): Promise<boolean> {
    try {
      const c = await this.connection();
      const ok = c.url.trim() !== '' && c.hasToken;
      this.set({ connection: ok ? 'ready' : 'missing' });
      return ok;
    } catch {
      this.set({ connection: 'missing' });
      return false;
    }
  }

  /** Read everything again: the projects and page one of every column. */
  async refresh(): Promise<void> {
    const mine = ++this.gen;
    this.abort?.abort();
    const ac = new AbortController();
    this.abort = ac;
    const opts = { signal: ac.signal };
    const project = this.project;
    this.set({ reading: true });
    for (const c of BOARD_COLUMNS) this.setColumn(c, { loading: true, error: null });

    let failure: string | null = null;
    const fail = (e: unknown): string | null => {
      const err = toBoardError(e);
      if (err.code === 'cancelled') return null;
      const text = readError(err.code, err.message);
      failure ??= text;
      return text;
    };
    const live = () => mine === this.gen;

    const projectsRead = this.reader.read({ action: 'projects' }, opts).then(
      (r) => {
        if (live()) this.set({ projects: { ...this.state.projects, rows: r.projects, started: true, error: null } });
      },
      (e) => {
        const error = fail(e);
        if (live()) this.set({ projects: { ...this.state.projects, started: true, error } });
      },
    );
    const columnReads = BOARD_COLUMNS.map((column) =>
      this.reader.read({ action: 'board_page', column, project, limit: COLUMN_PAGE[column] }, opts).then(
        (r) => {
          const s = r.board.columns[column];
          if (live()) this.setColumn(column, { entries: s?.entries ?? [], total: s?.total ?? null, nextCursor: s?.nextCursor ?? null, started: true, loading: false });
        },
        (e) => {
          const error = fail(e);
          if (live()) this.setColumn(column, { loading: false, error, started: true });
        },
      ),
    );
    await Promise.all([projectsRead, ...columnReads]);
    if (live()) this.set({ reading: false, loaded: true, error: failure });
  }

  /** Stop what is in flight (Tasks is hidden); answers that still arrive are dropped. */
  pause(): void {
    this.gen++;
    this.abort?.abort();
    this.abort = null;
    if (!this.state.reading) return;
    for (const c of BOARD_COLUMNS) this.setColumn(c, { loading: false });
    this.set({ reading: false });
  }

  async loadMore(col: BoardColumnId): Promise<void> {
    const cur = this.state.columns[col];
    if (cur.loading || !cur.nextCursor) return;
    const mine = this.gen;
    this.setColumn(col, { loading: true, error: null });
    try {
      const r = await this.reader.read({ action: 'board_page', column: col, project: this.project, limit: COLUMN_PAGE[col], cursor: cur.nextCursor });
      if (mine !== this.gen) return;
      const s = r.board.columns[col];
      const now = this.state.columns[col];
      this.setColumn(col, { entries: mergeEntries(now.entries, s?.entries ?? []), total: s?.total ?? now.total, nextCursor: s?.nextCursor ?? null, loading: false });
    } catch (e) {
      if (mine !== this.gen) return;
      const err = toBoardError(e);
      this.setColumn(col, { loading: false, error: readError(err.code, err.message) });
    }
  }

  private show(list: TasksState['list'], tab = this.state.tab): void {
    const before = this.project;
    this.closeTask();
    const project = list?.project ?? undefined;
    const columns = project === before ? this.state.columns : (this.read.get(project ?? '') ?? emptyColumns());
    this.set({ list, tab, columns });
    if (project !== before) void this.refresh();
  }

  /** Open a project's tasks, or every project's (null), at one column. */
  openList(project: string | null, tab: BoardColumnId = 'in_progress'): void {
    this.show({ project }, tab);
  }

  /** Back to the overview. */
  openOverview(): void {
    this.show(null);
  }

  setTab(tab: BoardColumnId): void {
    this.set({ tab });
  }

  setIncludeFinished(on: boolean): void {
    this.set({ projects: { ...this.state.projects, includeFinished: on } });
  }

  openTask(itemId: string): void {
    if (this.openTaskStore?.id === itemId) return;
    this.openTaskStore?.close();
    this.openTaskStore = new TaskStore(this.reader, itemId);
    this.openTaskStore.start();
    this.set({ taskId: itemId });
  }

  closeTask(): void {
    if (!this.openTaskStore) return;
    this.openTaskStore.close();
    this.openTaskStore = null;
    this.set({ taskId: null });
  }
}
