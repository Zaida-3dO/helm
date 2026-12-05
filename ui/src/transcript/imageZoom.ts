// Zooming the picture in the image viewer: a click magnifies at the cursor, moving the pointer
// pans and the wheel scales. All the maths lives here, one axis at a time (x and y are the same
// problem), so it can be tested without a DOM; ImageViewer.tsx applies it to the picture.
//
// The coordinate model: at fit (scale 1) the picture sits centred in the frame, so a point u
// pixels from the picture's near edge shows at frame position `layout + scale*u` before panning.
// Panning shifts that by `tx`: an image point u appears at `layout + tx + scale*u`.

/** The scale a click jumps to when the picture is at fit; more if natural size needs it. */
export const CLICK_ZOOM = 2.5;
/** Never below fit (1), never past this. */
export const MIN_ZOOM = 1;
export const MAX_ZOOM = 8;
/** One wheel notch of ~100 delta changes the scale by about this factor. */
const WHEEL_RATE = 0.002;

/** One zoomable axis: the picture is `fit` px across at fit, inside a frame `frame` px across. */
export interface Axis {
  fit: number;
  frame: number;
}

/** Where an unpanned picture starts in the frame (centred by the viewer's flex layout). */
function layout(axis: Axis): number {
  return (axis.frame - axis.fit) / 2;
}

/** Any scale at or below fit, and anything unusable, is fit. */
export function clampZoom(scale: number): number {
  if (!(scale > MIN_ZOOM)) return MIN_ZOOM;
  return Math.min(MAX_ZOOM, scale);
}

/** A wheel scroll of `delta` pixels answers the new scale; scrolling up zooms in. */
export function wheelScale(scale: number, delta: number): number {
  return clampZoom(scale * Math.exp(-delta * WHEEL_RATE));
}

/** The scale a click sets: CLICK_ZOOM, or natural size when that is bigger than the fit. */
export function clickZoom(natural: number, fit: number): number {
  const naturalScale = fit > 0 ? natural / fit : MIN_ZOOM;
  return clampZoom(Math.max(CLICK_ZOOM, naturalScale));
}

/** The shift of the picture's near edge that keeps a scaled picture covering the frame. */
export function panBounds(scale: number, axis: Axis): { min: number; max: number } | null {
  const scaled = axis.fit * scale;
  if (scaled <= axis.frame) return null; // narrower than the frame at this scale: it stays centred
  // `|| 0` on the max keeps a picture flush with the frame's start from reading as negative zero.
  return { min: axis.frame - scaled - layout(axis), max: -layout(axis) || 0 };
}

/** The shift that keeps the picture centred when scaling alone leaves room on both sides. */
function centeredShift(scale: number, axis: Axis): number {
  return (axis.fit * (1 - scale)) / 2;
}

function clampShift(shift: number, scale: number, axis: Axis): number {
  const b = panBounds(scale, axis);
  if (!b) return centeredShift(scale, axis);
  return Math.min(b.max, Math.max(b.min, shift));
}

/**
 * Change the scale from `from` (picture currently shifted by `shift`) to `to` keeping the point
 * under `cursor` (a frame position) in place as far as the pan limits allow.
 */
export function zoomAxis(cursor: number, from: number, to: number, shift: number, axis: Axis): number {
  const u = (cursor - layout(axis) - shift) / (from > MIN_ZOOM ? from : MIN_ZOOM);
  return clampShift(cursor - layout(axis) - u * to, to, axis);
}

/**
 * The shift while panning: `frac` is how far across the frame the pointer sits (0..1); at either
 * edge that edge of the picture shows, and between them the pan runs proportionally.
 */
export function panAxis(frac: number, scale: number, axis: Axis): number {
  const b = panBounds(scale, axis);
  if (!b) return centeredShift(scale, axis);
  const f = Math.min(1, Math.max(0, frac));
  return b.max + f * (b.min - b.max);
}

/** A pointer position as a fraction across the frame, clamped to its ends. */
export function fracIn(pos: number, frame: number): number {
  const q = pos / frame;
  if (!(q > 0)) return 0; // also catches an unusable frame or a nonsensical position
  return Math.min(1, q);
}
