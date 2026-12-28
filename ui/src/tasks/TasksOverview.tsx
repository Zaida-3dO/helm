// Tasks' first screen: how much there is, what waits for a person, and every project with how far it is.

import { useState } from 'react';
import type { ReactNode } from 'react';
import type { BoardColumnId, BoardProjectRow } from '../api/board.ts';
import { age } from '../sidebar/status.ts';
import { Button, Card, GroupHead, ItemList, LoadFailed, LoadingItems, Progress, type Tone } from '../ui/index.ts';
import { IconChevronRight, IconHand, IconPlay, IconSuccess, IconTasks } from '../ui/icons.tsx';
import { doneThisWeek, inProgressCount, needsYou, shownEntries, shownProjects } from './model.ts';
import { ProjectTile, TaskItem, type ProjectLook } from './parts.tsx';
import type { TasksState, TasksStore } from './store.ts';

const NEEDS_SHOWN = 5;
const PROJECTS_SHOWN = 12;

export function TasksOverview({ store, s, looks, now }: { store: TasksStore; s: TasksState; looks: ProjectLook; now: number }) {
  const [allNeeds, setAllNeeds] = useState(false);
  const [allProjects, setAllProjects] = useState(false);
  const c = s.columns;
  const needs = shownEntries(c).waiting.filter((e) => needsYou(e.item));
  const projects = shownProjects(s.projects.rows, s.projects.includeFinished);
  const read = c.waiting.started && c.in_progress.started;
  const count = (col: BoardColumnId) => (c[col].total === null ? null : String(c[col].total));

  return (
    <div className="tk-page" data-testid="tasks-overview">
      <div className="tk-stats">
        <Stat tone="accent" icon={<IconHand size={18} />} n={read && !c.waiting.error ? String(needs.length) : null} label="Need you" onOpen={() => store.openList(null, 'waiting')} />
        <Stat tone="second" icon={<IconPlay size={18} />} n={count('in_progress')} label="In progress" onOpen={() => store.openList(null, 'in_progress')} />
        <Stat tone="plain" icon={<IconTasks size={18} />} n={count('backlog')} label="To do" onOpen={() => store.openList(null, 'backlog')} />
        <Stat tone="ok" icon={<IconSuccess size={18} />} n={c.completed.started && !c.completed.error ? doneThisWeek(c.completed, now) : null} label="Done this week" onOpen={() => store.openList(null, 'completed')} />
      </div>

      {needs.length > 0 && (
        <section>
          <GroupHead count={needs.length} end={needs.length > NEEDS_SHOWN && <ShowAll on={allNeeds} onChange={setAllNeeds} />}>
            Need you
          </GroupHead>
          <ItemList label="Tasks that need you">
            {(allNeeds ? needs : needs.slice(0, NEEDS_SHOWN)).map((e) => (
              <TaskItem key={e.item.id} entry={e} reader={store.reader} now={now} named onOpen={() => store.openTask(e.item.id)} />
            ))}
          </ItemList>
        </section>
      )}

      <section>
        <GroupHead count={projects.length} end={projects.length > PROJECTS_SHOWN && <ShowAll on={allProjects} onChange={setAllProjects} />}>
          Projects
        </GroupHead>
        {s.projects.error && projects.length === 0 ? (
          <LoadFailed what="Your projects" why={s.projects.error} onRetry={() => void store.refresh()} />
        ) : !s.projects.started ? (
          <LoadingItems />
        ) : (
          <div className="tk-projects">
            {(allProjects ? projects : projects.slice(0, PROJECTS_SHOWN)).map((p) => (
              <ProjectCard
                key={p.id}
                p={p}
                look={looks.get(p.id)}
                needs={needs.filter((e) => e.item.project?.id === p.id).length}
                now={now}
                onOpen={() => store.openList(p.id)}
              />
            ))}
          </div>
        )}
      </section>
    </div>
  );
}

const ShowAll = ({ on, onChange }: { on: boolean; onChange: (on: boolean) => void }) => (
  <Button variant="text" onClick={() => onChange(!on)}>
    {on ? 'Show fewer' : 'Show all'}
  </Button>
);

/** One count, and the way to the list it counts. */
function Stat({ tone, icon, n, label, onOpen }: { tone: Tone; icon: ReactNode; n: string | null; label: string; onOpen: () => void }) {
  return (
    <button type="button" className="tk-stat" data-tone={tone} data-testid="tasks-stat" onClick={onOpen}>
      <span className="tk-stat-n tabular">
        {icon}
        <b>{n ?? '–'}</b>
      </span>
      <span>{label}</span>
    </button>
  );
}

function ProjectCard({ p, look, needs, now, onOpen }: { p: BoardProjectRow; look: ReturnType<ProjectLook['get']>; needs: number; now: number; onOpen: () => void }) {
  const working = inProgressCount(p);
  return (
    <Card onOpen={onOpen} label={p.title} testId="tasks-project">
      <span className="tk-proj" data-project-id={p.id}>
        <span className="tk-proj-head">
          <ProjectTile project={look} />
          <b>{look?.name ?? p.title}</b>
          <IconChevronRight size={15} />
        </span>
        {typeof p.total === 'number' && typeof p.finished === 'number' && <Progress value={p.finished} max={p.total} label="Done" tone="accent" colour={look?.colour} />}
        <span className="tk-proj-foot tabular">
          {typeof p.total === 'number' && typeof p.finished === 'number' && (
            <span>
              {p.finished} of {p.total}
            </span>
          )}
          {needs > 0 && (
            <span className="tk-proj-needs">
              <IconHand size={13} />
              {needs} for you
            </span>
          )}
          {working !== null && working > 0 && (
            <span title={`${working} in progress`}>
              <IconPlay size={13} />
              {working}
            </span>
          )}
          {p.lastActivity && <time>{age(Date.parse(p.lastActivity), now)}</time>}
        </span>
      </span>
    </Card>
  );
}
