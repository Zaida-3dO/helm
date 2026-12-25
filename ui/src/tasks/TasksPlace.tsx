import { useSyncExternalStore } from 'react';
import { Place, usePlaceOpen } from '../panel/Place.tsx';
import { useShell } from '../shell/context.ts';
import { Button } from '../ui/index.ts';
import { IconBoard, IconRefresh } from '../ui/icons.tsx';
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
  const store = tasksStoreFor(useShell().api, remoteChatId);
  const s = useSyncExternalStore(store.subscribe, store.snapshot);
  const drawer = store.drawer;
  const item = useSyncExternalStore(drawer?.subscribe ?? never, () => drawer?.snapshot().item ?? null);
  return (
    <Place
      id="tasks"
      icon={<IconBoard size={15} />}
      inside={s.drawerId ? { title: item?.title ?? 'Task', onBack: () => store.closeDrawer() } : undefined}
      actions={
        <Button variant="icon" label="Refresh Tasks" data-testid="tasks-refresh" onClick={() => void store.refresh()}>
          <IconRefresh size={14} />
        </Button>
      }
      bare
    >
      <TasksView store={store} s={s} remote={remoteChatId !== undefined} />
    </Place>
  );
}
