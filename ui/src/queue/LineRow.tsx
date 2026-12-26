// What a row that stands in a line is made of, for the waiting chats and the builds alike.

import type { ReactNode } from 'react';
import { toast, type DragRowProps, type DragState, type MenuItem } from '../ui/index.ts';
import { IconChevronDown, IconChevronUp, IconGrip } from '../ui/icons.tsx';

export const queueFailed = (e: unknown) => toast.show({ kind: 'error', text: 'The queue could not be changed', detail: e instanceof Error ? e.message : String(e) });

/** A row that can be dragged along its line by its place number. */
export function LineRow({ index, drag, rowProps, children }: { index: number; drag: DragState | null; rowProps: (index: number) => DragRowProps; children: ReactNode }) {
  const live = drag?.from === index;
  return (
    <div className="q-row" data-drag="" data-dragging={live || undefined} style={live ? { transform: `translateY(${drag.offset}px)` } : undefined} {...rowProps(index)}>
      {children}
    </div>
  );
}

export function PlaceNumber({ n }: { n: number }) {
  return (
    <span className="q-place tabular">
      <span>{n}</span>
      <IconGrip size={15} />
    </span>
  );
}

/** The keyboard's way to do what dragging does. */
export const upDown = (up: (() => void) | null, down: (() => void) | null): MenuItem[] => [
  { id: 'up', label: 'Move up', icon: <IconChevronUp size={14} />, disabled: !up, onSelect: up ?? undefined },
  { id: 'down', label: 'Move down', icon: <IconChevronDown size={14} />, disabled: !down, onSelect: down ?? undefined },
];
