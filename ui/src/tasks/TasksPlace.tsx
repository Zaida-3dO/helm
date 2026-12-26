import { useSyncExternalStore } from 'react';
import { Place, usePlaceOpen } from '../panel/Place.tsx';
import { SEARCH_DIALOG } from '../search/index.ts';
import { useShell } from '../shell/context.ts';
import { Button, MoreButton } from '../ui/index.ts';
import { IconRefresh, IconSearch, IconTasks } from '../ui/icons.tsx';
import { tasksShownFor, tasksStoreFor } from './open.ts';
import { TasksView } from './TasksView.tsx';
import './tasks.css';

export function TasksPlace() {
  const shownFor = useSyncExternalStore(tasksShownFor.subscribe, tasksShownFor.get);
  // Another PC's board is another view: nothing of the last one stays on screen.
  return usePlaceOpen('tasks') ? <OpenTasks key={shownFor ?? ''} remoteChatId={shownFor} /> : null;
}

const never = () => () => undefined;

function OpenTasks({ remoteChatId }: { remoteChatId: string | undefined }) {
  const shell = useShell();
  const store = tasksStoreFor(shell.api, remoteChatId);
  const s = useSyncExternalStore(store.subscribe, store.snapshot);
  const task = store.task;
  const item = useSyncExternalStore(task?.subscribe ?? never, () => task?.snapshot().item ?? null);
  const project = s.list?.project;
  const listTitle = project ? (s.projects.rows.find((p) => p.id === project)?.title ?? 'Project') : 'All projects';
  const inside = s.taskId
    ? { title: item?.title ?? 'Task', onBack: () => store.closeTask() }
    : s.list
      ? { title: listTitle, onBack: () => store.openOverview() }
      : undefined;
  return (
    <Place
      id="tasks"
      icon={<IconTasks size={15} />}
      inside={inside}
      actions={
        <>
          <Button variant="icon" label="Search tasks and chats" data-testid="tasks-search" onClick={() => shell.openDialog(SEARCH_DIALOG)}>
            <IconSearch size={15} />
          </Button>
          <MoreButton
            testId="tasks-more"
            items={() => [
              { id: 'refresh', label: 'Refresh', icon: <IconRefresh size={14} />, onSelect: () => void store.refresh() },
              { id: 'finished', label: 'Show finished projects', checked: s.projects.includeFinished, onSelect: () => store.setIncludeFinished(!s.projects.includeFinished) },
            ]}
          />
        </>
      }
      bare
    >
      <TasksView store={store} s={s} remote={remoteChatId !== undefined} />
    </Place>
  );
}
