// A gallery of pictures the agent showed (app_show_images): one large picture with its caption,
// swipe (drag or touchpad), arrow keys, dots and a strip of thumbnails. A click opens the picture
// full size. The host keeps its own copy of the bytes, so the card outlives the files it came from.
//
// A picture chat's round is drawn differently: a grid of tiles, one per picture the message asked
// for. A tile shows its picture as soon as it lands, a rough live preview while it is being made
// (when the image server sends frames) and a spinner before that, so the round fills in as it goes.
// Each finished tile offers "Edit this" and "More like this".

import { useEffect, useMemo, useRef, useState, type KeyboardEvent, type MouseEvent } from 'react';
import type { PictureRound } from '../api/generated/index.ts';
import { cardOps, pictureOps, type ShownGallery } from '../api/ops.ts';
import { pickReference, usePictureState, words } from '../composer/pictureState.ts';
import { composerApi } from '../composer/slots.ts';
import { useShell } from '../shell/context.ts';
import { IconChevronLeft, IconChevronRight } from '../ui/icons.tsx';
import { toast } from '../ui/index.ts';
import { WheelMark } from '../ui/status/WheelMark.tsx';
import { roundColumns, roundKey, roundProgress, roundTiles, type RoundTile } from './cards.ts';
import { useImageFileMenu, type ImageFile } from './ImageFileMenu.tsx';
import { loadLocalImage } from '../markdown/localImages.ts';
import { stepImage } from './messageImages.ts';
import { ShownViewer } from './ShownViewer.tsx';
import { useShownImage } from './shownImages.ts';
import { useSwipe } from './swipe.ts';
import './cards.css';

type Fetched = { state: 'loading' } | { state: 'ready'; gallery: ShownGallery } | { state: 'failed' };

/** The gallery the host stored. `key` changes when there is more to read (a round's picture landed): the old answer stays until the new one arrives. */
function useGallery(chatId: string, galleryId: string, key: string): Fetched {
  const { api } = useShell();
  const [fetched, setFetched] = useState<Fetched>({ state: 'loading' });
  const forId = useRef(`${chatId}/${galleryId}`);
  useEffect(() => {
    let live = true;
    const id = `${chatId}/${galleryId}`;
    if (forId.current !== id) {
      forId.current = id;
      setFetched({ state: 'loading' });
    }
    cardOps(api)
      .gallery(chatId, galleryId)
      .then((gallery) => live && setFetched({ state: 'ready', gallery }))
      .catch(() => live && setFetched((was) => (was.state === 'ready' ? was : { state: 'failed' })));
    return () => {
      live = false;
    };
  }, [api, chatId, galleryId, key]);
  return fetched;
}

/** One picture as a small thumbnail, a button when it has a click to give. */
export function ShownThumb({ chatId, galleryId, index, label, className, onClick, onContextMenu }: { chatId: string; galleryId: string; index: number; label: string; className: string; onClick?: () => void; onContextMenu?: (e: MouseEvent) => void }) {
  const loaded = useShownImage(chatId, galleryId, index, true);
  const inner =
    loaded.state === 'ready' ? <img src={loaded.url} alt="" draggable={false} /> : <span className="gc-thumb-wait">{loaded.state === 'failed' ? '!' : ''}</span>;
  if (!onClick) return <span className={className}>{inner}</span>;
  return (
    <button type="button" className={className} aria-label={label} title={label} onClick={onClick} onContextMenu={onContextMenu}>
      {inner}
    </button>
  );
}

export function GalleryCard({ chatId, galleryId, remote = false, round }: { chatId: string; galleryId: string; remote?: boolean; round?: PictureRound }) {
  const fetched = useGallery(chatId, galleryId, roundKey(round));
  const waiting = <div className="gallery-card gallery-card-wait" data-testid="gallery-card" data-state="loading" aria-busy="true" />;
  const unavailable = (
    <div className="gallery-card gallery-card-failed muted" data-testid="gallery-card" data-state="failed">
      These pictures are no longer available.
    </div>
  );
  if (round) {
    if (fetched.state === 'loading') return waiting;
    // A round still making its first picture has nothing stored yet: that is not a lost gallery.
    if (fetched.state === 'failed' && round.state !== 'making') return unavailable;
    const gallery: ShownGallery = fetched.state === 'ready' ? fetched.gallery : { galleryId, title: null, createdAt: 0, images: [] };
    return <RoundGallery chatId={chatId} gallery={gallery} round={round} remote={remote} />;
  }
  if (fetched.state === 'loading') return waiting;
  if (fetched.state === 'failed') return unavailable;
  // The host knows pictures are planned but none is stored yet.
  if (fetched.gallery.images.length === 0) return (fetched.gallery.count ?? 0) > 0 ? waiting : unavailable;
  return <Gallery chatId={chatId} gallery={fetched.gallery} remote={remote} />;
}

/** The latest rough frame of each picture being made, by its place in the gallery. */
function usePreviews(chatId: string, galleryId: string, on: boolean): Map<number, string> {
  const { bus } = useShell();
  const [frames, setFrames] = useState<Map<number, string>>(new Map());
  useEffect(() => {
    if (!on) {
      // The round is over: the pictures themselves replace the rough frames.
      setFrames((was) => (was.size ? new Map() : was));
      return;
    }
    return bus.on('picturePreview', (e) => {
      if (e.chatId !== chatId || e.galleryId !== galleryId || typeof e.index !== 'number' || typeof e.data !== 'string') return;
      const index = e.index;
      const url = `data:${typeof e.mime === 'string' ? e.mime : 'image/jpeg'};base64,${e.data}`;
      setFrames((was) => new Map(was).set(index, url));
    });
  }, [bus, chatId, galleryId, on]);
  return frames;
}

function RoundGallery({ chatId, gallery, round, remote }: { chatId: string; gallery: ShownGallery; round: PictureRound; remote: boolean }) {
  const { api } = useShell();
  const making = round.state === 'making';
  const tiles = useMemo(() => roundTiles(round, gallery), [round, gallery]);
  const previews = usePreviews(chatId, gallery.galleryId, making);
  const [viewing, setViewing] = useState<number | null>(null);
  const fileMenu = useImageFileMenu();
  // Another PC's chat is not held by this PC's host: there is no pick to ask it about.
  const reference = usePictureState(chatId, !remote)?.reference;
  // The viewer steps through the stored pictures from the first on; a gap ends it.
  const viewable = useMemo(() => {
    const byIndex = new Map(gallery.images.map((im) => [im.index, im]));
    const list: ShownGallery['images'] = [];
    for (let i = byIndex.get(0) ? 0 : -1; i >= 0 && byIndex.has(i); i++) list.push(byIndex.get(i)!);
    return list;
  }, [gallery.images]);
  const pictures = useMemo(() => viewable.map((im, i) => ({ name: round.prompt.trim() || im.name || `Picture ${i + 1}`, width: im.width, height: im.height, hasFile: im.hasFile })), [viewable, round.prompt]);
  const { ready, live, short } = roundProgress(round, tiles);
  if (!making && ready === 0) {
    return (
      <div className="gallery-card gallery-card-failed muted" data-testid="gallery-card" data-state="empty">
        No pictures were made.
      </div>
    );
  }
  const fileOf = (i: number): ImageFile => ({ target: { chatId, galleryId: gallery.galleryId, index: i }, hasFile: gallery.images.find((im) => im.index === i)?.hasFile, copyOnly: remote });
  // Pressing the picture that is already picked lets it go.
  const editThis = async (index: number, picked: boolean) => {
    if (picked) await pickReference(api, chatId, gallery.galleryId, null);
    else if (await pickReference(api, chatId, gallery.galleryId, index)) composerApi(chatId).focus();
  };
  const moreLikeThis = (index: number) => {
    pictureOps(api)
      .variations(chatId, gallery.galleryId, index)
      .catch((e: unknown) => toast.show({ kind: 'error', text: words(e) }));
  };
  const ratio = round.size && round.size.width > 0 && round.size.height > 0 ? `${round.size.width} / ${round.size.height}` : '1 / 1';
  return (
    <div className="gallery-card picture-round" data-testid="gallery-card" data-state={making ? 'making' : 'ready'} data-gallery={gallery.galleryId} data-count={tiles.length} data-ready={ready}>
      {round.start && <RoundStart chatId={chatId} start={round.start} remote={remote} />}
      <span className="visually-hidden" role="status" aria-live="polite" data-testid="picture-round-status">
        {live}
      </span>
      <div className="pr-grid" data-testid="picture-round" style={{ gridTemplateColumns: `repeat(${roundColumns(tiles.length)}, minmax(0, 1fr))` }}>
        {tiles.map((t) => (
          <RoundTileView
            key={t.index}
            chatId={chatId}
            galleryId={gallery.galleryId}
            tile={t}
            alt={round.prompt.trim() || t.image?.name || `Picture ${t.index + 1}`}
            ratio={ratio}
            preview={previews.get(t.index)}
            canOpen={t.index < viewable.length}
            picked={reference?.galleryId === gallery.galleryId && reference.index === t.index}
            onOpen={() => setViewing(t.index)}
            onContextMenu={t.state === 'ready' ? fileMenu.open(fileOf(t.index)) : undefined}
            onEdit={remote ? undefined : () => void editThis(t.index, reference?.galleryId === gallery.galleryId && reference.index === t.index)}
            onMore={remote ? undefined : () => moreLikeThis(t.index)}
          />
        ))}
      </div>
      {short && (
        <div className="pr-note muted" data-testid="picture-round-note">
          {short}
        </div>
      )}
      {viewing !== null && viewing < viewable.length && <ShownViewer chatId={chatId} galleryId={gallery.galleryId} pictures={pictures} index={viewing} onIndex={setViewing} onClose={() => setViewing(null)} remote={remote} />}
      {fileMenu.menu}
    </div>
  );
}

/** The picture a round was made from, so a chain of edits can be followed up the chat. */
function RoundStart({ chatId, start, remote }: { chatId: string; start: NonNullable<PictureRound['start']>; remote: boolean }) {
  const own = start.galleryId !== undefined && start.index !== undefined;
  return (
    <div className="pr-start" data-testid="picture-start">
      {own ? (
        <ShownThumb chatId={chatId} galleryId={start.galleryId!} index={start.index!} label="The picture this round started from" className="pr-start-thumb" />
      ) : (
        !remote && <StartFile file={start.file} />
      )}
      <span>Made from this picture</span>
    </div>
  );
}

/** An attached picture the round started from: read from its file on this PC. */
function StartFile({ file }: { file: string }) {
  const [url, setUrl] = useState<string | null>(null);
  useEffect(() => {
    let live = true;
    loadLocalImage(file)
      .then((u) => live && setUrl(u))
      .catch(() => undefined);
    return () => {
      live = false;
    };
  }, [file]);
  return <span className="pr-start-thumb">{url ? <img src={url} alt="" draggable={false} /> : <span className="gc-thumb-wait" />}</span>;
}

interface RoundTileProps {
  chatId: string;
  galleryId: string;
  tile: RoundTile;
  alt: string;
  ratio: string;
  preview?: string;
  canOpen: boolean;
  picked: boolean;
  onOpen: () => void;
  onContextMenu?: (e: MouseEvent) => void;
  onEdit?: () => void;
  onMore?: () => void;
}

function RoundTileView({ chatId, galleryId, tile, alt, ratio, preview, canOpen, picked, onOpen, onContextMenu, onEdit, onMore }: RoundTileProps) {
  const ready = tile.state === 'ready';
  return (
    <div className={`pr-tile pr-${tile.state}`} style={{ aspectRatio: ratio }} data-testid="picture-tile" data-state={tile.state} data-index={tile.index} data-picked={picked ? 'yes' : undefined} title={ready ? tile.tip : undefined}>
      {ready && <ReadyPicture chatId={chatId} galleryId={galleryId} index={tile.index} alt={alt} canOpen={canOpen} onOpen={onOpen} onContextMenu={onContextMenu} />}
      {tile.state === 'waiting' && (
        <span className="pr-wait" data-testid="picture-placeholder" data-preview={preview ? 'yes' : 'no'} aria-hidden="true">
          {preview && <img className="pr-image pr-preview" src={preview} alt="" draggable={false} data-testid="picture-preview" />}
          <WheelMark size={28} state="working" simple className="pr-wheel" />
        </span>
      )}
      {tile.state === 'missing' && <span className="pr-wait pr-gone" data-testid="picture-missing" aria-hidden="true" />}
      {picked && (
        <span className="pr-tag" data-testid="picture-tag">
          Editing
        </span>
      )}
      {ready && (onEdit || onMore) && (
        <span className="pr-actions">
          {onEdit && (
            <button type="button" className="pr-action" data-testid="picture-edit" aria-pressed={picked} title={picked ? 'The next picture starts from this one: press to start from scratch instead' : 'Make the next picture from this one'} onClick={onEdit}>
              {picked ? 'Editing' : 'Edit this'}
            </button>
          )}
          {onMore && (
            <button type="button" className="pr-action" data-testid="picture-more" title="Make more pictures like this one" onClick={onMore}>
              More like this
            </button>
          )}
        </span>
      )}
    </div>
  );
}

/** A finished picture: the thumbnail stands in while the full one loads. */
function ReadyPicture({ chatId, galleryId, index, alt, canOpen, onOpen, onContextMenu }: { chatId: string; galleryId: string; index: number; alt: string; canOpen: boolean; onOpen: () => void; onContextMenu?: (e: MouseEvent) => void }) {
  const full = useShownImage(chatId, galleryId, index, false);
  const thumb = useShownImage(chatId, galleryId, index, true);
  const src = full.state === 'ready' ? full.url : thumb.state === 'ready' ? thumb.url : null;
  if (!src) {
    const failed = full.state === 'failed' && thumb.state === 'failed';
    return (
      <span className="pr-wait muted" data-state={failed ? 'failed' : 'loading'}>
        {failed ? 'This picture could not be loaded.' : 'Loading…'}
      </span>
    );
  }
  return (
    <button type="button" className="pr-open" aria-label={`Open ${alt} full size`} data-testid="picture-tile-open" disabled={!canOpen} onClick={onOpen} onContextMenu={onContextMenu}>
      <img className={`pr-image${full.state === 'ready' ? '' : ' pr-image-pending'}`} src={src} alt={alt} draggable={false} />
    </button>
  );
}

function Gallery({ chatId, gallery, remote }: { chatId: string; gallery: ShownGallery; remote: boolean }) {
  const { images } = gallery;
  const count = images.length;
  const [index, setIndex] = useState(0);
  const [viewing, setViewing] = useState(false);
  const at = Math.min(index, count - 1);
  const current = images[at]!;
  const go = (i: number) => setIndex(Math.min(Math.max(0, i), count - 1));
  const step = (delta: 1 | -1) => setIndex(stepImage(at, count, delta));
  const swipe = useSwipe(step, count > 1);
  const full = useShownImage(chatId, gallery.galleryId, at, false);
  const thumb = useShownImage(chatId, gallery.galleryId, at, true);
  const src = full.state === 'ready' ? full.url : thumb.state === 'ready' ? thumb.url : null;
  const pictures = useMemo(() => images.map((im, i) => ({ name: im.caption || im.name || `Picture ${i + 1}`, width: im.width, height: im.height, hasFile: im.hasFile })), [images]);
  const fileMenu = useImageFileMenu();
  const fileOf = (i: number): ImageFile => ({ target: { chatId, galleryId: gallery.galleryId, index: i }, hasFile: images[i]?.hasFile, copyOnly: remote });
  const onKeyDown = (e: KeyboardEvent<HTMLElement>) => {
    if (count < 2 || e.altKey || e.ctrlKey || e.metaKey || e.shiftKey) return;
    if (e.key === 'ArrowLeft') step(-1);
    else if (e.key === 'ArrowRight') step(1);
    else if (e.key === 'Home') go(0);
    else if (e.key === 'End') go(count - 1);
    else return;
    e.preventDefault();
  };
  const title = gallery.title?.trim() || (count === 1 ? 'Picture' : 'Pictures');
  return (
    <div className="gallery-card" data-testid="gallery-card" data-state="ready" data-gallery={gallery.galleryId} data-count={count} data-index={at}>
      <div className="gc-head">
        <span className="gc-title">{title}</span>
        {count > 1 && (
          <span className="gc-count muted" data-testid="gallery-count">
            {at + 1} of {count}
          </span>
        )}
      </div>
      <div className="gc-stage" role="group" aria-roledescription="carousel" aria-label={title} tabIndex={0} onKeyDown={onKeyDown} {...swipe}>
        {src ? (
          <button type="button" className="gc-open" title="Open full size" aria-label={`Open ${pictures[at]!.name} full size`} data-testid="gallery-open" onClick={() => setViewing(true)} onContextMenu={fileMenu.open(fileOf(at))}>
            <img className={`gc-image${full.state === 'ready' ? '' : ' gc-image-pending'}`} src={src} alt={current.caption || current.name} draggable={false} data-testid="gallery-image" />
          </button>
        ) : (
          <span className="gc-missing muted" data-testid="gallery-image" data-state={full.state === 'failed' ? 'failed' : 'loading'}>
            {full.state === 'failed' ? 'This picture could not be loaded.' : 'Loading…'}
          </span>
        )}
        {count > 1 && (
          <>
            <button type="button" className="gc-nav gc-prev" aria-label="Previous picture" title="Previous picture (←)" data-testid="gallery-prev" onClick={() => step(-1)}>
              <IconChevronLeft size={18} />
            </button>
            <button type="button" className="gc-nav gc-next" aria-label="Next picture" title="Next picture (→)" data-testid="gallery-next" onClick={() => step(1)}>
              <IconChevronRight size={18} />
            </button>
          </>
        )}
      </div>
      {current.caption && (
        <div className="gc-caption" data-testid="gallery-caption">
          {current.caption}
        </div>
      )}
      {count > 1 && (
        <div className="gc-dots" role="tablist" aria-label="Pictures">
          {images.map((im, i) => (
            <button key={im.index} type="button" role="tab" aria-selected={i === at} aria-label={`Picture ${i + 1}`} className={`gc-dot${i === at ? ' on' : ''}`} data-testid="gallery-dot" onClick={() => go(i)} />
          ))}
        </div>
      )}
      {count > 1 && (
        <div className="gc-strip" data-testid="gallery-strip">
          {images.map((im, i) => (
            <ShownThumb key={im.index} chatId={chatId} galleryId={gallery.galleryId} index={i} label={`Show picture ${i + 1}`} className={`gc-thumb${i === at ? ' on' : ''}`} onClick={() => go(i)} onContextMenu={fileMenu.open(fileOf(i))} />
          ))}
        </div>
      )}
      {viewing && <ShownViewer chatId={chatId} galleryId={gallery.galleryId} pictures={pictures} index={at} onIndex={setIndex} onClose={() => setViewing(false)} remote={remote} />}
      {fileMenu.menu}
    </div>
  );
}
