// An open list as a grid of pictures, one section per month, newest first. One tile takes Tab; the
// arrow keys move (Shift chooses the run), Space chooses, Enter opens, Delete removes what is chosen
// (with Undo) and Ctrl+A chooses all. Escape is the view's.

import { useEffect, useRef, type KeyboardEvent } from 'react';
import { mayMove } from '../shell/motion.ts';
import { Button, GroupHead } from '../ui/index.ts';
import { gridStep, type GridKey, type MonthGroup } from './model.ts';
import { Picture, type PictureActs } from './Picture.tsx';
import type { LibraryState, LibraryStore } from './store.ts';

const GRID_KEYS = new Set<string>(['ArrowLeft', 'ArrowRight', 'ArrowUp', 'ArrowDown', 'Home', 'End']);

export function LibraryGrid({ store, s, groups, order, now, acts }: { store: LibraryStore; s: LibraryState; groups: MonthGroup[]; order: string[]; now: number; acts: PictureActs }) {
  const tiles = useRef(new Map<string, HTMLButtonElement>());
  const more = useRef<HTMLDivElement>(null);
  const chosen = new Set(s.selection.ids);
  const focus = s.selection.focus && order.includes(s.selection.focus) ? s.selection.focus : (order[0] ?? null);
  const animate = s.fresh.size > 0 && mayMove();

  // The last rows come into view: read the next page.
  useEffect(() => {
    const el = more.current;
    if (!el || !s.cursor || typeof IntersectionObserver === 'undefined') return;
    const io = new IntersectionObserver((hits) => {
      if (hits.some((h) => h.isIntersecting)) void store.loadMore();
    });
    io.observe(el);
    return () => io.disconnect();
  }, [store, s.cursor]);

  const onKeyDown = (e: KeyboardEvent<HTMLDivElement>) => {
    if (e.altKey) return;
    const mod = e.ctrlKey || e.metaKey;
    if (GRID_KEYS.has(e.key) && !mod) {
      e.preventDefault();
      const rects = order.map((id) => {
        const r = tiles.current.get(id)?.getBoundingClientRect();
        return r ? { x: r.left, y: r.top, width: r.width, height: r.height } : { x: 0, y: 0, width: 0, height: 0 };
      });
      const to = order[gridStep(rects, focus ? order.indexOf(focus) : -1, e.key as GridKey)];
      if (!to) return;
      store.step(to, e.shiftKey, order);
      const el = tiles.current.get(to);
      el?.focus({ preventScroll: true });
      el?.scrollIntoView({ block: 'nearest' });
    } else if (e.key === 'a' && mod) {
      e.preventDefault();
      store.selectAll(order);
    } else if (e.key === ' ' && focus && e.target === tiles.current.get(focus)) {
      e.preventDefault();
      store.choose(focus, false, order);
    } else if (e.key === 'Delete' && s.selection.ids.length > 0) {
      e.preventDefault();
      void store.remove(s.selection.ids);
    }
  };

  return (
    <div className="lib-grid" role="group" aria-label="Pictures and files" data-testid="library-grid" data-size={s.size} data-choosing={chosen.size > 0 || undefined} onKeyDown={onKeyDown}>
      {groups.map((g) => (
        <section key={g.key} aria-label={g.label} data-testid="library-month" data-month={g.key}>
          <GroupHead>{g.label}</GroupHead>
          <div className="lib-tiles">
            {g.items.map((item) => (
              <Picture
                key={item.id}
                item={item}
                now={now}
                acts={acts}
                chosen={chosen.has(item.id)}
                onChoose={(run) => store.choose(item.id, run, order)}
                tabbed={focus === item.id}
                fresh={animate && s.fresh.has(item.id)}
                mainRef={(el) => {
                  if (el) tiles.current.set(item.id, el);
                  else tiles.current.delete(item.id);
                }}
              />
            ))}
          </div>
        </section>
      ))}
      {s.cursor && (
        <div ref={more} className="lib-more">
          <Button variant="text" disabled={s.loading} onClick={() => void store.loadMore()} data-testid="library-more">
            {s.loading ? 'Loading…' : 'Show more'}
          </Button>
        </div>
      )}
    </div>
  );
}
