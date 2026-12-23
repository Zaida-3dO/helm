// The Library's grid: one section per day, newest first, a square tile per item with its caption
// on one line under it. Pictures show their preview; other files show their extension and name.
// A tile carries the owner's initial when it is someone else's and a small mark when it is due
// to be removed within a few days. Click, Ctrl and Shift select; the arrow keys move (Shift
// extends), Enter opens, Delete removes (with Undo), Ctrl+A selects all. Escape is the view's.

import { useEffect, useRef, type KeyboardEvent, type MouseEvent } from 'react';
import { IconCheck, IconClock } from '../ui/icons.tsx';
import { Button } from '../ui/index.ts';
import { mayMove } from '../shell/motion.ts';
import type { LibraryItem } from './api.ts';
import { useLibraryPreview } from './libraryImages.ts';
import { expiryMark, fileBadge, gridStep, ownerInitial, tileLine, wantsPreview, type DayGroup, type GridKey } from './model.ts';
import type { LibraryState, LibraryStore } from './store.ts';

const GRID_KEYS = new Set<string>(['ArrowLeft', 'ArrowRight', 'ArrowUp', 'ArrowDown', 'Home', 'End']);

/** A file's face: its extension large, its name small. Also what a picture falls back to. */
export function FileFace({ item }: { item: LibraryItem }) {
  return (
    <span className="lib-file" aria-hidden="true">
      <span className="lib-file-ext">{fileBadge(item.name, item.mime)}</span>
      <span className="lib-file-name">{item.name}</span>
    </span>
  );
}

/** The preview when there is one; the file face while there is none. */
export function ItemFace({ item }: { item: LibraryItem }) {
  if (!wantsPreview(item)) return <FileFace item={item} />;
  return <PreviewFace item={item} />;
}

function PreviewFace({ item }: { item: LibraryItem }) {
  const p = useLibraryPreview(item.id, item.preview);
  if (p.state === 'failed') return <FileFace item={item} />;
  if (p.state === 'loading') return <span className="lib-face-wait" aria-hidden="true" />;
  return <img className="lib-face-img" src={p.url} alt="" draggable={false} />;
}

function Tile({
  item,
  selected,
  focused,
  fresh,
  now,
  tileRef,
  onClick,
  onOpen,
  onMenu,
}: {
  item: LibraryItem;
  selected: boolean;
  focused: boolean;
  fresh: boolean;
  now: number;
  tileRef: (el: HTMLDivElement | null) => void;
  onClick: (e: MouseEvent) => void;
  onOpen: () => void;
  onMenu: (e: MouseEvent) => void;
}) {
  const expiry = expiryMark(item.expiresAt, now);
  const line = tileLine(item);
  return (
    <div
      ref={tileRef}
      role="option"
      aria-selected={selected}
      aria-label={line}
      tabIndex={focused ? 0 : -1}
      className="lib-tile"
      data-testid="library-item"
      data-item-id={item.id}
      data-selected={selected ? 'true' : undefined}
      data-fresh={fresh ? 'true' : undefined}
      onClick={onClick}
      onDoubleClick={onOpen}
      onContextMenu={onMenu}
    >
      <div className="lib-thumb">
        <ItemFace item={item} />
        {!item.mine && (
          <span className="lib-owner" title={`${item.owner.name}'s`} data-testid="library-item-owner">
            {ownerInitial(item.owner.name)}
          </span>
        )}
        {expiry && (
          <span className="lib-expiry" title={expiry.long} data-testid="library-item-expiry">
            <IconClock size={11} />
            {expiry.short}
          </span>
        )}
        {selected && (
          <span className="lib-check" aria-hidden="true">
            <IconCheck size={12} />
          </span>
        )}
      </div>
      <div className={`lib-line${item.caption.trim() ? '' : ' lib-line-name'}`} title={item.caption.trim() ? `${item.caption}\n${item.name}` : item.name} data-testid="library-item-caption">
        {line}
      </div>
    </div>
  );
}

export function LibraryGrid({
  store,
  s,
  groups,
  order,
  now,
  onOpen,
  onMenu,
}: {
  store: LibraryStore;
  s: LibraryState;
  groups: DayGroup[];
  order: string[];
  now: number;
  onOpen: (item: LibraryItem) => void;
  onMenu: (item: LibraryItem, x: number, y: number) => void;
}) {
  const tiles = useRef(new Map<string, HTMLDivElement>());
  const more = useRef<HTMLDivElement>(null);
  const selected = new Set(s.selection.ids);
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

  const focusTile = (id: string) => {
    const el = tiles.current.get(id);
    el?.focus({ preventScroll: true });
    el?.scrollIntoView({ block: 'nearest' });
  };

  const onKeyDown = (e: KeyboardEvent<HTMLDivElement>) => {
    if (e.altKey) return;
    const mod = e.ctrlKey || e.metaKey;
    if (GRID_KEYS.has(e.key) && !mod) {
      e.preventDefault();
      const rects = order.map((id) => {
        const r = tiles.current.get(id)?.getBoundingClientRect();
        return r ? { x: r.left, y: r.top, width: r.width, height: r.height } : { x: 0, y: 0, width: 0, height: 0 };
      });
      const at = gridStep(rects, focus ? order.indexOf(focus) : -1, e.key as GridKey);
      const to = order[at];
      if (!to) return;
      store.step(to, e.shiftKey, order);
      focusTile(to);
      return;
    }
    if (e.key === 'a' && mod) {
      e.preventDefault();
      store.selectAll(order);
      return;
    }
    if (e.key === ' ' && focus) {
      e.preventDefault();
      store.click(focus, { ctrl: true }, order);
      return;
    }
    if (e.key === 'Enter' && focus) {
      e.preventDefault();
      const item = s.items.find((i) => i.id === focus);
      if (item) onOpen(item);
      return;
    }
    if (e.key === 'Delete' && s.selection.ids.length > 0) {
      e.preventDefault();
      void store.remove(s.selection.ids);
    }
  };

  return (
    <div className="lib-grid" role="listbox" aria-multiselectable="true" aria-label="Library items" data-testid="library-grid" data-size={s.size} onKeyDown={onKeyDown}>
      {groups.map((g) => (
        <section key={g.key} className="lib-day" role="group" aria-label={g.label} data-testid="library-day" data-day={g.key}>
          <h3 className="lib-day-head">{g.label}</h3>
          <div className="lib-tiles">
            {g.items.map((item) => (
              <Tile
                key={item.id}
                item={item}
                selected={selected.has(item.id)}
                focused={focus === item.id}
                fresh={animate && s.fresh.has(item.id)}
                now={now}
                tileRef={(el) => {
                  if (el) tiles.current.set(item.id, el);
                  else tiles.current.delete(item.id);
                }}
                onClick={(e) => {
                  store.click(item.id, { ctrl: e.ctrlKey || e.metaKey, shift: e.shiftKey }, order);
                  (e.currentTarget as HTMLElement).focus({ preventScroll: true });
                }}
                onOpen={() => onOpen(item)}
                onMenu={(e) => {
                  e.preventDefault();
                  if (!selected.has(item.id)) store.selectOne(item.id);
                  onMenu(item, e.clientX, e.clientY);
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
