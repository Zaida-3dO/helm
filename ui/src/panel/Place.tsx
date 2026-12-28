// A place of the app: Tasks, Library, Pages, Queue, Flagged, Schedules, Health or Archived.
// Whoever holds its data renders it, and it draws itself in the side panel while it is the open
// place.

import { useEffect, useRef, useSyncExternalStore, type ReactNode } from 'react';
import { createPortal } from 'react-dom';
import { ErrorBoundary } from '../safety/ErrorBoundary.tsx';
import { CaptionButtons, dragHandlers } from '../topbar/caption.tsx';
import { ShowSidebar } from '../topbar/ShowSidebar.tsx';
import { PlaceHeader, useLayer } from '../ui/index.ts';
import { PLACES, type PlaceId } from './model.ts';
import { panelStore } from './registry.ts';

export function usePlaceOpen(id: PlaceId): boolean {
  return useSyncExternalStore(panelStore.subscribe, () => panelStore.model.place === id);
}

export interface PlaceProps {
  id: PlaceId;
  icon: ReactNode;
  count?: number;
  /** At most two controls for the header. */
  actions?: ReactNode;
  /** One level down: what is open there, and the way back up. */
  inside?: { title: string; onBack: () => void };
  /** Stays above the body when it scrolls: tabs, a search box. */
  tools?: ReactNode;
  /** The body has its own padding and scrolling. */
  bare?: boolean;
  testId?: string;
  children: ReactNode;
}

export function Place(props: PlaceProps) {
  const open = usePlaceOpen(props.id);
  const slot = useSyncExternalStore(panelStore.subscribe, () => panelStore.placeSlot);
  return open && slot ? createPortal(<OpenPlace {...props} />, slot) : null;
}

function OpenPlace({ id, icon, count, actions, inside, tools, bare, testId, children }: PlaceProps) {
  const full = useSyncExternalStore(panelStore.subscribe, () => panelStore.model.maximized);
  const box = useRef<HTMLDivElement>(null);
  const close = () => panelStore.update((m) => m.closePlace());
  const setFull = (on: boolean) => panelStore.update((m) => m.setMaximized(on));

  // The keyboard moves in with the place, and goes back to where it was when the place closes.
  useEffect(() => {
    const before = document.activeElement as HTMLElement | null;
    box.current?.focus({ preventScroll: true });
    return () => {
      if (document.activeElement === document.body) before?.focus({ preventScroll: true });
    };
  }, []);

  // Escape, while the keyboard is in the place or it fills the window: one level up, then out of full
  // screen, then closed.
  useLayer(
    'panel',
    true,
    () => {
      if (inside) inside.onBack();
      else if (full) setFull(false);
      else close();
    },
    () => full || Boolean(box.current?.contains(document.activeElement)),
  );

  const name = PLACES[id];
  return (
    <div className="place" ref={box} tabIndex={-1} role="region" aria-label={name} data-testid={testId ?? 'place'} data-place={id}>
      <div className="place-top" {...(full ? dragHandlers() : {})}>
        {full && <ShowSidebar />}
        <PlaceHeader
          title={
            inside ? (
              <>
                <span className="place-path">{name} / </span>
                {inside.title}
              </>
            ) : (
              name
            )
          }
          icon={icon}
          onBack={inside?.onBack}
          count={inside ? undefined : count}
          full={full}
          onFull={() => setFull(!full)}
          onClose={close}
          end={full && <CaptionButtons />}
        >
          {actions}
        </PlaceHeader>
      </div>
      {tools && <div className="ui-place-tools">{tools}</div>}
      <div className={bare ? 'place-bare' : 'ui-place-body'}>
        <ErrorBoundary name={name}>{children}</ErrorBoundary>
      </div>
    </div>
  );
}
