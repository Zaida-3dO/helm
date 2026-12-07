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
 * How much of the frame, at each side, is a margin that maps to the picture's edge: the pointer
 * reaching that line already shows the very edge, so the whole picture can be panned with the
 * pointer kept in the middle of the frame.
 */
export const PAN_PAD = 0.18;

/** Where the view was last pinned to the point under the pointer: the pointer's place across the frame and the shift then. */
export interface Anchor {
  frac: number;
  shift: number;
}

/** The pointer's place across the frame as its place across the pan range: 0 at the near margin line, 1 at the far one. */
export function padFrac(frac: number): number {
  const f = (frac - PAN_PAD) / (1 - 2 * PAN_PAD);
  return Math.min(1, Math.max(0, f));
}

/** An anchor closer than this to a margin line runs that side of the pan from the frame's own edge instead, so each run keeps a usable length. */
const MIN_RUN = 0.05;

/**
 * The shift while panning: `frac` is how far across the frame the pointer sits (0..1). Between the
 * margin lines the pan runs proportionally, and at or beyond a margin line that edge of the picture
 * shows. With an `anchor` (the view as the last click or wheel step pinned it) the shift passes
 * through the anchor's own shift at the anchor's pointer position and runs straight to each edge
 * from there, reaching it at the margin line; when the anchor sits in (or next to) a margin, that
 * side runs from the frame's own edge instead, so the view starts exactly where the zoom left it
 * and never jumps when panning begins.
 */
export function panAxis(frac: number, scale: number, axis: Axis, anchor?: Anchor): number {
  const b = panBounds(scale, axis);
  if (!b) return centeredShift(scale, axis);
  if (!anchor) return b.max + padFrac(frac) * (b.min - b.max);
  const clamp01 = (n: number) => Math.min(1, Math.max(0, n));
  const p = clamp01(frac);
  const r = clamp01(anchor.frac);
  const s = Math.min(b.max, Math.max(b.min, anchor.shift));
  const near = r - PAN_PAD >= MIN_RUN ? PAN_PAD : 0;
  const far = 1 - PAN_PAD - r >= MIN_RUN ? 1 - PAN_PAD : 1;
  if (p <= r) return r > near ? b.max + clamp01((p - near) / (r - near)) * (s - b.max) : s;
  return far > r ? s + clamp01((p - r) / (far - r)) * (b.min - s) : s;
}

/** A pointer position as a fraction across the frame, clamped to its ends. */
export function fracIn(pos: number, frame: number): number {
  const q = pos / frame;
  if (!(q > 0)) return 0; // also catches an unusable frame or a nonsensical position
  return Math.min(1, q);
}
