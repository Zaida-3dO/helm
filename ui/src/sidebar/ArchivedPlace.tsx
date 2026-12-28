// The Archived place: the chats put away, beside the chat like the other places — a search over
// them, and rows that open or restore. It is a place, not a sidebar mode: the sidebar's footer
// button opens it, and nothing here changes the sidebar's list.

import { useCallback, useEffect, useMemo, useState } from 'react';
import { projectOps, type ProjectNode, type SidebarRow } from '../api/projects.ts';
import { Place, usePlaceOpen } from '../panel/Place.tsx';
import { useShell } from '../shell/context.ts';
import { Button, EmptyState, Item, ItemList, LoadingItems, TextInput, Tile, toast } from '../ui/index.ts';
import { IconArchive, IconRestore, IconSearch } from '../ui/icons.tsx';
import { SidebarActions } from './actions.ts';
import { SidebarData } from './data.ts';
import { sidebarUndo, type UndoEntry } from './undo.ts';
import { age } from './status.ts';
import './archived.css';

const showError = (text: string) => toast.show({ kind: 'error', text });

/** Mounted once in the frame; draws only while it is the open place. */
export function ArchivedPlace() {
  return usePlaceOpen('archived') ? <OpenArchived /> : null;
}

function OpenArchived() {
  const shell = useShell();
  const pops = useMemo(() => projectOps(shell.api), [shell.api]);
  const data = useMemo(() => new SidebarData(pops), [pops]);
  const act = useMemo(
    () => new SidebarActions({ api: shell.api, pops, ops: shell.ops, data, undo: sidebarUndo, onError: showError }),
    [shell.api, shell.ops, pops, data],
  );
  const [rows, setRows] = useState<SidebarRow[] | null>(null);
  const [cursor, setCursor] = useState<string | null>(null);
  const [projects, setProjects] = useState<ProjectNode[]>([]);
  const [query, setQuery] = useState('');
  const [now] = useState(() => Date.now());

  useEffect(() => {
    let live = true;
    void pops
      .list(false)
      .then((l) => live && setProjects(l))
      .catch(() => undefined);
    void pops
      .page('archived')
      .then((p) => {
        if (!live) return;
        setRows(p.rows);
        setCursor(p.nextCursor);
      })
      .catch(() => live && setRows([]));
    return () => {
      live = false;
    };
  }, [pops]);

  const more = useCallback(async () => {
    if (!cursor) return;
    try {
      const p = await pops.page('archived', cursor);
      setRows((r) => [...(r ?? []), ...p.rows]);
      setCursor(p.nextCursor);
    } catch (e) {
      showError(String((e as Error)?.message ?? e));
    }
  }, [pops, cursor]);

  /** A restored chat leaves this list at once, and the notice can put it away again. */
  const restoreRow = useCallback(
    async (r: SidebarRow) => {
      if (!(await act.restore(r))) return;
      setRows((rs) => (rs ?? []).filter((x) => x.chatId !== r.chatId));
      const entry: UndoEntry = {
        label: 'Restore chat',
        undo: async () => {
          await shell.ops.archive(r.chatId);
          // It is put away again: re-read the list so the chat shows in it.
          try {
            const p = await pops.page('archived');
            setRows(p.rows);
            setCursor(p.nextCursor);
          } catch {
            // The list stays as it is; the place reads it again when it opens.
          }
        },
        redo: async () => {
          await shell.ops.restore(r.chatId);
          setRows((rs) => (rs ?? []).filter((x) => x.chatId !== r.chatId));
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
    [act, shell.ops, pops],
  );

  const nameOf = useCallback((id: string) => projects.find((p) => p.id === id)?.name ?? '', [projects]);
  const q = query.trim().toLowerCase();
  const shown = (rows ?? []).filter((r) => !q || (r.title || 'Untitled').toLowerCase().includes(q) || nameOf(r.groupProjectId).toLowerCase().includes(q));

  return (
    <Place
      id="archived"
      icon={<IconArchive size={15} />}
      count={rows?.length}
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
        {rows === null ? (
          <LoadingItems rows={3} />
        ) : shown.length === 0 ? (
          <EmptyState icon={<IconArchive size={22} />} title={q ? 'Nothing matches' : 'No archived chats'} testId="archived-empty">
            {q ? 'Try another word.' : 'Chats you put away wait here.'}
          </EmptyState>
        ) : (
          <>
            <div className="archived-list">
              <ItemList label="Archived chats">
                {shown.map((r) => (
                  <Item
                    key={r.chatId}
                    lead={<Tile icon={<IconArchive size={15} />} tone="plain" />}
                    title={r.title || 'Untitled'}
                    sub={nameOf(r.groupProjectId) || undefined}
                    meta={age(r.lastActivityAt, now)}
                    onOpen={() => shell.chooseChat(r.chatId)}
                    actions={[{ id: 'restore', icon: <IconRestore size={14} />, label: `Restore ${r.title || 'chat'}`, onClick: () => void restoreRow(r) }]}
                    testId="archived-row"
                  />
                ))}
              </ItemList>
            </div>
            {cursor && (
              <div className="archived-more">
                <Button onClick={() => void more()}>Load more</Button>
              </div>
            )}
          </>
        )}
      </div>
    </Place>
  );
}
