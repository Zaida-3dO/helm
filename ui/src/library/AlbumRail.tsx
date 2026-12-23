// The Library's album rail: All, "Sent from mobile" with how long it keeps things, the named albums
// with their counts, and New album. A right-click (or the row's More button) renames an album,
// switches it between shared and personal, or deletes it; its items stay in the Library.

import { useRef, useState, type MouseEvent } from 'react';
import { ContextMenu, TextInput, useLayer } from '../ui/index.ts';
import { IconImage, IconMore, IconPlus } from '../ui/icons.tsx';
import type { LibraryAlbum } from './api.ts';
import { ALL_ALBUMS, albumTitle, inboxRule, sortAlbums } from './model.ts';
import type { LibraryState, LibraryStore } from './store.ts';

function NameField({ initial, label, testId, onDone }: { initial: string; label: string; testId: string; onDone: (name: string | null) => void }) {
  const [name, setName] = useState(initial);
  // Enter, Escape and leaving the field each finish once; a blur after Escape must not save.
  const done = useRef(false);
  const finish = (save: boolean) => {
    if (done.current) return;
    done.current = true;
    onDone(save && name.trim() && name.trim() !== initial ? name.trim() : null);
  };
  useLayer('popover', true, () => finish(false));
  return (
    <TextInput
      autoFocus
      className="lib-rail-input"
      aria-label={label}
      placeholder="Album name"
      value={name}
      maxLength={80}
      data-testid={testId}
      onChange={(e) => setName(e.target.value)}
      onBlur={() => finish(true)}
      onKeyDown={(e) => {
        if (e.key === 'Enter') finish(true);
      }}
    />
  );
}

export function AlbumRail({ store, s }: { store: LibraryStore; s: LibraryState }) {
  const [adding, setAdding] = useState(false);
  const [renaming, setRenaming] = useState<string | null>(null);
  const [menu, setMenu] = useState<{ x: number; y: number; album: LibraryAlbum } | null>(null);
  const albums = sortAlbums(s.albums);
  const inbox = albums.find((a) => a.builtin === 'inbox');
  const named = albums.filter((a) => a.builtin !== 'inbox');
  const rule = inboxRule(s.status?.inboxDays);
  const pick = (album: string) => store.setFilter({ album });
  const openMenu = (album: LibraryAlbum) => (e: MouseEvent) => {
    e.preventDefault();
    const r = (e.currentTarget as HTMLElement).getBoundingClientRect();
    setMenu({ x: e.type === 'contextmenu' ? e.clientX : r.left, y: e.type === 'contextmenu' ? e.clientY : r.bottom + 2, album });
  };

  return (
    <nav className="lib-rail" aria-label="Albums" data-testid="library-rail">
      <button type="button" className="lib-album" data-active={s.filter.album === ALL_ALBUMS} data-testid="library-album-all" onClick={() => pick(ALL_ALBUMS)}>
        <IconImage size={14} />
        <span className="lib-album-name">All</span>
      </button>
      {inbox && (
        <button type="button" className="lib-album lib-album-inbox" data-active={s.filter.album === inbox.id} data-testid="library-album" data-album-id={inbox.id} data-builtin="inbox" onClick={() => pick(inbox.id)}>
          <span className="lib-album-name">{albumTitle(inbox)}</span>
          <span className="lib-album-count">{inbox.count}</span>
          {rule && (
            <span className="lib-album-rule" data-testid="library-inbox-rule">
              {rule}
            </span>
          )}
        </button>
      )}
      <div className="lib-rail-head">Albums</div>
      {named.length === 0 && !adding && <div className="lib-rail-note">Albums you make show here.</div>}
      {named.map((a) =>
        renaming === a.id ? (
          <NameField
            key={a.id}
            initial={a.name}
            label={`Rename ${a.name}`}
            testId="library-album-rename"
            onDone={(name) => {
              setRenaming(null);
              if (name) void store.updateAlbum(a.id, { name }, `Renamed the album to ${name}`);
            }}
          />
        ) : (
          <div key={a.id} className="lib-album-row" data-active={s.filter.album === a.id}>
            <button
              type="button"
              className="lib-album"
              data-active={s.filter.album === a.id}
              data-testid="library-album"
              data-album-id={a.id}
              title={a.scope === 'me' ? `${a.name}\nPersonal: shown to ${a.mine ? 'you' : a.owner.name} by default` : a.name}
              onClick={() => pick(a.id)}
              onContextMenu={openMenu(a)}
            >
              <span className="lib-album-name">{a.name}</span>
              <span className="lib-album-count">{a.count}</span>
            </button>
            <button type="button" className="lib-album-more" aria-label={`More for ${a.name}`} data-testid="library-album-more" onClick={openMenu(a)}>
              <IconMore size={13} />
            </button>
          </div>
        ),
      )}
      {adding ? (
        <NameField
          initial=""
          label="New album name"
          testId="library-album-new-name"
          onDone={(name) => {
            setAdding(false);
            if (name) void store.createAlbum(name).then((album) => album && pick(album.id));
          }}
        />
      ) : (
        <button type="button" className="lib-album lib-album-add" data-testid="library-album-new" onClick={() => setAdding(true)}>
          <IconPlus size={13} />
          <span className="lib-album-name">New album</span>
        </button>
      )}
      {menu && (
        <ContextMenu
          x={menu.x}
          y={menu.y}
          label={menu.album.name}
          testId="library-album-menu"
          onClose={() => setMenu(null)}
          items={[
            { id: 'rename', label: 'Rename', onSelect: () => setRenaming(menu.album.id) },
            menu.album.scope === 'me'
              ? { id: 'share', label: 'Share with everyone', onSelect: () => void store.updateAlbum(menu.album.id, { scope: 'everyone' }, `${menu.album.name} is shared with everyone`) }
              : { id: 'personal', label: 'Make personal', onSelect: () => void store.updateAlbum(menu.album.id, { scope: 'me' }, `${menu.album.name} is personal`) },
            {
              id: 'delete',
              label: 'Delete album',
              danger: true,
              separator: true,
              onSelect: () => void store.updateAlbum(menu.album.id, { delete: true }, `Deleted the album ${menu.album.name}; its items are still in the Library`),
            },
          ]}
        />
      )}
    </nav>
  );
}
