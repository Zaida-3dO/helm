// The Library: the household's pictures and files. It opens as a gallery (the newest from the phone,
// then the albums as covers); a list opens one level down as a grid of pictures.

import { useEffect, useMemo, useState, useSyncExternalStore } from 'react';
import { Place, usePlaceOpen } from '../panel/Place.tsx';
import { useShell } from '../shell/context.ts';
import { Button, MoreButton, Picker, TextInput, useLayer } from '../ui/index.ts';
import { IconImage, IconSearch, IconUpload } from '../ui/icons.tsx';
import { NameAlbum, albumMenu, listTitle, type Naming } from './albums.tsx';
import { LibraryView } from './LibraryView.tsx';
import { blockedText, personChoices, showsGrid, type PersonFilter } from './model.ts';
import { libraryStoreFor, type LibraryStore } from './store.ts';
import './library.css';

/** The search waits this long after the last key before asking. */
const SEARCH_DELAY_MS = 200;

export function LibraryPlace() {
  return usePlaceOpen('library') ? <OpenLibrary /> : null;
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
      <IconSearch size={15} />
      <TextInput type="search" placeholder="Search pictures and albums" aria-label="Search the Library" value={text} onChange={(e) => setText(e.target.value)} data-testid="library-search" />
    </label>
  );
}

function OpenLibrary() {
  const store = libraryStoreFor(useShell().api);
  const s = useSyncExternalStore(store.subscribe, store.snapshot);
  const [naming, setNaming] = useState<Naming>(null);
  const people = useMemo(() => personChoices(s.people, s.items), [s.people, s.items]);
  const blocked = blockedText(s.status, s.available) !== null;
  const album = s.albums.find((a) => a.id === s.filter.album && a.builtin === null);
  return (
    <Place
      id="library"
      icon={<IconImage size={15} />}
      inside={showsGrid(s.filter) && !blocked ? { title: listTitle(s), onBack: () => store.openOverview() } : undefined}
      actions={
        !blocked && (
          <>
            <Button small busy={s.adding !== null} data-testid="library-add" onClick={() => void store.pickAndAdd()}>
              {s.adding ? (
                `${s.adding.done} of ${s.adding.of}`
              ) : (
                <>
                  <IconUpload size={14} />
                  Add
                </>
              )}
            </Button>
            {showsGrid(s.filter) && (
              <MoreButton
                testId="library-more-menu"
                items={() => [
                  { id: 'large', label: 'Large pictures', checked: s.size === 'large', onSelect: () => store.setSize(s.size === 'large' ? 'small' : 'large') },
                  ...(album ? albumMenu(store, album, () => setNaming({ album })).map((m, i) => (i === 0 ? { ...m, separator: true } : m)) : []),
                ]}
              />
            )}
          </>
        )
      }
      tools={
        !blocked && (
          <>
            <SearchBox store={store} query={s.filter.query} />
            {people.length > 2 && (
              <Picker<PersonFilter>
                label="Whose pictures"
                value={s.filter.person}
                options={people.map((p) => ({ value: p.value, title: p.label }))}
                onChange={(person) => store.setFilter({ person })}
                testId="library-person"
              />
            )}
          </>
        )
      }
      bare
    >
      <LibraryView store={store} s={s} onName={(album) => setNaming({ album })} />
      {naming && <NameAlbum store={store} album={naming.album} onClose={() => setNaming(null)} />}
    </Place>
  );
}
