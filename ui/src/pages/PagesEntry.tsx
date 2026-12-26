// The sidebar's Pages entry: how many pages the active profile has pinned, and the place that shows
// them. The mounting sidebar passes the active profile's id, or nothing for every page.

import { useCallback, useEffect, useMemo, useState, type ReactNode } from 'react';
import type { Api } from '../api/client.ts';
import type { EventBus } from '../api/events.ts';
import { usePlaceOpen } from '../panel/Place.tsx';
import { pageOps, type PinnedPage } from './api.ts';
import { PagesPlace } from './PagesPlace.tsx';

export interface PagesEntry {
  /** Pages pinned by the active profile, for the tile's badge. */
  count: number;
  /** The place itself, mounted by whoever holds the entry. */
  place: ReactNode;
}

export function usePagesEntry(api: Api, bus: EventBus, profileId?: string | null): PagesEntry {
  const ops = useMemo(() => pageOps(api), [api]);
  const open = usePlaceOpen('pages');
  const [pages, setPages] = useState<PinnedPage[] | null>(null);
  const [error, setError] = useState<string | null>(null);

  const refresh = useCallback(() => {
    ops
      .list(profileId)
      .then((r) => {
        setPages(r.pages);
        setError(null);
      })
      .catch((e: unknown) => setError(e instanceof Error ? e.message : String(e)));
  }, [ops, profileId]);

  // A page's file changes without an event, so opening the place reads again.
  useEffect(() => {
    refresh();
    return bus.on('pages_changed', refresh);
  }, [bus, refresh, open]);

  return { count: pages?.length ?? 0, place: open ? <PagesPlace pages={pages} error={error} profileId={profileId} onRetry={refresh} /> : null };
}
