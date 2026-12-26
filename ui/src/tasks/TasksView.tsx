// Tasks' body: the overview, a list or one task, and the reads that keep them fresh. It reads when it is
// shown, when the window comes back into focus and every minute while it is shown; nothing is read while
// it is hidden.

import { useEffect, useRef, useState } from 'react';
import { projectOps, type ProjectNode } from '../api/projects.ts';
import { SettingsText } from '../settings/SettingsText.tsx';
import { useShell } from '../shell/context.ts';
import { Button, EmptyState, LoadFailed } from '../ui/index.ts';
import { IconTasks, IconWarning } from '../ui/icons.tsx';
import type { ProjectLook } from './parts.tsx';
import { REFRESH_EVERY_MS, type TasksState, type TasksStore } from './store.ts';
import { TaskList } from './TaskList.tsx';
import { TaskPage } from './TaskPage.tsx';
import { TasksOverview } from './TasksOverview.tsx';

/** Reads again at most this often when the window is focused repeatedly. */
const FOCUS_REFRESH_GAP_MS = 5_000;
/** Four columns side by side need this much. */
const BOARD_MIN_PX = 900;

function useLooks(): ProjectLook {
  const { api, bus } = useShell();
  const [looks, setLooks] = useState<ProjectLook>(new Map());
  useEffect(() => {
    let live = true;
    const read = () =>
      void projectOps(api)
        .list()
        .then((all) => live && setLooks(new Map(all.flatMap((p): [string, ProjectNode][] => (p.board ? [[p.board.boardProjectId, p]] : [])))))
        .catch(() => undefined);
    read();
    const off = bus.on('project', read);
    return () => {
      live = false;
      off();
    };
  }, [api, bus]);
  return looks;
}

export function TasksView({ store, s, remote }: { store: TasksStore; s: TasksState; remote: boolean }) {
  const box = useRef<HTMLDivElement>(null);
  const [wide, setWide] = useState(false);
  const looks = useLooks();
  useEffect(() => {
    let live = true;
    let lastRead = Date.now();
    void store.checkConnection().then((ok) => {
      if (live && ok) void store.refresh();
    });
    const read = () => {
      if (store.snapshot().connection !== 'ready' || document.hidden) return;
      lastRead = Date.now();
      void store.refresh();
    };
    const onFocus = () => {
      if (Date.now() - lastRead >= FOCUS_REFRESH_GAP_MS) read();
    };
    const timer = setInterval(read, REFRESH_EVERY_MS);
    window.addEventListener('focus', onFocus);
    return () => {
      live = false;
      clearInterval(timer);
      window.removeEventListener('focus', onFocus);
      store.pause();
    };
  }, [store]);
  useEffect(() => {
    const ro = new ResizeObserver(([e]) => setWide(e!.contentRect.width >= BOARD_MIN_PX));
    ro.observe(box.current!);
    return () => ro.disconnect();
  }, []);

  const now = Date.now();
  const nothing = !s.projects.started || s.projects.rows.length === 0;
  const body = () => {
    if (s.connection === 'missing') {
      return (
        <EmptyState icon={<IconTasks size={24} />} title="No task board yet">
          <SettingsText text={remote ? 'The PC this chat runs on has no task board set up in its own Settings.' : 'Add its address and token in Settings → Projects.'} />
        </EmptyState>
      );
    }
    if (s.taskId) return <TaskPage key={s.taskId} store={store} />;
    if (s.error && nothing && Object.values(s.columns).every((c) => c.entries.length === 0)) return <LoadFailed what="The task board" why={<SettingsText text={s.error} />} onRetry={() => void store.refresh()} />;
    return (
      <>
        {s.error && (
          <div className="tk-stale" role="alert" data-testid="tasks-stale">
            <IconWarning size={15} />
            <span>
              <SettingsText text={`${s.error} What shows may be out of date.`} />
            </span>
            <Button small onClick={() => void store.refresh()}>
              Try again
            </Button>
          </div>
        )}
        {s.list ? <TaskList store={store} s={s} now={now} wide={wide} /> : <TasksOverview store={store} s={s} looks={looks} now={now} />}
      </>
    );
  };
  return (
    <div className="tk-root" ref={box} data-testid="tasks-view" data-connection={s.connection} data-loaded={s.loaded ? 'true' : 'false'}>
      {body()}
    </div>
  );
}
