// The image viewer: one picture fitted to the window at its own aspect ratio, with its name, size
// and pixel dimensions, and Previous / Next (or the arrow keys) when there are several. The images
// attached in the composer, the images in sent messages and the pictures an agent showed open in
// this same viewer. A sideways drag or touchpad swipe steps too. Escape, the close button or a
// click anywhere but the picture closes it. On the picture itself a click zooms to the cursor,
// moving the pointer pans the magnified view, clicking again returns to fit and the wheel scales;
// the maths for that lives in imageZoom.ts.

import { useEffect, useRef, useState, type KeyboardEvent } from 'react';
import { Dialog } from '../ui/index.ts';
import { IconChevronLeft, IconChevronRight } from '../ui/icons.tsx';
import { fitImage, imageFacts, stepImage, viewerFrame } from './messageImages.ts';
import { MIN_ZOOM, clickZoom, fracIn, panAxis, wheelScale, zoomAxis, type Axis } from './imageZoom.ts';
import { useSwipe } from './swipe.ts';
import './messageImages.css';

/** A magnified picture: its scale and the shift of each axis away from the centred fit position. */
interface ZoomState {
  scale: number;
  tx: number;
  ty: number;
}

export interface ViewerImage {
  key: string;
  name: string;
  /** Bytes, when known. */
  size?: number;
  /** Pixels, when known before the picture loads (0 when not). */
  width?: number;
  height?: number;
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
  const step = (delta: 1 | -1) => {
    // Stepping to another picture, by button, key or swipe, always starts back at fit.
    setZoom(null);
    setPanning(false);
    onIndex(stepImage(index, count, delta));
  };
  // Dragging steps only while the picture is at fit: once magnified, moving pans instead.
  const swipe = useSwipe(step, count > 1 && !zoom);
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
  const onKeyDown = (e: KeyboardEvent<HTMLDivElement>) => {
    if (count < 2 || e.altKey || e.ctrlKey || e.metaKey || e.shiftKey) return;
    if (e.key === 'ArrowLeft' || e.key === 'ArrowUp') step(-1);
    else if (e.key === 'ArrowRight' || e.key === 'ArrowDown') step(1);
    else return;
    e.preventDefault();
    // The dialog is portalled, but React still bubbles its keys to whatever opened it.
    e.stopPropagation();
  };
  const name = image.name.trim() === '' ? 'Image' : image.name;
  return (
    <Dialog
      title={name}
      className="image-viewer"
      testId={testId}
      onClose={onClose}
      onKeyDown={onKeyDown}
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
            // While magnified, moving the pointer pans proportionally: near an edge of the frame
            // brings that edge of the picture into view, no drag needed.
            if (!zoom || !axes) return;
            const p = framePoint(e);
            if (!p) return;
            setZoom({
              scale: zoom.scale,
              tx: panAxis(fracIn(p.x, axes.x.frame), zoom.scale, axes.x),
              ty: panAxis(fracIn(p.y, axes.y.frame), zoom.scale, axes.y),
            });
            if (!panning) setPanning(true);
          }}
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
                  setZoom({ scale: s, tx: zoomAxis(p.x, MIN_ZOOM, s, 0, axes.x), ty: zoomAxis(p.y, MIN_ZOOM, s, 0, axes.y) });
                }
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
                setPanning(false);
                if (s <= MIN_ZOOM) setZoom(null);
                else setZoom({ scale: s, tx: zoomAxis(p.x, from, s, zoom?.tx ?? 0, axes.x), ty: zoomAxis(p.y, from, s, zoom?.ty ?? 0, axes.y) });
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
  );
}
