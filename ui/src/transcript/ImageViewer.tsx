// The image viewer: one picture fitted to the window at its own aspect ratio, with its name, size
// and pixel dimensions, and Previous / Next (or the arrow keys) when there are several. The images
// attached in the composer, the images in sent messages and the pictures an agent showed open in
// this same viewer. A sideways drag or touchpad swipe steps too, and so do the arrow keys wherever
// focus is in the window (unless the user is typing). Escape, the close button or a click anywhere
// but the picture closes it. On the picture itself a click zooms to the cursor, moving the pointer
// pans the magnified view (the whole picture is reachable with the pointer kept inside a margin
// of the frame), clicking again returns to fit and the wheel scales; the maths for that lives in
// imageZoom.ts. A right-click on the picture offers its file (ImageFileMenu).

import { useEffect, useRef, useState } from 'react';
import { Dialog } from '../ui/index.ts';
import { IconChevronLeft, IconChevronRight } from '../ui/icons.tsx';
import { fitImage, imageFacts, isTypingTarget, stepForKey, stepImage, viewerFrame } from './messageImages.ts';
import { MIN_ZOOM, clickZoom, fracIn, panAxis, wheelScale, zoomAxis, type Anchor, type Axis } from './imageZoom.ts';
import { useImageFileMenu, type ImageFile } from './ImageFileMenu.tsx';
import { useSwipe } from './swipe.ts';
import './messageImages.css';

/**
 * A magnified picture: its scale, the shift of each axis away from the centred fit position, and
 * the anchor of each axis: where the pointer was and what the shift was when the scale last
 * changed, so panning starts from exactly that view.
 */
interface ZoomState {
  scale: number;
  tx: number;
  ty: number;
  ax: Anchor;
  ay: Anchor;
}

/** After a scale change the picture eases for this long; the pointer does not pan until it has settled. */
const SETTLE_MS = 140;

export interface ViewerImage {
  key: string;
  name: string;
  /** Bytes, when known. */
  size?: number;
  /** Pixels, when known before the picture loads (0 when not). */
  width?: number;
  height?: number;
  /** Where the picture's file is, for the right-click menu; none when the picture has no such thing. */
  file?: ImageFile;
}

export interface ImageViewerProps {
  images: ViewerImage[];
  index: number;
  onIndex: (index: number) => void;
  onClose: () => void;
  /** The picture for `images[index]`, or null when there is nothing to show yet. */
  src: string | null;
  /** `loading` while a stand-in (a thumbnail) shows; `failed` when the picture cannot be had. */
  state?: 'loading' | 'ready' | 'failed';
  testId?: string;
  imageTestId?: string;
}


function useWindowSize(): { width: number; height: number } {
  const [size, setSize] = useState(() => ({ width: innerWidth, height: innerHeight }));
  useEffect(() => {
    const on = () => setSize({ width: innerWidth, height: innerHeight });
    window.addEventListener('resize', on);
    return () => window.removeEventListener('resize', on);
  }, []);
  return size;
}

/** The view at scale `to` with the point under the pointer `p` kept in place, and the anchors that pin panning to it. */
function anchored(to: number, p: { x: number; y: number }, from: number, tx: number, ty: number, axes: { x: Axis; y: Axis }): ZoomState {
  const ax = { frac: fracIn(p.x, axes.x.frame), shift: zoomAxis(p.x, from, to, tx, axes.x) };
  const ay = { frac: fracIn(p.y, axes.y.frame), shift: zoomAxis(p.y, from, to, ty, axes.y) };
  return { scale: to, ax, ay, tx: panAxis(ax.frac, to, axes.x, ax), ty: panAxis(ay.frac, to, axes.y, ay) };
}

export function ImageViewer({ images, index, onIndex, onClose, src, state = 'ready', testId = 'image-viewer', imageTestId = 'image-viewer-image' }: ImageViewerProps) {
  const image = images[index] ?? images[0];
  const count = images.length;
  const win = useWindowSize();
  // The loaded picture's own size: it wins over the size given up front, which only holds the
  // layout steady until the picture arrives.
  const [natural, setNatural] = useState<{ key: string; width: number; height: number } | null>(null);
  // Zoom state for the picture now showing (null = fit), and whether the pointer has panned since
  // the last scale change — the transition is held off while panning so the view follows the mouse.
  const [zoom, setZoom] = useState<ZoomState | null>(null);
  const [panning, setPanning] = useState(false);
  const stageRef = useRef<HTMLDivElement | null>(null);
  const settleUntil = useRef(0);
  const fileMenu = useImageFileMenu();
  const step = (delta: 1 | -1) => {
    // Stepping to another picture, by button, key or swipe, always starts back at fit.
    setZoom(null);
    setPanning(false);
    onIndex(stepImage(index, count, delta));
  };
  // Dragging steps only while the picture is at fit: once magnified, moving pans instead.
  const swipe = useSwipe(step, count > 1 && !zoom);
  // The arrow keys step wherever focus is (a click on the picture leaves it on the page, not in the
  // dialog), but never while the user types and never while a menu is open. Listening before the
  // page's own handlers keeps whatever opened the viewer from stepping its own pictures too.
  const stepRef = useRef(step);
  stepRef.current = step;
  useEffect(() => {
    if (count < 2) return;
    const on = (e: globalThis.KeyboardEvent) => {
      const t = e.target as Element | null;
      if (e.defaultPrevented || t?.closest?.('[role="menu"]')) return;
      const delta = stepForKey(e, isTypingTarget(t as { tagName?: string; isContentEditable?: boolean; type?: string } | null));
      if (delta === 0) return;
      e.preventDefault();
      e.stopPropagation();
      stepRef.current(delta);
    };
    window.addEventListener('keydown', on, true);
    return () => window.removeEventListener('keydown', on, true);
  }, [count]);
  if (!image) return null;
  const known = image.width && image.height ? { width: image.width, height: image.height } : null;
  const loaded = natural?.key === image.key ? natural : null;
  const dims = loaded ?? known;
  // One fixed box for the whole viewing: the same picture frame for every image, so stepping
  // between different aspect ratios never resizes the window; the picture fits inside it.
  const frame = viewerFrame(win);
  const box = dims ? fitImage(dims.width, dims.height, frame.width, frame.height) : null;
  const facts = imageFacts({ size: image.size, width: dims?.width, height: dims?.height });
  // The two axes the zoom maths runs on; absent until the picture's size is known — until then
  // there is no fitted box to magnify.
  const axes: { x: Axis; y: Axis } | null = box ? { x: { fit: box.width, frame: frame.width }, y: { fit: box.height, frame: frame.height } } : null;
  const framePoint = (e: { clientX: number; clientY: number }) => {
    const r = stageRef.current?.getBoundingClientRect();
    return r ? { x: e.clientX - r.left, y: e.clientY - r.top } : null;
  };
  const name = image.name.trim() === '' ? 'Image' : image.name;
  return (
    <>
    <Dialog
      title={name}
      className="image-viewer"
      testId={testId}
      onClose={onClose}
      headerActions={
        count > 1 && (
          <>
            <span className="image-viewer-count" data-testid="image-viewer-count">
              {index + 1} of {count}
            </span>
            <button type="button" className="ui-btn ui-btn-icon" aria-label="Previous image" title="Previous image (←)" data-testid="image-viewer-prev" onClick={() => step(-1)}>
              <IconChevronLeft size={17} />
            </button>
            <button type="button" className="ui-btn ui-btn-icon" aria-label="Next image" title="Next image (→)" data-testid="image-viewer-next" onClick={() => step(1)}>
              <IconChevronRight size={17} />
            </button>
          </>
        )
      }
    >
      <div
        className="image-viewer-body"
        onMouseDown={(e) => {
          // A press anywhere but the picture itself closes, like a press on the backdrop.
          if (!(e.target instanceof HTMLImageElement)) onClose();
        }}
      >
        <div
          ref={stageRef}
          className="image-viewer-stage"
          style={{ width: frame.width, height: frame.height }}
          onPointerMove={(e) => {
            // While magnified, moving the pointer pans proportionally: reaching a margin line of
            // the frame brings that edge of the picture into view, no drag needed.
            if (!zoom || !axes || performance.now() < settleUntil.current) return;
            const p = framePoint(e);
            if (!p) return;
            setZoom({
              ...zoom,
              tx: panAxis(fracIn(p.x, axes.x.frame), zoom.scale, axes.x, zoom.ax),
              ty: panAxis(fracIn(p.y, axes.y.frame), zoom.scale, axes.y, zoom.ay),
            });
            if (!panning) setPanning(true);
          }}
          onContextMenu={fileMenu.open(image.file)}
          {...swipe}
        >
          {src && state !== 'failed' ? (
            <img
              key={image.key}
              className={`image-viewer-img${box ? '' : ' image-viewer-unsized'}${state === 'loading' ? ' image-viewer-pending' : ''}${axes && !zoom ? ' image-viewer-zoomable' : ''}${zoom ? ' image-viewer-zoomed' : ''}${zoom && !panning ? ' image-viewer-anim' : ''}`}
              src={src}
              alt={name}
              style={box ? { width: box.width, height: box.height, transform: zoom ? `translate(${zoom.tx}px, ${zoom.ty}px) scale(${zoom.scale})` : undefined } : undefined}
              draggable={false}
              data-testid={imageTestId}
              data-state={state}
              data-zoom={zoom ? 'zoomed' : 'fit'}
              onClick={(e) => {
                // A click on the picture toggles between fit and magnified at the cursor; it must
                // not close the viewer (a press elsewhere does that).
                if (!axes || !dims) return;
                const p = framePoint(e);
                if (!p) return;
                if (zoom) setZoom(null);
                else {
                  const s = clickZoom(dims.width, axes.x.fit);
                  setZoom(anchored(s, p, MIN_ZOOM, 0, 0, axes));
                }
                settleUntil.current = performance.now() + SETTLE_MS;
                setPanning(false);
              }}
              onWheel={(e) => {
                // The wheel scales between fit and MAX_ZOOM centred on the cursor; a sideways
                // touchpad scroll is left to the step-through swipe.
                if (!axes || Math.abs(e.deltaX) >= Math.abs(e.deltaY)) return;
                const p = framePoint(e);
                if (!p) return;
                const from = zoom?.scale ?? MIN_ZOOM;
                const s = wheelScale(from, e.deltaY);
                if (s === from && !zoom) return; // already at fit and scrolling out: nothing to do
                settleUntil.current = performance.now() + SETTLE_MS;
                setPanning(false);
                if (s <= MIN_ZOOM) setZoom(null);
                else setZoom(anchored(s, p, from, zoom?.tx ?? 0, zoom?.ty ?? 0, axes));
              }}
              onLoad={(e) => {
                if (state === 'ready') setNatural({ key: image.key, width: e.currentTarget.naturalWidth, height: e.currentTarget.naturalHeight });
              }}
            />
          ) : (
            <span className="image-viewer-missing" data-testid={imageTestId} data-state={state === 'failed' ? 'failed' : 'loading'}>
              {state === 'failed' ? 'This image could not be loaded.' : 'Loading…'}
            </span>
          )}
        </div>
        {facts && (
          <div className="image-viewer-facts" data-testid="image-viewer-facts">
            {facts}
          </div>
        )}
      </div>
    </Dialog>
    {fileMenu.menu}
    </>
  );
}
