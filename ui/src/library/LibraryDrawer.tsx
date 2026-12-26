// The details of one item: its picture (tapping it enlarges), the caption edited in place, its
// albums, who it is shown to, where it came from, its size and dates, and what can be done with it.
// Opening and showing a file go through the host, which fetches the original to this computer first
// when it is not here yet.

import { useEffect, useRef, useState } from 'react';
import { Button, Chip, Segmented, TextArea, useLayer } from '../ui/index.ts';
import { IconChat, IconFolderOpen, IconPlus, IconTrash, IconX } from '../ui/icons.tsx';
import type { LibraryItem } from './api.ts';
import { albumTitle, expiryLine, formatBytes, isPicture, sourceText, toMs } from './model.ts';
import { AlbumPicker } from './pickers.tsx';
import { ItemFace } from './Picture.tsx';
import type { LibraryState, LibraryStore } from './store.ts';

const CAPTION_MAX = 300;

function when(v: string | number): string {
  const ms = toMs(v);
  return Number.isNaN(ms) ? String(v) : new Date(ms).toLocaleString([], { dateStyle: 'medium', timeStyle: 'short' });
}

function CaptionField({ store, item }: { store: LibraryStore; item: LibraryItem }) {
  const [draft, setDraft] = useState(item.caption);
  const [editing, setEditing] = useState(false);
  const field = useRef<HTMLTextAreaElement>(null);
  // Another change to the caption (a chat's, another computer's) shows unless it is being edited.
  useEffect(() => {
    if (!editing) setDraft(item.caption);
  }, [item.caption, editing]);
  const dirty = draft.trim() !== item.caption.trim();
  useLayer('popover', editing && dirty, () => {
    setDraft(item.caption);
    field.current?.blur();
  });
  const save = () => {
    setEditing(false);
    if (dirty) void store.update({ ids: [item.id], caption: draft.trim() }, draft.trim() ? 'Caption saved' : 'Caption cleared');
  };
  return (
    <TextArea
      ref={field}
      className="lib-caption-field"
      rows={2}
      maxLength={CAPTION_MAX}
      placeholder="Add a caption"
      aria-label="Caption"
      value={draft}
      data-testid="library-drawer-caption"
      onFocus={() => setEditing(true)}
      onChange={(e) => setDraft(e.target.value)}
      onBlur={save}
      onKeyDown={(e) => {
        if (e.key === 'Enter' && !e.shiftKey) {
          e.preventDefault();
          field.current?.blur();
        }
      }}
    />
  );
}

export function LibraryDrawer({
  store,
  s,
  item,
  now,
  onEnlarge,
  onSendToChat,
}: {
  store: LibraryStore;
  s: LibraryState;
  item: LibraryItem;
  now: number;
  onEnlarge: () => void;
  onSendToChat: (anchor: HTMLElement) => void;
}) {
  const addRef = useRef<HTMLButtonElement>(null);
  const [adding, setAdding] = useState(false);
  const picture = isPicture(item.mime);
  const expires = expiryLine(item.expiresAt, now);
  const dims = item.width && item.height ? ` · ${item.width} × ${item.height} px` : '';
  const owner = item.mine ? 'You' : item.owner.name;
  const open = () => (picture ? onEnlarge() : void store.openFile(item.id));
  useLayer('panel', true, () => store.showDetails(null));
  return (
    <aside className="lib-drawer" aria-label="Item details" data-testid="library-drawer" data-item-id={item.id}>
      <header className="lib-drawer-head">
        <h3 title={item.name}>{item.name}</h3>
        <Button variant="icon" label="Close details" data-testid="library-drawer-close" onClick={() => store.showDetails(null)}>
          <IconX size={15} />
        </Button>
      </header>
      <button type="button" className="lib-drawer-preview" data-testid="library-drawer-preview" aria-label={picture ? 'Enlarge' : `Open ${item.name}`} data-picture={picture || undefined} onClick={open}>
        <ItemFace item={item} />
      </button>
      <CaptionField key={item.id} store={store} item={item} />
      <div className="lib-chips" data-testid="library-drawer-albums">
        {item.albums.map((a) => (
          <Chip key={a.id} testId="library-drawer-album" onRemove={() => void store.update({ ids: [item.id], removeFrom: a.id }, `Removed from ${albumTitle(a)}`)}>
            {albumTitle(a)}
          </Chip>
        ))}
        <Button ref={addRef} variant="text" small data-testid="library-drawer-add-album" onClick={() => setAdding(true)}>
          <IconPlus size={13} />
          {item.albums.length === 0 ? 'Add to an album' : 'Add'}
        </Button>
      </div>
      <dl className="lib-facts">
        <dt>Whose</dt>
        <dd data-testid="library-drawer-owner">{owner}</dd>
        <dt>Shown to</dt>
        <dd>
          <Segmented<'everyone' | 'me'>
            label="Who sees it by default"
            testId="library-drawer-scope"
            value={item.scope}
            onChange={(scope) =>
              void store.update({ ids: [item.id], scope }, scope === 'me' ? `Personal: shown to ${item.mine ? 'you' : item.owner.name} by default` : 'Shared with everyone')
            }
            options={[
              { value: 'everyone', label: 'Everyone' },
              { value: 'me', label: 'Personal' },
            ]}
          />
        </dd>
        <dt>From</dt>
        <dd data-testid="library-drawer-source">{sourceText(item.source)}</dd>
        <dt>Size</dt>
        <dd>
          {formatBytes(item.size)}
          {dims}
        </dd>
        <dt>Type</dt>
        <dd>{item.mime || 'Unknown'}</dd>
        <dt>Added</dt>
        <dd>{when(item.createdAt)}</dd>
        {expires && (
          <>
            <dt>Kept</dt>
            <dd data-testid="library-drawer-expires">{expires}. Put it in an album to keep it.</dd>
          </>
        )}
        <dt>Copy here</dt>
        <dd>{item.local ? 'Yes' : 'When you open it'}</dd>
      </dl>
      <div className="lib-drawer-actions">
        <Button variant="primary" small data-testid="library-drawer-open" onClick={open}>
          {picture ? 'Enlarge' : 'Open'}
        </Button>
        <Button small data-testid="library-drawer-send" onClick={(e) => onSendToChat(e.currentTarget)}>
          <IconChat size={14} />
          Put in a chat
        </Button>
        <Button variant="icon" label="Show in folder" data-testid="library-drawer-reveal" onClick={() => void store.reveal(item.id)}>
          <IconFolderOpen size={15} />
        </Button>
        <Button variant="icon" label="Delete" className="ui-btn-icon-danger" data-testid="library-drawer-delete" onClick={() => void store.remove([item.id])}>
          <IconTrash size={15} />
        </Button>
      </div>
      {adding && (
        <AlbumPicker
          anchor={addRef}
          albums={s.albums}
          exclude={new Set(item.albums.map((a) => a.id))}
          heading="Add to album"
          onClose={() => setAdding(false)}
          onPick={(pick) =>
            void (async () => {
              const album = 'album' in pick ? pick.album : await store.createAlbum(pick.name);
              if (album) await store.update({ ids: [item.id], copyTo: album.id }, `Added to ${albumTitle(album)}`);
            })()
          }
        />
      )}
    </aside>
  );
}
