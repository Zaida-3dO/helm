// The Archived place: the chats put away, beside the chat like the other places — a search over
// them, and rows that open or restore. It is a place, not a sidebar mode: the sidebar's footer
// button opens it, and nothing here changes the sidebar's list.

import { useCallback, useEffect, useMemo, useState, useSyncExternalStore } from 'react';
import { projectOps, type SidebarRow } from '../api/projects.ts';
import { useDevices, useRemoteList } from '../devices/hooks.ts';
import { otherDevices } from '../devices/model.ts';
import { Place, usePlaceOpen } from '../panel/Place.tsx';
import { rowsForProfile, useProfiles } from '../profiles/index.ts';
import { useShell } from '../shell/context.ts';
import { Button, EmptyState, Item, ItemList, LoadFailed, LoadingItems, TextInput, Tile, toast } from '../ui/index.ts';
import { IconArchive, IconRestore, IconSearch } from '../ui/icons.tsx';
import { SidebarActions } from './actions.ts';
import { SidebarData } from './data.ts';
import { archivedRows } from './model.ts';
import { sidebarUndo, type UndoEntry } from './undo.ts';
import { age } from './status.ts';
import './archived.css';

const showError = (text: string) => toast.show({ kind: 'error', text });

/** Mounted once in the frame; draws only while it is the open place. */
export function ArchivedPlace() {
  const [round, setRound] = useState(0);
  return usePlaceOpen('archived') ? <OpenArchived key={round} startOver={() => setRound((n) => n + 1)} /> : null;
}

function OpenArchived({ startOver }: { startOver: () => void }) {
  const shell = useShell();
  const pops = useMemo(() => projectOps(shell.api), [shell.api]);
  const data = useMemo(() => new SidebarData(pops), [pops]);
  const act = useMemo(
    () => new SidebarActions({ api: shell.api, pops, ops: shell.ops, data, undo: sidebarUndo, onError: showError }),
    [shell.api, shell.ops, pops, data],
  );
  const snap = useSyncExternalStore(data.subscribe, data.getSnapshot);
  // Whose chats these are goes by the profile on show, as in the sidebar.
  const { snap: prof } = useProfiles(shell.api, shell.bus);
  const activeProfile = prof.view?.activeId ?? null;
  const { snap: dev } = useDevices(shell.api, shell.bus);
  const selfUid = otherDevices(dev.list).length > 0 ? dev.list!.self : null;
  const { snap: other, loadMore: loadMoreRemote } = useRemoteList(shell.api, shell.bus, selfUid, activeProfile, true);
  // Restored from here: another PC's copy of the list may still hold the chat for a moment.
  const [gone, setGone] = useState<ReadonlySet<string>>(() => new Set());
  const [query, setQuery] = useState('');
  const [now] = useState(() => Date.now());

  useEffect(() => void data.loadProjects(), [data]);
  // Follow the host while open, so a chat archived or restored elsewhere shows.
  useEffect(() => data.connect(shell.bus), [data, shell.bus]);

  const paging = snap.paging.archived;
  const rows = useMemo(() => {
    const mine = rowsForProfile(snap.rows.filter((r) => r.archived), activeProfile, prof.ids);
    return archivedRows(mine, other.rows, new Set(snap.rows.map((r) => r.chatId)), gone);
  }, [snap.rows, activeProfile, prof.ids, other.rows, gone]);
  const failed = paging.error ?? other.error;
  // The first read, and on past pages that hold only other people's chats.
  const reading = rows.length === 0 && !paging.complete && paging.error === null;
  useEffect(() => {
    if (reading && !paging.loading) void data.moreFromTop('archived');
  }, [data, reading, paging.loading]);

  const more = !paging.complete || other.more || other.error !== null;
  const loadMore = () => {
    // The other PCs' list has no second try of its own.
    if (other.error !== null) return startOver();
    void data.moreFromTop('archived');
    loadMoreRemote();
  };

  /** A restored chat leaves this list at once, and the notice can put it away again. */
  const restoreRow = useCallback(
    async (r: SidebarRow) => {
      if (!(await act.restore(r))) return;
      const left = (yes: boolean) =>
        setGone((g) => {
          const next = new Set(g);
          if (yes) next.add(r.chatId);
          else next.delete(r.chatId);
          return next;
        });
      left(true);
      const entry: UndoEntry = {
        label: 'Restore chat',
        undo: async () => {
          await shell.ops.archive(r.chatId);
          await data.refetch([r.chatId]);
          left(false);
        },
        redo: async () => {
          await shell.ops.restore(r.chatId);
          await data.refetch([r.chatId]);
          left(true);
        },
      };
      sidebarUndo.push(entry);
      toast.show({
        kind: 'undo',
        icon: 'archive',
        text: `Restored “${r.title || 'Untitled chat'}”`,
        action: { label: 'Undo', hint: 'Ctrl+Z', run: () => void sidebarUndo.undoEntry(entry) },
      });
    },
    [act, shell.ops, data],
  );

  const names = useMemo(() => new Map([...other.projects, ...snap.projects].map((p) => [p.id, p.name])), [other.projects, snap.projects]);
  /** The project, and the PC a chat runs on when that is not this one. */
  const under = (r: SidebarRow): string => {
    const uid = other.hosts.get(r.chatId);
    const pc = uid ? (dev.list?.devices.find((d) => d.uid === uid)?.name ?? 'Another PC') : '';
    return [names.get(r.groupProjectId), pc].filter(Boolean).join(' · ');
  };
  const q = query.trim().toLowerCase();
  const shown = rows.filter((r) => !q || (r.title || 'Untitled').toLowerCase().includes(q) || under(r).toLowerCase().includes(q));

  return (
    <Place
      id="archived"
      icon={<IconArchive size={15} />}
      count={rows.length}
      tools={
        <div className="archived-search" data-testid="archived-search">
          <IconSearch size={14} />
          <TextInput
            type="text"
            placeholder="Search archived chats…"
            aria-label="Search archived chats"
            value={query}
            onChange={(e) => setQuery(e.target.value)}
          />
        </div>
      }
    >
      <div className="archived-body" data-testid="archived-place">
        {reading ? (
          <LoadingItems rows={3} />
        ) : rows.length === 0 && failed !== null ? (
          <LoadFailed what="The archived chats" why={failed} onRetry={loadMore} />
        ) : (
          <>
            {shown.length === 0 ? (
              <EmptyState icon={<IconArchive size={22} />} title={q ? 'Nothing matches' : 'No archived chats'} testId="archived-empty">
                {!q ? 'Chats you put away wait here.' : more ? 'Only the chats loaded so far were searched. Load more, or try another word.' : 'Try another word.'}
              </EmptyState>
            ) : (
              <div className="archived-list">
                <ItemList label="Archived chats">
                  {shown.map((r) => (
                    <Item
                      key={r.chatId}
                      lead={<Tile icon={<IconArchive size={15} />} tone="plain" />}
                      title={r.title || 'Untitled'}
                      sub={under(r) || undefined}
                      meta={age(r.lastActivityAt, now)}
                      onOpen={() => shell.chooseChat(r.chatId)}
                      actions={[{ id: 'restore', icon: <IconRestore size={14} />, label: `Restore ${r.title || 'chat'}`, onClick: () => void restoreRow(r) }]}
                      testId="archived-row"
                    />
                  ))}
                </ItemList>
              </div>
            )}
            {more && (
              <div className="archived-more">
                {failed !== null && <span role="alert">Some archived chats could not be read.</span>}
                <Button busy={paging.loading || other.loading} onClick={loadMore}>
                  {failed !== null ? 'Try again' : 'Load more'}
                </Button>
              </div>
            )}
          </>
        )}
      </div>
    </Place>
  );
}
