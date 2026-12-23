// The Library's two pickers, both the kit's picker popover: an album (for Move to, Copy to and the
// drawer's Add to album, with a "New album" row for a name nobody has used) and a chat (for Send to
// chat, newest activity first).

import { useMemo, useSyncExternalStore, type RefObject } from 'react';
import { useShell } from '../shell/context.ts';
import { PickerPopover, type PickerOption } from '../ui/index.ts';
import type { LibraryAlbum } from './api.ts';
import { albumTitle, sortAlbums } from './model.ts';

const NEW_ALBUM = '\u0000new';

/** What was picked: an album that exists, or the name for a new one. */
export type AlbumPick = { album: LibraryAlbum } | { name: string };

export function AlbumPicker({
  anchor,
  albums,
  exclude,
  heading,
  onPick,
  onClose,
}: {
  anchor: RefObject<HTMLElement | null>;
  albums: readonly LibraryAlbum[];
  /** Albums not offered (the item is in them already, or it is the album being moved out of). */
  exclude?: ReadonlySet<string>;
  heading: string;
  onPick: (pick: AlbumPick) => void;
  onClose: () => void;
}) {
  const shown = useMemo(() => sortAlbums(albums).filter((a) => !exclude?.has(a.id)), [albums, exclude]);
  const options: PickerOption<string>[] = shown.map((a) => ({
    value: a.id,
    title: albumTitle(a),
    text: albumTitle(a),
    subtitle: `${a.count} item${a.count === 1 ? '' : 's'}${a.scope === 'me' ? ' · personal' : ''}`,
  }));
  return (
    <PickerPopover<string>
      anchor={anchor}
      value={null}
      options={options}
      label={heading}
      heading={heading}
      searchable
      searchPlaceholder="Find or name an album"
      testId="library-album-picker"
      onClose={onClose}
      extraOption={(q) => {
        const name = q.trim();
        if (!name || albums.some((a) => albumTitle(a).toLowerCase() === name.toLowerCase())) return null;
        return { value: NEW_ALBUM, title: `New album “${name}”`, text: name };
      }}
      onPick={(v, q) => {
        if (v === NEW_ALBUM) onPick({ name: q.trim() });
        else {
          const album = albums.find((a) => a.id === v);
          if (album) onPick({ album });
        }
        onClose();
      }}
    />
  );
}

export function ChatPicker({ anchor, onPick, onClose }: { anchor: RefObject<HTMLElement | null>; onPick: (chatId: string) => void; onClose: () => void }) {
  const shell = useShell();
  const chats = useSyncExternalStore(shell.store.subscribe, () => shell.store.chatList());
  const options = useMemo<PickerOption<string>[]>(
    () =>
      chats
        .filter((c) => !c.archived)
        .sort((a, b) => b.lastActivityAt - a.lastActivityAt)
        .map((c) => ({ value: c.id, title: c.title || 'Untitled chat', text: c.title || 'Untitled chat' })),
    [chats],
  );
  return (
    <PickerPopover<string>
      anchor={anchor}
      value={null}
      options={options}
      label="Send to chat"
      heading="Send to chat"
      searchable
      searchPlaceholder="Find a chat"
      testId="library-chat-picker"
      onClose={onClose}
      onPick={(v) => {
        onPick(v);
        onClose();
      }}
    />
  );
}
