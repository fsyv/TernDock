import assert from 'node:assert/strict';
import test from 'node:test';
import { nextVirtualDisplay, placeOnEdge } from './nativeScreenPlacement';
import { compatibleLayout, type Screen } from './nativeWorkspace';

const primary: Screen = {
  id: 'display:1', width: 1920, height: 1080, x: 0, y: 0, rotation: 0, dpi: 150,
  fps: 60, private: false, virtual: false, primary: true,
};

test('staggered desktops keep an adjacent edge when extending and do not move physical displays', () => {
  const screens = [primary, { ...primary, id: 'display:2', x: 1920, y: -1080, primary: false, height: 1440, dpi: 100 }];
  const next = nextVirtualDisplay(screens)!;
  assert.equal(next.x, 3840);
  assert.equal(next.y, -1080);
  assert.ok(compatibleLayout([...screens, next], {type: 'displayLayout', screens, revision: 1, available: 1, curtain: false}, false, false));
  assert.deepEqual(placeOnEdge([...screens, next], next, 'left'), { x: -1920, y: 0 });
  assert.deepEqual(placeOnEdge([...screens, next], next, 'above'), { x: 1920, y: -2160 });
  assert.equal(placeOnEdge(screens, primary, 'left'), undefined);
});

test('placement avoids out of range positions and reuses gaps in pending screen IDs', () => {
  const wide = { ...primary, width: 16384 };
  const screens = [wide, { ...wide, id: 'new:2', primary: false, virtual: true, width: 8192, x: 16384 },
    { ...wide, id: 'new:3', primary: false, virtual: true, width: 8192, x: 24576 }];
  const next = nextVirtualDisplay(screens)!;
  assert.equal(next.id, 'new:1');
  assert.equal(next.x, -1920);
  assert.equal(placeOnEdge(screens, next, 'right'), undefined);
  assert.equal(nextVirtualDisplay([])?.primary, true);
});
