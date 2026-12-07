import assert from 'node:assert/strict';
import { test } from 'node:test';
import { CLICK_ZOOM, MAX_ZOOM, MIN_ZOOM, PAN_PAD, clampZoom, clickZoom, fracIn, padFrac, panAxis, panBounds, wheelScale, zoomAxis } from './imageZoom.ts';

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

test('while magnified the pointer pans proportionally, reaching each edge at its margin line', () => {
  const axis = { fit: 600, frame: 1000 };
  // At 2x the pan range is [-400, -200]: the margin line at each side already shows that edge flush
  // with the frame, the middle of the frame is the middle of the range, and anywhere past a
  // margin line stays at the edge.
  for (const [frac, want] of [
    [0, -200],
    [PAN_PAD, -200],
    [0.34, -250],
    [0.5, -300],
    [1 - PAN_PAD, -400],
    [1, -400],
    [-0.5, -200],
    [3, -400],
  ] as const) {
    assert.ok(Math.abs(panAxis(frac, 2, axis) - want) < 1e-9, `pointer at ${frac}`);
  }
  assert.equal(padFrac(0.5), 0.5);
  assert.ok(Math.abs(200 + panAxis(PAN_PAD, 2, axis)) < 1e-9, 'near edge flush at frame 0');
  assert.ok(Math.abs(200 + panAxis(1 - PAN_PAD, 2, axis) + 2 * 600 - 1000) < 1e-9, 'far edge flush at the frame end');
  // Too small to cover the frame even magnified: it stays centred however far the pointer strays.
  for (const frac of [0, 0.5, 1]) {
    assert.ok(Math.abs(panAxis(frac, 1.2, axis) + 60) < 1e-9, 'centred at 720 px in a 1000 px frame');
  }
});

test('an anchored pan starts exactly where the click or wheel step left the view and still reaches both edges', () => {
  const axis = { fit: 600, frame: 1000 };
  // Pinned at the middle but shifted off centre (-250): the view stays there until the pointer
  // moves, then runs straight to each edge at its margin line.
  const mid = { frac: 0.5, shift: -250 };
  for (const [frac, want] of [
    [0.5, -250],
    [0.34, -225],
    [0.66, -325],
    [PAN_PAD, -200],
    [1 - PAN_PAD, -400],
    [0, -200],
    [1, -400],
  ] as const) {
    assert.ok(Math.abs(panAxis(frac, 2, axis, mid) - want) < 1e-9, `pointer at ${frac}`);
  }
  // Pinned out in the margin: that side runs from the frame's own edge, so the view starts where
  // the zoom left it, and the far edge is still reached at its margin line.
  const edge = { frac: 0.02, shift: -200 };
  assert.equal(panAxis(0.02, 2, axis, edge), -200);
  assert.equal(panAxis(0, 2, axis, edge), -200);
  assert.ok(Math.abs(panAxis(1 - PAN_PAD, 2, axis, edge) + 400) < 1e-9);
  const halfway = panAxis(0.5, 2, axis, edge);
  assert.ok(halfway < -200 && halfway > -400, `${halfway}`);
  // A picture that fills the frame, clicked or wheeled in the margin with the shift pinned off the
  // edge: the first pointer reading equals the pin and moves smoothly either way.
  const full = { fit: 1000, frame: 1000 };
  for (const [scale, frac, shift] of [
    [2.5, 0.05, -75],
    [8, 0.15, -1050],
    [8, 0.95, -6650],
  ] as const) {
    const pin = { frac, shift };
    assert.ok(Math.abs(panAxis(frac, scale, full, pin) - shift) < 1e-9, `${scale}x at ${frac}`);
    for (const d of [-0.01, 0.01]) {
      const step = Math.abs(panAxis(frac + d, scale, full, pin) - shift);
      assert.ok(step <= 0.01 * 1000 * scale * 4, `${scale}x at ${frac}: ${step} for ${d}`);
    }
  }
  // No jump: at the pinned pointer position the anchored pan equals the pin, over the range where
  // the pin is not in a margin.
  for (let frac = 0.25; frac <= 0.75; frac += 0.05) {
    for (const shift of [-200, -250, -330, -400]) {
      assert.ok(Math.abs(panAxis(frac, 2, axis, { frac, shift }) - shift) < 1e-9, `${frac}/${shift}`);
    }
  }
  // A shift outside the range is held to it; a picture too small to pan stays centred.
  assert.equal(panAxis(0.5, 2, axis, { frac: 0.5, shift: -900 }), -400);
  assert.ok(Math.abs(panAxis(0.9, 1.2, axis, { frac: 0.5, shift: 0 }) + 60) < 1e-9);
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
  const pin = { frac: fracIn(700, 1000), shift: zoomAxis(700, MIN_ZOOM, s, 0, axis) };
  assert.equal(pin.shift, -700);
  // ...the first pan reading is the click's own view (no jump), moving the pointer to the margin
  // line brings the near edge to the frame start, and the far side stays at the far edge...
  assert.equal(panAxis(pin.frac, s, axis, pin), -700);
  assert.ok(Math.abs(200 + panAxis(PAN_PAD, s, axis, pin)) < 1e-9);
  assert.equal(panAxis(0.9, s, axis, pin), -700);
  // ...and wheeling well past fit returns it to fit (the component clears the zoom itself).
  assert.equal(wheelScale(s, 5000), MIN_ZOOM);
});
