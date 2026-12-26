// One picture or file as a tile. Tapping it enlarges a picture and shows a file's details. Under the
// pointer (or with the keyboard on it) it has its two icons, put it in a chat and More, and in a list
// the tick that chooses it. A mark says whose it is when it is someone else's, and when it is about
// to be removed.

import type { MouseEvent } from 'react';
import { Button } from '../ui/index.ts';
import { IconChat, IconCheck, IconClock, IconMore } from '../ui/icons.tsx';
import type { LibraryItem } from './api.ts';
import { useLibraryPreview } from './libraryImages.ts';
import { expiryMark, fileBadge, isPicture, ownerInitial, tileLine, wantsPreview } from './model.ts';

/** A file's face: its extension large, its name small. Also what a picture falls back to. */
function FileFace({ item }: { item: LibraryItem }) {
  return (
    <span className="lib-file" aria-hidden="true">
      <span className="lib-file-ext">{fileBadge(item.name, item.mime)}</span>
      <span className="lib-file-name">{item.name}</span>
    </span>
  );
}

/** The preview when there is one; the file face while there is none. */
export function ItemFace({ item }: { item: LibraryItem }) {
  return wantsPreview(item) ? <PreviewFace item={item} /> : <FileFace item={item} />;
}

function PreviewFace({ item }: { item: LibraryItem }) {
  const p = useLibraryPreview(item.id, item.preview);
  if (p.state === 'failed') return <FileFace item={item} />;
  return p.state === 'loading' ? null : <img className="lib-face" src={p.url} alt="" draggable={false} />;
}

/** What a tile asks of the view. The element is what a picker or a menu opens beside. */
export interface PictureActs {
  open: (item: LibraryItem) => void;
  toChat: (item: LibraryItem, at: HTMLElement) => void;
  more: (item: LibraryItem, x: number, y: number, at: HTMLElement) => void;
}

export function Picture({
  item,
  now,
  acts,
  chosen,
  onChoose,
  tabbed = true,
  fresh,
  mainRef,
}: {
  item: LibraryItem;
  now: number;
  acts: PictureActs;
  chosen?: boolean;
  /** Given in a list, where several can be chosen; `run` with Shift held. */
  onChoose?: (run: boolean) => void;
  /** Whether Tab stops here: a list has one such tile and the arrow keys move between them. */
  tabbed?: boolean;
  fresh?: boolean;
  mainRef?: (el: HTMLButtonElement | null) => void;
}) {
  const expiry = expiryMark(item.expiresAt, now);
  const line = tileLine(item);
  const tab = tabbed ? 0 : -1;
  const click = (e: MouseEvent) => {
    if (onChoose && (e.ctrlKey || e.metaKey || e.shiftKey)) onChoose(e.shiftKey);
    else acts.open(item);
  };
  return (
    <div
      className="lib-pic"
      data-testid="library-item"
      data-item-id={item.id}
      data-selected={chosen || undefined}
      data-fresh={fresh || undefined}
      onContextMenu={(e) => {
        e.preventDefault();
        acts.more(item, e.clientX, e.clientY, e.currentTarget);
      }}
    >
      <button
        ref={mainRef}
        type="button"
        className="lib-pic-main"
        tabIndex={tab}
        aria-label={isPicture(item.mime) ? `Enlarge ${line}` : `Details of ${line}`}
        title={item.caption.trim() ? `${item.caption}\n${item.name}` : item.name}
        data-picture={isPicture(item.mime) || undefined}
        data-testid="library-item-open"
        onClick={click}
      >
        <ItemFace item={item} />
      </button>
      {!item.mine && (
        <span className="lib-owner" title={`${item.owner.name}'s`} data-testid="library-item-owner">
          {ownerInitial(item.owner.name)}
        </span>
      )}
      {expiry && (
        <span className="lib-expiry" title={expiry.long} data-testid="library-item-expiry">
          <IconClock size={11} />
          {expiry.short}
        </span>
      )}
      {onChoose && (
        <button type="button" className="lib-tick" tabIndex={tab} aria-pressed={chosen ?? false} aria-label={`Choose ${line}`} title={chosen ? 'Chosen' : 'Choose'} data-testid="library-item-choose" onClick={(e) => onChoose(e.shiftKey)}>
          <IconCheck size={13} />
        </button>
      )}
      <span className="lib-pic-acts">
        <Button variant="icon" label="Put in a chat" tabIndex={tab} data-testid="library-item-chat" onClick={(e) => acts.toChat(item, e.currentTarget)}>
          <IconChat size={15} />
        </Button>
        <Button
          variant="icon"
          label="More"
          aria-haspopup="menu"
          tabIndex={tab}
          data-testid="library-item-more"
          onClick={(e) => {
            const r = e.currentTarget.getBoundingClientRect();
            acts.more(item, r.right, r.bottom + 4, e.currentTarget);
          }}
        >
          <IconMore size={15} />
        </Button>
      </span>
    </div>
  );
}
