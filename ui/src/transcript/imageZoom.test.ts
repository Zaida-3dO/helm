import assert from 'node:assert/strict';
import { test } from 'node:test';
import { CLICK_ZOOM, MAX_ZOOM, MIN_ZOOM, clampZoom, clickZoom, fracIn, panAxis, panBounds, wheelScale, zoomAxis } from './imageZoom.ts';

// The worked example throughout: a picture 600 px wide at fit inside a frame 1000 px wide, so it
// starts centred with 200 px of room either side.

test('the scale stays between fit and the ceiling, on clicks and on the wheel', () => {
  // Below fit or unusable answers fit; above the ceiling answers the ceiling.
  for (const [scale, want] of [
    [0.2, MIN_ZOOM],
    [MIN_ZOOM, MIN_ZOOM],
    [Number.NaN, MIN_ZOOM],
    [3, 3],
    [MAX_ZOOM, MAX_ZOOM],
    [40, MAX_ZOOM],
  ] as const) {
    assert.equal(clampZoom(scale), want, `${scale}`);
  }
  // A click goes to the fixed level, or natural size when that needs more, never past the ceiling.
  for (const [natural, fit, want] of [
    [600, 600, CLICK_ZOOM],
    [2400, 600, 4],
    [1500, 1000, CLICK_ZOOM],
    [9000, 500, MAX_ZOOM],
    [800, 0, CLICK_ZOOM],
  ] as const) {
    assert.equal(clickZoom(natural, fit), want, `${natural}px natural at ${fit}px fit`);
  }
  // One wheel notch is a small step; the ends clamp.
  const one = wheelScale(1, -100);
  assert.ok(one > 1 && one < 1.5, `one notch up from fit: ${one}`);
  assert.equal(wheelScale(1, 400), MIN_ZOOM, 'scrolling out at fit stays at fit');
  assert.equal(wheelScale(6, -4000), MAX_ZOOM);
  // A notch in each direction lands back where it started.
  const there = wheelScale(3, -100);
  assert.ok(Math.abs(wheelScale(there, 100) - 3) < 1e-9);
});

test('a magnified picture can pan only as far as covering the frame allows', () => {
  const axis = { fit: 600, frame: 1000 };
  // Still at fit or too small to cover: no panning range.
  assert.equal(panBounds(MIN_ZOOM, axis), null);
  assert.equal(panBounds(1.5, axis), null, '900 px still narrower than the 1000 px frame');
  // At 2x (1200 px): the picture may shift between left edges lined up and right edges lined up.
  assert.deepEqual(panBounds(2, axis), { min: -400, max: -200 });
  // A picture exactly as wide as its frame can pan from flush both ways at 2x.
  assert.deepEqual(panBounds(2, { fit: 1000, frame: 1000 }), { min: -1000, max: 0 });
});

test('clicking or wheeling keeps the point under the cursor in place, clamped at the edges', () => {
  const axis = { fit: 600, frame: 1000 };
  for (const [cursor, from, to, shift, want] of [
    // Clicks from fit at 2x: mid-picture keeps its point under the cursor; near either edge the
    // pan clamps so no blank margin shows.
    [500, MIN_ZOOM, 2, 0, -300],
    [700, MIN_ZOOM, 2, 0, -400],
    [100, MIN_ZOOM, 2, 0, -200],
    // Stepping the wheel 2x to 3x around the middle: a shift of -300 holds image point 300 at
    // frame position 500; the new shift keeps it there.
    [500, 2, 3, -300, -600],
  ] as const) {
    assert.equal(zoomAxis(cursor, from, to, shift, axis), want, `cursor ${cursor} at ${from}->${to}`);
  }
  // The load-bearing invariant for every unclamped case: the image point under the cursor lands
  // back at the cursor after the scale change (frame position = 200 + shift + scale*point).
  for (const [cursor, from, to, shift] of [
    [500, MIN_ZOOM, 2, 0],
    [500, 2, 3, -300],
    [420, 2.5, 5, -480],
  ] as const) {
    const u = (cursor - 200 - shift) / from;
    assert.equal(200 + zoomAxis(cursor, from, to, shift, axis) + to * u, cursor);
  }
});

test('while magnified the pointer pans proportionally, edges for edges', () => {
  const axis = { fit: 600, frame: 1000 };
  // At 2x the pan range is [-400, -200]: left end shows the picture's left edge flush at frame 0,
  // the right end its right edge flush at frame 1000, and the middle sits in between.
  for (const [frac, want] of [
    [0, -200],
    [0.5, -300],
    [1, -400],
    [-0.5, -200],
    [3, -400],
  ] as const) {
    assert.equal(panAxis(frac, 2, axis), want, `pointer at ${frac}`);
  }
  // Edges lined up: the picture's near edge lands on frame 0 and its far edge on the frame end.
  assert.equal(200 + panAxis(0, 2, axis), 0);
  assert.equal(200 + panAxis(1, 2, axis) + 2 * 600, 1000);
  // Too small to cover the frame even magnified: it stays centred however far the pointer strays.
  for (const frac of [0, 0.5, 1]) {
    assert.ok(Math.abs(panAxis(frac, 1.2, axis) + 60) < 1e-9, 'centred at 720 px in a 1000 px frame');
  }
});

test('a pointer position becomes a fraction of the frame, clamped to its ends', () => {
  for (const [pos, want] of [
    [300, 0.3],
    [-10, 0],
    [Number.NaN, 0],
    [9999, 1],
  ] as const) {
    assert.equal(fracIn(pos, 1000), want, `${pos}`);
  }
});

test('a whole click-pan-wheel sequence stays consistent on one axis', () => {
  const axis = { fit: 600, frame: 1000 };
  // Click at cursor 700 on a picture whose natural width is 2.5x the fit: 2.5x, clamped to the
  // right edge...
  const s = clickZoom(1500, 600);
  assert.equal(s, CLICK_ZOOM);
  let shift = zoomAxis(700, MIN_ZOOM, s, 0, axis);
  assert.equal(shift, -700);
  // ...then moving the pointer to 900 across pans proportionally...
  shift = panAxis(fracIn(900, 1000), s, axis);
  assert.equal(shift, -650);
  // ...and wheeling well past fit returns it to fit (the component clears the zoom itself).
  assert.equal(wheelScale(s, 5000), MIN_ZOOM);
});
