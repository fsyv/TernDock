import assert from 'node:assert/strict';
import test from 'node:test';
import { controllerSlots, nativeCommandStroke, signedDelta, sunshineKey, sunshinePad, sunshinePoint } from './sunshineWebInput';

test('Mac editing strokes never synthesize Win or release a physical modifier', () => {
  const stroke = (code: string, shiftKey = false, held: string[] = []) =>
    nativeCommandStroke({ code, shiftKey, ctrlKey: false, altKey: false }, new Set(held))
      ?.map(({ vk, down, modifiers }) => [vk, down, modifiers]);
  for (const ch of 'ACVXZSF') {
    assert.deepEqual(stroke('Key' + ch), [
      [162, true, 2], [ch.charCodeAt(0), true, 2], [ch.charCodeAt(0), false, 2], [162, false, 0],
    ]);
  }
  assert.deepEqual(stroke('KeyZ', true, ['ShiftRight']), [
    [162, true, 3], [90, true, 3], [90, false, 3], [162, false, 1],
  ]);
  assert.deepEqual(stroke('KeyS', false, ['ControlRight']), [[83, true, 2], [83, false, 2]]);
  assert.deepEqual(stroke('KeyS', false, ['KeyS']), []);
  assert.deepEqual(stroke('ArrowLeft'), [[36, true, 16], [36, false, 16]]);
  assert.deepEqual(stroke('ArrowDown'), [
    [162, true, 2], [35, true, 18], [35, false, 18], [162, false, 0],
  ]);
  for (const code of ['MetaLeft', 'Tab', 'Space', 'KeyH', 'KeyM', 'KeyQ', 'KeyW', 'Comma']) {
    assert.equal(stroke(code), undefined);
  }
  for (const [altKey, ctrlKey] of [[true, false], [false, true]]) {
    assert.equal(nativeCommandStroke({ code: 'KeyF', shiftKey: false, altKey, ctrlKey }, new Set()), undefined);
  }
});

test('controllers keep their player slot when another device is unplugged or re-enumerated', () => {
  const pad = (index: number) => ({ connected: true, index, mapping: 'standard' } as Gamepad);
  const first = controllerSlots([], [null, pad(1), null, pad(3)], 4);
  assert.deepEqual(first.slots, [1, 3, undefined, undefined]);
  const removed = controllerSlots(first.slots, [null, null, null, pad(3)], 4);
  assert.deepEqual(removed.slots, [undefined, 3, undefined, undefined]);
  const added = controllerSlots(removed.slots, [pad(0), pad(1), null, pad(3)], 4);
  assert.deepEqual(added.slots, [0, 3, 1, undefined]);
  assert.deepEqual(controllerSlots([3], [pad(0), null, null, pad(3)], 1).slots, [3]);
  const bounded = sunshinePad({ buttons: [], axes: [NaN, -3, 2, Infinity] });
  assert.deepEqual([bounded.leftX, bounded.leftY, bounded.rightX, bounded.rightY], [0, 32767, 32767, 0]);
});

test('Sunshine maps Retina letterboxing, original pixels and stretched input to the same frame', () => {
  const rect = { left: 100, top: 20, width: 1200, height: 800 };
  const source = { width: 1920, height: 1080 };
  for (const scaling of ['fit', 'original', 'stretch'] as const) {
    assert.deepEqual(sunshinePoint(rect, source, scaling, 2, 700, 420), { type: 'move', x: 500, y: 500 });
  }
  assert.equal(sunshinePoint(rect, source, 'fit', 2, 300, 30), undefined);
  assert.equal(sunshinePoint(rect, source, 'original', 2, 219, 420), undefined);
  assert.deepEqual(sunshinePoint(rect, source, 'original', 2, 220, 150), { type: 'move', x: 0, y: 0 });
  assert.deepEqual(sunshinePoint(rect, source, 'fit', 2, 1500, 860, true), { type: 'move', x: 1000, y: 1000 });
  assert.deepEqual(sunshinePoint(rect, source, 'stretch', 2, 100, 20), { type: 'move', x: 0, y: 0 });
});

test('Sunshine preserves extended keys, modifier bits and normalized gamepad axes', () => {
  const event = { code: 'ArrowLeft', ctrlKey: true, shiftKey: false, altKey: false, metaKey: false };
  assert.deepEqual(sunshineKey(event, true), { type: 'key', vk: 37, down: true, modifiers: 18 });
  assert.equal(sunshineKey({ ...event, code: 'KeyZ' }, false)?.vk, 90);
  assert.equal(sunshineKey({ ...event, code: 'Unidentified' }, true), undefined);
  assert.equal(signedDelta(-40000), -32768);
  assert.equal(signedDelta(40000), 32767);
  const buttons = Array.from({ length: 17 }, (_, index) => ({ pressed: [0, 12].includes(index), touched: false, value: index === 6 ? 0.5 : 0 }));
  assert.deepEqual(sunshinePad({ buttons, axes: [1, -1, 0.05, 0.09] }),
    { buttons: 4097, leftTrigger: 128, rightTrigger: 0, leftX: 32767, leftY: 32767, rightX: 0, rightY: -2949 });
});
