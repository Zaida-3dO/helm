// The albums: as covers on the overview, as a list beside an open one in full screen, and what can be
// done to one (rename it, share it or keep it personal, delete it). What the phone sent, what chats
// filed and everything together are lists of the same kind that cannot be changed.

import { useState, type MouseEvent, type ReactNode } from 'react';
import { Button, Dialog, Field, GroupHead, TextInput, type MenuItem } from '../ui/index.ts';
import { IconChat, IconGrid, IconImage, IconPeople, IconPhone, IconPlus, IconRename, IconTrash } from '../ui/icons.tsx';
import type { LibraryAlbum, LibraryCover } from './api.ts';
import { useLibraryPreview } from './libraryImages.ts';
import { ALL_ALBUMS, FROM_CHATS, INBOX, albumTitle, countWords, sortAlbums } from './model.ts';
import type { LibraryState, LibraryStore } from './store.ts';

/** What the album name dialog is for: a new album, or the one being renamed. */
export type Naming = { album: LibraryAlbum | null } | null;

interface Entry {
  id: string;
  title: string;
  count: number;
  covers: LibraryCover[];
  icon?: ReactNode;
  album?: LibraryAlbum;
}

const chatsEntry = (s: LibraryState): Entry => ({ id: FROM_CHATS, title: 'From chats', icon: <IconChat size={15} />, count: s.chats?.count ?? 0, covers: s.chats?.covers ?? [] });
const allEntry = (s: LibraryState): Entry => ({ id: ALL_ALBUMS, title: 'All pictures', icon: <IconGrid size={15} />, count: s.all?.count ?? 0, covers: s.all?.covers ?? [] });
const named = (s: LibraryState): Entry[] => sortAlbums(s.albums.filter((a) => a.builtin === null)).map((a) => ({ id: a.id, title: a.name, count: a.count, covers: a.covers ?? [], album: a }));

/** The open list's name. */
export function listTitle(s: LibraryState): string {
  const { album, query } = s.filter;
  if (query.trim() && album === null) return 'Search';
  if (album === FROM_CHATS) return 'From chats';
  const a = s.albums.find((x) => x.id === album);
  return a ? albumTitle(a) : 'All pictures';
}

export function albumMenu(store: LibraryStore, a: LibraryAlbum, onRename: () => void): MenuItem[] {
  return [
    { id: 'rename', label: 'Rename', icon: <IconRename size={14} />, onSelect: onRename },
    a.scope === 'me'
      ? { id: 'share', label: 'Share with everyone', icon: <IconPeople size={14} />, onSelect: () => void store.updateAlbum(a.id, { scope: 'everyone' }, `${a.name} is shared with everyone`) }
      : { id: 'personal', label: 'Make personal', icon: <IconPeople size={14} />, onSelect: () => void store.updateAlbum(a.id, { scope: 'me' }, `${a.name} is personal`) },
    { id: 'delete', label: 'Delete album', icon: <IconTrash size={14} />, danger: true, separator: true, onSelect: () => void store.updateAlbum(a.id, { delete: true }, `Deleted ${a.name}. Its pictures are still in the Library`) },
  ];
}

export function NameAlbum({ store, album, onClose }: { store: LibraryStore; album: LibraryAlbum | null; onClose: () => void }) {
  const [name, setName] = useState(album?.name ?? '');
  const clean = name.trim();
  const save = () => {
    if (!clean) return;
    onClose();
    if (!album) void store.createAlbum(clean).then((made) => made && store.openList(made.id));
    else if (clean !== album.name) void store.updateAlbum(album.id, { name: clean }, `Renamed the album to ${clean}`);
  };
  return (
    <Dialog
      title={album ? 'Rename album' : 'New album'}
      onClose={onClose}
      padded
      testId="library-album-name"
      footer={
        <>
          <Button variant="secondary" onClick={onClose}>
            Cancel
          </Button>
          <Button variant="primary" disabled={!clean} data-testid="library-album-save" onClick={save}>
            {album ? 'Rename' : 'Make album'}
          </Button>
        </>
      }
    >
      <Field label="Name">{(ids) => <TextInput {...ids} autoFocus value={name} maxLength={80} data-testid="library-album-name-field" onChange={(e) => setName(e.target.value)} onKeyDown={(e) => e.key === 'Enter' && save()} />}</Field>
    </Dialog>
  );
}

function CoverPicture({ cover }: { cover: LibraryCover }) {
  const p = useLibraryPreview(cover.id, cover.preview);
  return p.state === 'ready' ? <img className="lib-face" src={p.url} alt="" draggable={false} /> : <span />;
}

function Cover({ e, onOpen, onMenu }: { e: Entry; onOpen: () => void; onMenu?: (ev: MouseEvent) => void }) {
  return (
    <button type="button" className="lib-cover" data-testid="library-album" data-album-id={e.id} onClick={onOpen} onContextMenu={onMenu}>
      <span className="lib-mosaic" data-pictures={e.covers.length} aria-hidden="true">
        {e.covers.length > 0 ? e.covers.map((c) => <CoverPicture key={c.id} cover={c} />) : <IconImage size={24} />}
      </span>
      <b>
        {e.icon}
        <span>{e.title}</span>
      </b>
      <small>
        {countWords(e.count)}
        {e.album?.scope === 'me' && ' · Personal'}
      </small>
    </button>
  );
}

export function AlbumCovers({ store, s, onNew, onMenu }: { store: LibraryStore; s: LibraryState; onNew: () => void; onMenu: (a: LibraryAlbum, x: number, y: number) => void }) {
  const shown = [...named(s), ...[chatsEntry(s), allEntry(s)].filter((e) => e.count > 0)];
  return (
    <section>
      <GroupHead
        end={
          <Button variant="text" small data-testid="library-album-new" onClick={onNew}>
            <IconPlus size={14} />
            New album
          </Button>
        }
      >
        Albums
      </GroupHead>
      <div className="lib-covers">
        {shown.map((e) => (
          <Cover
            key={e.id}
            e={e}
            onOpen={() => store.openList(e.id)}
            onMenu={(ev) => {
              if (!e.album) return;
              ev.preventDefault();
              onMenu(e.album, ev.clientX, ev.clientY);
            }}
          />
        ))}
      </div>
    </section>
  );
}

/** Beside an open list, in full screen. */
export function AlbumRail({ store, s, onNew, onMenu }: { store: LibraryStore; s: LibraryState; onNew: () => void; onMenu: (a: LibraryAlbum, x: number, y: number) => void }) {
  const inbox = s.albums.find((a) => a.builtin === INBOX);
  const builtin: Entry[] = [allEntry(s), ...(inbox ? [{ id: inbox.id, title: albumTitle(inbox), icon: <IconPhone size={15} />, count: inbox.count, covers: [] }] : []), chatsEntry(s)];
  const row = (e: Entry) => (
    <button
      key={e.id}
      type="button"
      className="lib-rail-row"
      aria-current={s.filter.album === e.id || undefined}
      data-testid="library-rail-album"
      data-album-id={e.id}
      onClick={() => store.openList(e.id)}
      onContextMenu={(ev) => {
        if (!e.album) return;
        ev.preventDefault();
        onMenu(e.album, ev.clientX, ev.clientY);
      }}
    >
      {e.icon ?? <IconImage size={15} />}
      <span className="lib-rail-name">{e.title}</span>
      <span className="lib-rail-count">{e.count}</span>
    </button>
  );
  return (
    <nav className="lib-rail" aria-label="Albums" data-testid="library-rail">
      {builtin.map(row)}
      <h3>Albums</h3>
      {named(s).map(row)}
      <button type="button" className="lib-rail-row" data-testid="library-rail-new" onClick={onNew}>
        <IconPlus size={15} />
        <span className="lib-rail-name">New album</span>
      </button>
    </nav>
  );
}
