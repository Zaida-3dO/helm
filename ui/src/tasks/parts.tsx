// The small pieces Tasks' screens share: the priority bars, a project's tile, one task as a list item,
// and starting a chat on a task.

import type { ReactNode } from 'react';
import type { BoardCardItem, BoardEntry } from '../api/board.ts';
import type { ProjectNode } from '../api/projects.ts';
import { useOpenItem } from '../itemlinks/ItemUi.tsx';
import { openNewChat } from '../newchat/index.ts';
import { ProjectIcon } from '../projects/index.ts';
import { age } from '../sidebar/status.ts';
import { Item, Tile, toast } from '../ui/index.ts';
import { IconBoard, IconChat, IconCopy, IconHand, IconPause, IconRocket, IconSuccess, IconX } from '../ui/icons.tsx';
import { itemContextBlock } from './context.ts';
import { priorityOf, readError, stateOf, type PriorityLevel } from './model.ts';
import { toBoardError, type BoardReader } from './reader.ts';

export const PRIORITY_LABEL: Record<PriorityLevel, string> = { high: 'High priority', medium: 'Medium priority', low: 'Low priority' };

/** Priority as weight: three bars, filled as far as it matters. */
export function PriorityBars({ priority }: { priority: string | null | undefined }) {
  const level = priorityOf(priority);
  if (!level) return <span className="tk-pri" aria-hidden="true" />;
  return (
    <span className="tk-pri" role="img" data-level={level} aria-label={PRIORITY_LABEL[level]} title={PRIORITY_LABEL[level]}>
      <i />
      <i />
      <i />
    </span>
  );
}

/** Helm's own project behind a board project, by the board's id: it holds the icon and the colour. */
export type ProjectLook = ReadonlyMap<string, ProjectNode>;

export function ProjectTile({ project, size = 'md' }: { project: ProjectNode | undefined; size?: 'sm' | 'md' }) {
  const px = size === 'sm' ? 15 : 17;
  return <Tile size={size} colour={project?.colour} icon={project ? <ProjectIcon project={project} size={px} /> : <IconBoard size={px} />} />;
}

/** A new chat with the task's details in its draft; nothing is sent. */
export async function startChatOn(reader: BoardReader, item: { id: string; title: string }): Promise<void> {
  try {
    const [detail, summary] = await Promise.all([
      reader.read({ action: 'detail', id: item.id, historyLimit: 1, artifactLimit: 1 }),
      reader.read({ action: 'item', id: item.id }).catch(() => null),
    ]);
    const i = detail.detail.item;
    openNewChat({ text: itemContextBlock({ ...i, id: item.id, checkpoint: summary?.item.checkpointHeadline }), itemId: item.id, itemTitle: i.title });
  } catch (e) {
    const err = toBoardError(e);
    toast.show({ kind: 'error', text: `No chat was started on "${item.title}"`, detail: readError(err.code, err.message) });
  }
}

/** What a task starts with: what it waits for, how it ended, or how much it matters. */
function Lead({ item }: { item: BoardCardItem }) {
  const { label, tone } = stateOf(item);
  if (tone === 'accent') return <Tile icon={<IconHand size={16} />} tone="accent" />;
  if (tone === 'warn') return <Tile icon={<IconPause size={16} />} tone="plain" />;
  if (label !== 'Done' && label !== 'Dropped') return <PriorityBars priority={item.priority} />;
  return (
    <span className="tk-ended" role="img" aria-label={label} title={label} data-tone={tone}>
      {label === 'Done' ? <IconSuccess size={16} /> : <IconX size={16} />}
    </span>
  );
}

/** Why a task waits, else its one-line summary. */
const lineOf = (i: BoardCardItem): string | null => i.blockedReason ?? i.pauseReason ?? i.headline;

export interface TaskItemProps {
  entry: BoardEntry;
  reader: BoardReader;
  now: number;
  /** Say which project it is in: the list holds more than one. */
  named: boolean;
  onOpen: () => void;
}

export function TaskItem({ entry, reader, now, named, onOpen }: TaskItemProps) {
  const openChat = useOpenItem();
  const i = entry.item;
  const line = lineOf(i);
  const sub: ReactNode = named && i.project ? (line ? `${i.project.title} · ${line}` : i.project.title) : line;
  return (
    <Item
      testId="tasks-card"
      data={{ 'data-item-id': i.id }}
      lead={<Lead item={i} />}
      title={i.title}
      titleText={i.title}
      sub={sub}
      meta={i.updatedAt && age(Date.parse(i.updatedAt), now)}
      onOpen={onOpen}
      actions={[{ id: 'start', icon: <IconRocket size={15} />, label: 'Start a chat on this', onClick: () => void startChatOn(reader, i) }]}
      more={() => [
        { id: 'chat', label: 'Open its chat', icon: <IconChat size={14} />, onSelect: () => openChat(i.id) },
        { id: 'copy', label: 'Copy task id', icon: <IconCopy size={14} />, onSelect: () => void navigator.clipboard.writeText(i.id) },
      ]}
    />
  );
}
