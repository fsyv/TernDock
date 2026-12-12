import assert from 'node:assert/strict';
import test from 'node:test';
import { resolveVncDisplays, validGeometry, vncDisplayPreference } from './vncDisplays';

const size = { width: 7680, height: 2160 };
const auto = { mode: 'auto' } as const;
const left = { x: 0, y: 0, id: 31, width: 3200, height: 1800 };
const right = { x: 3200, y: 0, id: 73, width: 4480, height: 2160 };

test('Mac mini flat desktop starts with one 4K screen and can show both', () => {
  const view = resolveVncDisplays(size, [], auto, true);
  assert.equal(view.source, 'inferred');
  assert.equal(view.arrangement, 'horizontal');
  assert.deepEqual(view.viewport, { x: 0, y: 0, id: 0, width: 3840, height: 2160 });
  const other = resolveVncDisplays(size, [{ ...size, x: 0, y: 0, id: 77 }], { ...auto, selected: 1 }, true);
  assert.equal(other.viewport?.x, 3840);
  const all = resolveVncDisplays(size, [], { ...auto, selected: 'all' }, true);
  assert.equal(all.viewport, null);
  assert.equal(all.disableRemoteResize, true);
});

test('regular desktop stays unchanged, unconfirmed non-Mac ultrawide defaults to overview', () => {
  const normal = resolveVncDisplays({ width: 1920, height: 1080 }, [], auto, true);
  assert.equal(normal.screens.length, 0);
  assert.equal(normal.disableRemoteResize, false);
  const wide = resolveVncDisplays(size, [], auto, false);
  assert.equal(wide.selected, 'all');
  assert.equal(wide.screens.length, 2);
  assert.equal(resolveVncDisplays(size, [{ ...size, x: 0, y: 0, id: 4 }], auto, false).screens.length, 0);
  assert.equal(resolveVncDisplays(size, [], { mode: 'single' }, true).screens.length, 0);
  assert.equal(resolveVncDisplays(size, [left, right], { mode: 'single' }, true).disableRemoteResize, true);
});

test('real monitor boundaries and primary win, stable screen IDs survive a change of order', () => {
  const real = resolveVncDisplays(size, [{ ...right, primary: true }, left], auto, true);
  assert.equal(real.source, 'host');
  assert.equal(real.screens[0].id, left.id);
  assert.equal(real.viewport?.x, 3200);
  const moved = resolveVncDisplays(size, [{ ...left, x: 4480 }, { ...right, x: 0 }], {
    ...auto, selected: 1, screenId: right.id,
  }, true);
  assert.equal(moved.selected, 0);
  assert.equal(moved.viewport?.width, 4480);
  assert.equal(resolveVncDisplays({ width: 3200, height: 1800 }, [left], {
    ...auto, selected: 1, screenId: right.id,
  }, true).viewport, null);
});

test('manual split covers odd extents, resets obsolete dividers, and handles stacked displays', () => {
  const pref = vncDisplayPreference({ mode: 'horizontal', divider: { extent: 7680, position: 3200 }, selected: 1 });
  assert.equal(resolveVncDisplays(size, [], pref, true).viewport?.width, 4480);
  const resized = resolveVncDisplays({ width: 4901, height: 1440 }, [], pref, true);
  assert.equal(resized.viewport?.x, 2450);
  assert.equal(resized.viewport?.width, 2451);
  const stacked = resolveVncDisplays({ width: 3840, height: 4320 }, [], { ...auto, selected: 1 }, true);
  assert.equal(stacked.arrangement, 'vertical');
  assert.equal(stacked.viewport?.y, 2160);
  const offset = resolveVncDisplays(size, [
    { ...left, x: 0, y: 1010, height: 1150 }, { ...right, x: 200, height: 1010 },
  ], auto, true);
  assert.equal(offset.arrangement, 'vertical');
  assert.equal(offset.viewport?.y, 0);
});

test('invalid wire geometry and invalid preferences cannot put the viewport outside the framebuffer', () => {
  for (const item of [null, { ...right, x: -1 }, { ...right, width: 4481 }, { ...right, id: 31 },
    { ...right, y: 0.5 }, { ...right, primary: 'yes' }]) {
    assert.equal(validGeometry([left, item], size), false);
  }
  assert.deepEqual(vncDisplayPreference({ mode: 'x', selected: 255, divider: { extent: 50, position: 50 } }), auto);
  assert.equal(resolveVncDisplays(null, [left, right], auto, true).viewport, null);
});
