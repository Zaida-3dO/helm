// The Library's body: the overview or an open list, the bar over it while anything is chosen, the
// details of one item, the picture viewer, and files dropped anywhere on it. It reads when it is shown
// and again whenever the host's copy of the list changes; nothing is read while it is hidden.

import { useEffect, useMemo, useRef, useState, useSyncExternalStore } from 'react';
import { dropLandsIn, parseFileDrop } from '../composer/refs.ts';
import { panelStore } from '../panel/registry.ts';
import { requestPane } from '../settings/registry.ts';
import { SETTINGS_DIALOG } from '../settings/SettingsDialog.tsx';
import { useShell } from '../shell/context.ts';
import { ImageViewer } from '../transcript/ImageViewer.tsx';
import { Button, ContextMenu, EmptyState, GroupHead, LoadFailed, toast, useLayer, type MenuItem } from '../ui/index.ts';
import { IconChat, IconFolderOpen, IconFolderPlus, IconImage, IconInfo, IconTrash, IconUpload, IconWarning, IconX, IconZoomIn } from '../ui/icons.tsx';
import { AlbumCovers, AlbumRail, albumMenu, listTitle } from './albums.tsx';
import type { LibraryAlbum, LibraryItem } from './api.ts';
import { LibraryDrawer } from './LibraryDrawer.tsx';
import { LibraryGrid } from './LibraryGrid.tsx';
import { peekLibraryPreview, useLibraryImage } from './libraryImages.ts';
import { INBOX, albumTitle, blockedText, countWords, drawnOrder, emptyWords, groupByMonth, inboxRule, isPicture, showsGrid, tileLine } from './model.ts';
import { Picture, type PictureActs } from './Picture.tsx';
import { AlbumPicker, ChatPicker, type AlbumPick } from './pickers.tsx';
import type { LibraryState, LibraryStore } from './store.ts';

/** How often the expiry marks and month headings are worked out again while shown. */
const CLOCK_MS = 60_000;

type Picking = { what: 'move' | 'copy' | 'chat'; ids: readonly string[]; anchor: HTMLElement } | null;
type Menu = { x: number; y: number; label: string; items: MenuItem[] } | null;

const words = (e: unknown) => (e instanceof Error ? e.message : String((e as { message?: unknown })?.message ?? e));

function LibraryViewer({ items, index, onIndex, onClose }: { items: LibraryItem[]; index: number; onIndex: (i: number) => void; onClose: () => void }) {
  const item = items[index] ?? items[0]!;
  const full = useLibraryImage(item.id);
  const thumb = peekLibraryPreview(item.id, item.preview);
  const images = useMemo(() => items.map((i) => ({ key: i.id, name: tileLine(i), size: i.size, width: i.width ?? 0, height: i.height ?? 0 })), [items]);
  return (
    <ImageViewer
      images={images}
      index={index}
      onIndex={onIndex}
      onClose={onClose}
      src={full.state === 'ready' ? full.url : thumb}
      state={full.state === 'ready' ? 'ready' : full.state === 'failed' && !thumb ? 'failed' : 'loading'}
      testId="library-viewer"
      imageTestId="library-viewer-image"
    />
  );
}

/** Whether files are being dragged over the box; dropping them calls `onDrop`. */
function useFileDrop(box: React.RefObject<HTMLElement | null>, onDrop: (paths: string[]) => void): boolean {
  const { bus } = useShell();
  const [over, setOver] = useState(false);
  const drop = useRef(onDrop);
  drop.current = onDrop;
  useEffect(
    () =>
      bus.on('file_drop', (e) => {
        const d = parseFileDrop(e as Record<string, unknown>);
        if (!d) return;
        const inside = d.phase !== 'leave' && dropLandsIn(box.current?.getBoundingClientRect() ?? null, d.x, d.y, window.devicePixelRatio || 1);
        setOver(inside && d.phase !== 'drop');
        if (inside && d.phase === 'drop' && d.paths.length > 0) drop.current(d.paths);
      }),
    [bus, box],
  );
  return over;
}

export function LibraryView({ store, s, onName }: { store: LibraryStore; s: LibraryState; onName: (album: LibraryAlbum | null) => void }) {
  const shell = useShell();
  const full = useSyncExternalStore(panelStore.subscribe, () => panelStore.model.maximized);
  const box = useRef<HTMLDivElement>(null);
  const [now, setNow] = useState(() => Date.now());
  const [viewing, setViewing] = useState<string | null>(null);
  const [picking, setPicking] = useState<Picking>(null);
  const [menu, setMenu] = useState<Menu>(null);
  const blocked = blockedText(s.status, s.available);
  const over = useFileDrop(box, (paths) => blocked === null && void store.add(paths));

  useEffect(() => {
    store.show();
    setNow(Date.now());
    const t = setInterval(() => setNow(Date.now()), CLOCK_MS);
    return () => {
      clearInterval(t);
      store.hide();
    };
  }, [store]);

  const grid = showsGrid(s.filter);
  const groups = useMemo(() => groupByMonth(s.items, now), [s.items, now]);
  const order = useMemo(() => drawnOrder(groups), [groups]);
  const pictures = useMemo(() => (grid ? groups.flatMap((g) => g.items) : s.recent).filter((i) => isPicture(i.mime)), [grid, groups, s.recent]);
  const chosen = s.selection.ids;
  const album = s.albums.find((a) => a.id === s.filter.album);
  const details = store.item(s.details);
  const viewed = pictures.findIndex((p) => p.id === viewing);

  useLayer('panel', chosen.length > 0, () => store.clear());

  const open = (item: LibraryItem) => (isPicture(item.mime) ? setViewing(item.id) : store.showDetails(item.id));

  const sendToChat = (ids: readonly string[], chatId: string) => {
    void store.ops
      .sendToChat([...ids], chatId)
      .then((r) => {
        if (r.attached > 0) shell.chooseChat(chatId);
        else toast.show({ kind: 'info', text: 'Nothing could be put in that chat.' });
      })
      .catch((e: unknown) => toast.show({ kind: 'error', text: `Could not put it in the chat: ${words(e)}` }));
  };

  const fileInto = async (what: 'move' | 'copy', ids: readonly string[], pick: AlbumPick) => {
    const target = 'album' in pick ? pick.album : await store.createAlbum(pick.name);
    if (!target) return;
    const n = ids.length === 1 ? '' : ` ${countWords(ids.length)}`;
    const args = what === 'move' ? { moveTo: target.id } : { copyTo: target.id };
    await store.update({ ids: [...ids], ...args }, `${what === 'move' ? 'Moved' : 'Added'}${n} to ${albumTitle(target)}`);
  };

  const acts: PictureActs = {
    open,
    toChat: (item, anchor) => setPicking({ what: 'chat', ids: [item.id], anchor }),
    more: (item, x, y, anchor) =>
      setMenu({
        x,
        y,
        label: tileLine(item),
        items: [
          isPicture(item.mime)
            ? { id: 'open', label: 'Enlarge', icon: <IconZoomIn size={14} />, onSelect: () => open(item) }
            : { id: 'open', label: 'Open', icon: <IconZoomIn size={14} />, onSelect: () => void store.openFile(item.id) },
          { id: 'details', label: 'Details', icon: <IconInfo size={14} />, onSelect: () => store.showDetails(item.id) },
          { id: 'chat', label: 'Put in a chat…', icon: <IconChat size={14} />, onSelect: () => setPicking({ what: 'chat', ids: [item.id], anchor }) },
          { id: 'copy', label: 'Add to an album…', icon: <IconFolderPlus size={14} />, separator: true, onSelect: () => setPicking({ what: 'copy', ids: [item.id], anchor }) },
          { id: 'move', label: 'Move to an album…', icon: <IconImage size={14} />, onSelect: () => setPicking({ what: 'move', ids: [item.id], anchor }) },
          { id: 'reveal', label: 'Show in folder', icon: <IconFolderOpen size={14} />, onSelect: () => void store.reveal(item.id) },
          { id: 'delete', label: 'Delete', icon: <IconTrash size={14} />, danger: true, separator: true, onSelect: () => void store.remove([item.id]) },
        ],
      }),
  };
  const albumMore = (a: LibraryAlbum, x: number, y: number) => setMenu({ x, y, label: a.name, items: albumMenu(store, a, () => onName(a)) });

  if (blocked) {
    const openHubSettings = () => {
      requestPane('hub');
      shell.openDialog(SETTINGS_DIALOG);
    };
    return (
      <div className="lib-root" data-testid="library-view" data-state="blocked">
        <EmptyState icon={<IconImage size={24} />} title="The Library needs the hub" action={<Button onClick={openHubSettings} data-testid="library-open-hub">Open hub settings</Button>} testId="library-blocked">
          {blocked}
        </EmptyState>
      </div>
    );
  }

  const away = Boolean(s.status?.configured && !s.status.reachable);
  const add = (
    <Button variant="primary" busy={s.adding !== null} onClick={() => void store.pickAndAdd()}>
      <IconUpload size={15} />
      Add pictures
    </Button>
  );
  const rule = s.filter.album === INBOX ? inboxRule(s.status?.inboxDays) : null;

  const list = () => {
    if (s.error && s.items.length === 0) return <LoadFailed what="The Library" why={s.error} onRetry={() => void store.load()} />;
    if (!s.loaded) return <GhostTiles />;
    if (s.items.length === 0) {
      const e = emptyWords(s.filter);
      return (
        <EmptyState icon={<IconImage size={24} />} tone={e.adds ? 'accent' : 'plain'} title={e.title} action={e.adds && add} testId="library-empty">
          {e.text}
        </EmptyState>
      );
    }
    return (
      <>
        {rule && (
          <p className="lib-rule" data-testid="library-inbox-rule">
            {rule}
          </p>
        )}
        <LibraryGrid store={store} s={s} groups={groups} order={order} now={now} acts={acts} />
      </>
    );
  };

  const overview = () => {
    if (s.error) return <LoadFailed what="The Library" why={s.error} onRetry={() => void store.refreshAlbums()} />;
    if (!s.started) return <GhostTiles />;
    const inbox = s.albums.find((a) => a.builtin === INBOX);
    if (!s.all?.count && !s.albums.some((a) => a.builtin === null)) {
      const e = emptyWords(s.filter);
      return (
        <EmptyState icon={<IconImage size={24} />} title={e.title} action={e.adds && add} testId="library-empty">
          {e.text}
        </EmptyState>
      );
    }
    return (
      <div className="lib-overview" data-testid="library-overview">
        {s.recent.length > 0 && (
          <section>
            <GroupHead
              end={
                <Button variant="text" small data-testid="library-recent-all" onClick={() => store.openList(INBOX)}>
                  See all {inbox?.count ?? s.recent.length}
                </Button>
              }
            >
              New from your phone
            </GroupHead>
            <div className="lib-strip" data-testid="library-recent">
              {s.recent.map((item) => (
                <Picture key={item.id} item={item} now={now} acts={acts} />
              ))}
            </div>
          </section>
        )}
        <AlbumCovers store={store} s={s} onNew={() => onName(null)} onMenu={albumMore} />
      </div>
    );
  };

  return (
    <div className="lib-root" ref={box} data-testid="library-view" data-loaded={grid ? s.loaded : s.started} data-state={away ? 'away' : 'ready'}>
      {(away || (s.error && s.items.length > 0)) && (
        <div className="lib-stale" role="status" data-testid="library-away">
          <IconWarning size={14} />
          <span>{away ? 'The hub is not answering. This is what this computer already had.' : s.error}</span>
          {!away && (
            <Button variant="text" small onClick={() => void store.load(true)}>
              Try again
            </Button>
          )}
        </div>
      )}
      <div className="lib-body">
        {full && grid && <AlbumRail store={store} s={s} onNew={() => onName(null)} onMenu={albumMore} />}
        <div className="lib-main">
          {chosen.length > 0 && (
            <div className="lib-selbar" role="toolbar" aria-label="What to do with the chosen ones" data-testid="library-selection">
              <Button variant="icon" label="Choose none" data-testid="library-selection-clear" onClick={() => store.clear()}>
                <IconX size={15} />
              </Button>
              <b data-testid="library-selection-count">{chosen.length} chosen</b>
              <Button small data-testid="library-send" onClick={(e) => setPicking({ what: 'chat', ids: chosen, anchor: e.currentTarget })}>
                <IconChat size={14} />
                Put in a chat
              </Button>
              <Button small data-testid="library-copy" onClick={(e) => setPicking({ what: 'copy', ids: chosen, anchor: e.currentTarget })}>
                <IconFolderPlus size={14} />
                Add to an album
              </Button>
              <Button small data-testid="library-move" onClick={(e) => setPicking({ what: 'move', ids: chosen, anchor: e.currentTarget })}>
                <IconImage size={14} />
                Move
              </Button>
              <Button variant="icon" label="Delete" className="ui-btn-icon-danger" data-testid="library-delete" onClick={() => void store.remove(chosen)}>
                <IconTrash size={15} />
              </Button>
            </div>
          )}
          <div className="lib-scroll">{grid ? list() : overview()}</div>
        </div>
        {details && <LibraryDrawer key={details.id} store={store} s={s} item={details} now={now} onEnlarge={() => setViewing(details.id)} onSendToChat={(anchor) => setPicking({ what: 'chat', ids: [details.id], anchor })} />}
      </div>
      {over && (
        <div className="lib-drop" data-testid="library-drop">
          <IconUpload size={24} />
          <b>Add to {album && album.builtin === null ? listTitle(s) : 'the Library'}</b>
        </div>
      )}
      {viewed >= 0 && <LibraryViewer items={pictures} index={viewed} onIndex={(i) => setViewing(pictures[i]?.id ?? null)} onClose={() => setViewing(null)} />}
      {picking && picking.what !== 'chat' && (
        <AlbumPicker
          anchor={{ current: picking.anchor }}
          albums={s.albums}
          exclude={album ? new Set([album.id]) : undefined}
          heading={picking.what === 'move' ? 'Move to an album' : 'Add to an album'}
          onClose={() => setPicking(null)}
          onPick={(pick) => void fileInto(picking.what as 'move' | 'copy', picking.ids, pick)}
        />
      )}
      {picking?.what === 'chat' && <ChatPicker anchor={{ current: picking.anchor }} onClose={() => setPicking(null)} onPick={(chatId) => sendToChat(picking.ids, chatId)} />}
      {menu && <ContextMenu {...menu} testId="library-menu" onClose={() => setMenu(null)} />}
    </div>
  );
}

function GhostTiles() {
  return (
    <div className="lib-tiles" role="status" aria-label="Loading" data-testid="library-loading">
      {Array.from({ length: 8 }, (_, i) => (
        <span key={i} className="lib-ghost" />
      ))}
    </div>
  );
}
