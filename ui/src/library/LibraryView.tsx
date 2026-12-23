// The Library view: the album rail, a top bar (search, whose items, tile size), the grid grouped by
// day, a selection bar while anything is selected (Move to, Copy to, Send to chat, Delete), and the
// details drawer for one selected item. Pictures open in the app's image viewer. It reads when it
// is shown and again whenever the host's copy of the list changes; nothing is read while hidden.
// Escape clears the selection.

import { useEffect, useMemo, useRef, useState, useSyncExternalStore, type ReactNode } from 'react';
import { requestPane } from '../settings/registry.ts';
import { SETTINGS_DIALOG } from '../settings/SettingsDialog.tsx';
import { useShell } from '../shell/context.ts';
import { ImageViewer } from '../transcript/ImageViewer.tsx';
import { Button, ContextMenu, Picker, Segmented, TextInput, toast, useLayer } from '../ui/index.ts';
import { IconSearch, IconX } from '../ui/icons.tsx';
import { WheelMark } from '../ui/status/index.ts';
import type { LibraryItem } from './api.ts';
import { AlbumRail } from './AlbumRail.tsx';
import { LibraryDrawer } from './LibraryDrawer.tsx';
import { LibraryGrid } from './LibraryGrid.tsx';
import { peekLibraryPreview, useLibraryImage } from './libraryImages.ts';
import { ALL_ALBUMS, albumTitle, blockedText, countWords, drawnOrder, emptyText, groupByDay, isPicture, personChoices, tileLine, type PersonFilter } from './model.ts';
import { AlbumPicker, ChatPicker, type AlbumPick } from './pickers.tsx';
import { libraryStoreFor, restorePanel, type LibraryStore, type TileSize } from './store.ts';

/** The search waits this long after the last key before asking. */
const SEARCH_DELAY_MS = 200;
/** How often the expiry marks and day headings are worked out again while shown. */
const CLOCK_MS = 60_000;

type Picking = { what: 'move' | 'copy' | 'send'; anchor: HTMLElement } | null;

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

/** The plain-words page shown instead of the grid when there is nothing to show yet. */
function Quiet({ text, testId, children }: { text: string; testId: string; children?: ReactNode }) {
  return (
    <div className="lib-quiet" data-testid={testId}>
      <p>{text}</p>
      {children}
    </div>
  );
}

function SearchBox({ store, query }: { store: LibraryStore; query: string }) {
  const [text, setText] = useState(query);
  useEffect(() => setText(query), [query]);
  useEffect(() => {
    if (text === query) return;
    const t = setTimeout(() => store.setFilter({ query: text }), SEARCH_DELAY_MS);
    return () => clearTimeout(t);
  }, [store, text, query]);
  useLayer('search', text.length > 0, () => setText(''), () => text.length > 0);
  return (
    <label className="lib-search">
      <IconSearch size={13} />
      <TextInput type="search" placeholder="Search captions, names and albums" aria-label="Search the Library" value={text} onChange={(e) => setText(e.target.value)} data-testid="library-search" />
    </label>
  );
}

export function LibraryView({ visible }: { visible: boolean }) {
  const shell = useShell();
  const store = libraryStoreFor(shell.api);
  const s = useSyncExternalStore(store.subscribe, store.snapshot);
  const [now, setNow] = useState(() => Date.now());
  const [viewer, setViewer] = useState<number | null>(null);
  const [picking, setPicking] = useState<Picking>(null);
  const [menu, setMenu] = useState<{ x: number; y: number; item: LibraryItem } | null>(null);
  const moveRef = useRef<HTMLButtonElement>(null);
  const copyRef = useRef<HTMLButtonElement>(null);
  const sendRef = useRef<HTMLButtonElement>(null);

  useEffect(() => {
    if (!visible) {
      store.hide();
      return;
    }
    store.show();
    setNow(Date.now());
    const t = setInterval(() => setNow(Date.now()), CLOCK_MS);
    return () => clearInterval(t);
  }, [visible, store]);

  const groups = useMemo(() => groupByDay(s.items, now), [s.items, now]);
  const order = useMemo(() => drawnOrder(groups), [groups]);
  const byId = useMemo(() => new Map(s.items.map((i) => [i.id, i])), [s.items]);
  const pictures = useMemo(() => order.map((id) => byId.get(id)!).filter((i) => isPicture(i.mime)), [order, byId]);
  const selected = s.selection.ids;
  const single = selected.length === 1 ? byId.get(selected[0]!) : undefined;
  const album = s.filter.album === ALL_ALBUMS ? undefined : s.albums.find((a) => a.id === s.filter.album);
  const people = useMemo(() => personChoices(s.people, s.items), [s.people, s.items]);
  const blocked = s.status || !s.available ? blockedText(s.status, s.available) : null;

  useLayer('panel', visible && selected.length > 0, () => store.clear());

  const open = (item: LibraryItem) => {
    if (isPicture(item.mime)) {
      const at = pictures.findIndex((p) => p.id === item.id);
      if (at >= 0) setViewer(at);
    } else {
      void store.openFile(item.id);
    }
  };

  const sendToChat = (ids: readonly string[], chatId: string) => {
    void store.ops
      .sendToChat([...ids], chatId)
      .then((r) => {
        if (!(r.attached > 0)) {
          toast.show({ kind: 'info', text: 'Nothing could be attached to that chat.' });
          return;
        }
        restorePanel();
        shell.select(chatId);
      })
      .catch((e: unknown) => toast.show({ kind: 'error', text: `Could not send to the chat: ${e instanceof Error ? e.message : String((e as { message?: unknown })?.message ?? e)}` }));
  };

  const fileInto = async (what: 'move' | 'copy', pick: AlbumPick) => {
    const target = 'album' in pick ? pick.album : await store.createAlbum(pick.name);
    if (!target) return;
    const ids = [...selected];
    const name = albumTitle(target);
    const n = ids.length === 1 ? '' : ` ${ids.length} items`;
    await store.update(what === 'move' ? { ids, moveTo: target.id } : { ids, copyTo: target.id }, what === 'move' ? `Moved${n} to ${name}` : `Copied${n} to ${name}`);
  };

  const startPick = (what: 'move' | 'copy' | 'send') => {
    const anchor = (what === 'move' ? moveRef : what === 'copy' ? copyRef : sendRef).current;
    if (anchor) setPicking({ what, anchor });
  };

  const openHubSettings = () => {
    requestPane('hub');
    shell.openDialog(SETTINGS_DIALOG);
  };

  const unreachable = s.status?.configured && s.status.peerAccess && !s.status.reachable;
  const showGrid = !blocked && s.loaded && s.items.length > 0;

  return (
    <div className="lib-root" data-testid="library-view" data-loaded={s.loaded ? 'true' : 'false'} data-state={blocked ? 'blocked' : unreachable ? 'away' : 'ready'}>
      {blocked ? (
        <Quiet text={blocked} testId="library-blocked">
          <Button variant="secondary" onClick={openHubSettings} data-testid="library-open-hub">
            Open hub settings
          </Button>
        </Quiet>
      ) : (
        <div className="lib-body">
          <AlbumRail store={store} s={s} />
          <div className="lib-main">
            <div className="lib-bar">
              <SearchBox store={store} query={s.filter.query} />
              <Picker<PersonFilter>
                label="Whose items"
                value={s.filter.person}
                options={people.map((p) => ({ value: p.value, title: p.label }))}
                onChange={(person) => store.setFilter({ person })}
                className="lib-person"
                testId="library-person"
              />
              <Segmented<TileSize>
                label="Tile size"
                testId="library-size"
                value={s.size}
                onChange={(size) => store.setSize(size)}
                options={[
                  { value: 'small', label: 'Small' },
                  { value: 'large', label: 'Large' },
                ]}
              />
            </div>
            {unreachable && (
              <div className="lib-banner" role="status" data-testid="library-away">
                The hub can't be reached right now. What shows here is this computer's copy.
              </div>
            )}
            {s.error && (
              <div className="lib-banner lib-banner-error" role="alert" data-testid="library-error">
                <span>{s.error}</span>
                <Button variant="text" onClick={() => void store.load()}>
                  Retry
                </Button>
              </div>
            )}
            {selected.length > 0 && (
              <div className="lib-selbar" role="toolbar" aria-label="Selected items" data-testid="library-selection">
                <span className="lib-selcount" data-testid="library-selection-count">
                  {countWords(selected.length)} selected
                </span>
                <Button ref={moveRef} variant="text" data-testid="library-move" onClick={() => startPick('move')}>
                  Move to…
                </Button>
                <Button ref={copyRef} variant="text" data-testid="library-copy" onClick={() => startPick('copy')}>
                  Copy to…
                </Button>
                <Button ref={sendRef} variant="text" data-testid="library-send" onClick={() => startPick('send')}>
                  Send to chat…
                </Button>
                <Button variant="text" danger data-testid="library-delete" onClick={() => void store.remove(selected)}>
                  Delete
                </Button>
                <Button variant="icon" label="Clear selection" className="lib-selclear" data-testid="library-selection-clear" onClick={() => store.clear()}>
                  <IconX size={13} />
                </Button>
              </div>
            )}
            <div className="lib-scroll">
              {!s.loaded && (
                <div className="lib-quiet" data-testid="library-loading">
                  <WheelMark size={20} state="working" />
                  <p>Reading the Library…</p>
                </div>
              )}
              {s.loaded && s.items.length === 0 && !s.error && <Quiet text={emptyText(s.filter, album)} testId="library-empty" />}
              {showGrid && <LibraryGrid store={store} s={s} groups={groups} order={order} now={now} onOpen={open} onMenu={(item, x, y) => setMenu({ x, y, item })} />}
            </div>
          </div>
          {single && s.drawer && (
            <LibraryDrawer
              key={single.id}
              store={store}
              s={s}
              item={single}
              now={now}
              onOpen={open}
              onSendToChat={(anchor) => setPicking({ what: 'send', anchor })}
            />
          )}
        </div>
      )}
      {viewer !== null && pictures.length > 0 && (
        <LibraryViewer items={pictures} index={Math.min(viewer, pictures.length - 1)} onIndex={setViewer} onClose={() => setViewer(null)} />
      )}
      {picking && picking.what !== 'send' && (
        <AlbumPicker
          anchor={{ current: picking.anchor }}
          albums={s.albums}
          exclude={picking.what === 'move' && album ? new Set([album.id]) : undefined}
          heading={picking.what === 'move' ? 'Move to album' : 'Copy to album'}
          onClose={() => setPicking(null)}
          onPick={(pick) => void fileInto(picking.what as 'move' | 'copy', pick)}
        />
      )}
      {picking?.what === 'send' && <ChatPicker anchor={{ current: picking.anchor }} onClose={() => setPicking(null)} onPick={(chatId) => sendToChat(selected, chatId)} />}
      {menu && (
        <ContextMenu
          x={menu.x}
          y={menu.y}
          label={tileLine(menu.item)}
          testId="library-item-menu"
          onClose={() => setMenu(null)}
          items={[
            { id: 'open', label: 'Open', onSelect: () => open(menu.item) },
            { id: 'reveal', label: 'Show in folder', onSelect: () => void store.reveal(menu.item.id) },
            { id: 'move', label: 'Move to…', separator: true, onSelect: () => startPick('move') },
            { id: 'copy', label: 'Copy to…', onSelect: () => startPick('copy') },
            { id: 'send', label: 'Send to chat…', onSelect: () => startPick('send') },
            { id: 'delete', label: 'Delete', danger: true, separator: true, onSelect: () => void store.remove(selected) },
          ]}
        />
      )}
    </div>
  );
}
