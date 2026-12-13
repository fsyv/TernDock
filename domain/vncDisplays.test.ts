import assert from 'node:assert/strict';
import test from 'node:test';
import { resolveVncDisplays, validGeometry, vncDisplayPreference } from './vncDisplays';

const size = { width: 7680, height: 2160 };
const auto = { mode: 'auto' } as const;
const left = { x: 0, y: 0, id: 31, width: 3200, height: 1800 };
const right = { x: 3200, y: 0, id: 73, width: 4480, height: 2160 };

test('neither a Mac name nor an ultrawide aspect ratio implies multiple screens', () => {
  for (const reported of [[], [{ ...size, x: 0, y: 0, id: 9 }]]) {
    assert.equal(resolveVncDisplays(size, reported, auto).viewport, null);
    assert.equal(resolveVncDisplays(size, reported, auto).screens.length, 0);
  }
  assert.equal(resolveVncDisplays(size, [left, right], { mode: 'single' }).disableRemoteResize, true);
});

test('manual N-way splits and custom regions respect the actual desktop and survive storage', () => {
  assert.deepEqual(resolveVncDisplays(size, [left, right], { mode: 'custom', extent: size }).screens, []);
  const third = resolveVncDisplays(size, [], { mode: 'horizontal', count: 3, selected: 2 });
  assert.equal(third.viewport?.x, 5120);
  const pref = vncDisplayPreference({ mode: 'custom', extent: size, regions: [left, right], selected: 1 });
  assert.equal(resolveVncDisplays(size, [], pref).viewport?.x, 3200);
  assert.equal(resolveVncDisplays({width: 3840, height: 2160}, [], pref).viewport, null);
  const missing = resolveVncDisplays(size, [left, right], { mode: 'auto', selected: 0, screenId: 7 });
  assert.equal(missing.viewport, null);
});

test('real monitor boundaries and primary win, stable screen IDs survive a change of order', () => {
  const real = resolveVncDisplays(size, [{ ...right, primary: true }, left], auto);
  assert.equal(real.source, 'host');
  assert.equal(real.screens[0].id, left.id);
  assert.equal(real.viewport?.x, 3200);
  const moved = resolveVncDisplays(size, [{ ...left, x: 4480 }, { ...right, x: 0 }], {
    ...auto, selected: 1, screenId: right.id,
  });
  assert.equal(moved.selected, 0);
  assert.equal(moved.viewport?.width, 4480);
  assert.equal(resolveVncDisplays({ width: 3200, height: 1800 }, [left], {
    ...auto, selected: 1, screenId: right.id,
  }).viewport, null);
});

test('manual split covers odd extents, resets obsolete dividers, and handles stacked displays', () => {
  const pref = vncDisplayPreference({ mode: 'horizontal', divider: { extent: 7680, position: 3200 }, selected: 1 });
  assert.equal(resolveVncDisplays(size, [], pref).viewport?.width, 4480);
  const resized = resolveVncDisplays({ width: 4901, height: 1440 }, [], pref);
  assert.equal(resized.viewport?.x, 2450);
  assert.equal(resized.viewport?.width, 2451);
  const stacked = resolveVncDisplays({ width: 3840, height: 4320 }, [], { mode: 'vertical', selected: 1 });
  assert.equal(stacked.arrangement, 'vertical');
  assert.equal(stacked.viewport?.y, 2160);
  const offset = resolveVncDisplays(size, [
    { ...left, x: 0, y: 1010, height: 1150 }, { ...right, x: 200, height: 1010 },
  ], auto);
  assert.equal(offset.arrangement, 'vertical');
  assert.equal(offset.viewport?.y, 0);
});

test('invalid wire geometry and invalid preferences cannot put the viewport outside the framebuffer', () => {
  for (const item of [null, { ...right, x: -1 }, { ...right, width: 4481 }, { ...right, id: 31 },
    { ...right, y: 0.5 }, { ...right, primary: 'yes' }]) {
    assert.equal(validGeometry([left, item], size), false);
  }
  assert.deepEqual(vncDisplayPreference({ mode: 'x', selected: 255, divider: { extent: 50, position: 50 } }), auto);
  assert.equal(resolveVncDisplays(null, [left, right], auto).viewport, null);
});
