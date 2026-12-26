// The tasks of one project, or of all of them: tabs over one list beside the chat, four columns that
// each scroll by themselves where there is room.

import type { ReactNode } from 'react';
import type { BoardColumnId } from '../api/board.ts';
import { Button, EmptyState, ItemList, LoadFailed, LoadingItems, PillTabs, Badge, type Tone } from '../ui/index.ts';
import { IconHand, IconPlay, IconSuccess, IconTasks } from '../ui/icons.tsx';
import { needsYou, shownEntries } from './model.ts';
import { TaskItem } from './parts.tsx';
import type { TasksState, TasksStore } from './store.ts';

const COLUMNS: { id: BoardColumnId; label: string; tone: Tone; icon: ReactNode; empty: string }[] = [
  { id: 'waiting', label: 'Waiting', tone: 'accent', icon: <IconHand size={15} />, empty: 'Nothing is waiting' },
  { id: 'in_progress', label: 'In progress', tone: 'second', icon: <IconPlay size={15} />, empty: 'Nothing is in progress' },
  { id: 'backlog', label: 'To do', tone: 'plain', icon: <IconTasks size={15} />, empty: 'Nothing left to do' },
  { id: 'completed', label: 'Done', tone: 'ok', icon: <IconSuccess size={15} />, empty: 'Nothing is done yet' },
];

export function TaskList({ store, s, now, wide }: { store: TasksStore; s: TasksState; now: number; wide: boolean }) {
  const shown = shownEntries(s.columns);
  // A plan waiting for a yes is counted where it stands.
  const plans = s.columns.in_progress.entries.filter((e) => needsYou(e.item)).length;
  const count = (id: BoardColumnId) => {
    const total = s.columns[id].total;
    return total === null ? undefined : id === 'waiting' ? total + plans : id === 'in_progress' ? total - plans : total;
  };
  const list = (id: BoardColumnId, empty: string, icon: ReactNode) => {
    const c = s.columns[id];
    const entries = shown[id];
    if (c.error && entries.length === 0) return <LoadFailed what="These tasks" why={c.error} onRetry={() => void store.refresh()} />;
    if (entries.length === 0) return c.started && !c.loading ? <EmptyState icon={icon} tone="plain" title={empty} /> : <LoadingItems />;
    return (
      <>
        <ItemList>
          {entries.map((e) => (
            <TaskItem key={e.item.id} entry={e} reader={store.reader} now={now} named={s.list?.project === null} onOpen={() => store.openTask(e.item.id)} />
          ))}
        </ItemList>
        {c.nextCursor && (
          <Button variant="text" className="tk-more" disabled={c.loading} data-testid="tasks-column-more" onClick={() => void store.loadMore(id)}>
            {c.loading ? 'Loading…' : 'Show more'}
          </Button>
        )}
      </>
    );
  };

  if (wide) {
    return (
      <div className="tk-board" data-testid="tasks-board">
        {COLUMNS.map((c) => (
          <section key={c.id} className="tk-col" data-testid="tasks-column" data-column={c.id} data-tone={c.tone} aria-label={c.label}>
            <header>
              {c.icon}
              <h3>{c.label}</h3>
              {count(c.id) !== undefined && <Badge testId="tasks-column-count">{count(c.id)}</Badge>}
            </header>
            <div className="tk-col-list">{list(c.id, c.empty, c.icon)}</div>
          </section>
        ))}
      </div>
    );
  }
  const tab = COLUMNS.find((c) => c.id === s.tab)!;
  return (
    <div className="tk-list">
      <PillTabs label="Which tasks" testId="tasks-tabs" value={s.tab} onChange={(id) => store.setTab(id)} tabs={COLUMNS.map((c) => ({ id: c.id, label: c.label, count: c.id === 'completed' ? undefined : count(c.id) }))} />
      <div className="tk-list-body" data-testid="tasks-column" data-column={tab.id} key={tab.id}>
        {list(tab.id, tab.empty, tab.icon)}
      </div>
    </div>
  );
}
