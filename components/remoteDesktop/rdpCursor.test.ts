import assert from 'node:assert/strict';
import test, { type TestContext } from 'node:test';
import { computeScaledRdpCursorMetrics, createRdpCursorStyleHandler } from './rdpCursor';

function installMockDom(t: TestContext) {
  const g = globalThis as Record<string, unknown>;
  const saved = { Image: g.Image, document: g.document };
  const pending: Array<{ resolve: (w?: number, h?: number) => void; reject: () => void }> = [];
  const drawCalls: Array<{ src: string; width: number; height: number }> = [];

  class MockImage {
    naturalWidth = 32;
    naturalHeight = 32;
    onload: (() => void) | null = null;
    onerror: (() => void) | null = null;
    #src = '';
    get src() { return this.#src; }
    set src(value: string) {
      this.#src = value;
      pending.push({
        resolve: (w = 32, h = 32) => {
          this.naturalWidth = w;
          this.naturalHeight = h;
          this.onload?.();
        },
        reject: () => this.onerror?.(),
      });
    }
  }

  g.Image = MockImage;
  g.document = {
    createElement: () => {
      let lastSrc = '';
      return {
        width: 0,
        height: 0,
        getContext: () => ({
          imageSmoothingEnabled: false,
          imageSmoothingQuality: 'low',
          drawImage(img: MockImage, _x: number, _y: number, width: number, height: number) {
            lastSrc = img.src;
            drawCalls.push({ src: img.src, width, height });
          },
        }),
        toDataURL: () => `data:image/png;base64,SCALED:${lastSrc.split(',').pop()}`,
      };
    },
  };

  t.after(() => {
    for (const [key, prev] of Object.entries(saved)) {
      if (prev === undefined) delete g[key];
      else g[key] = prev;
    }
  });

  return { pending, drawCalls };
}

const flush = () => new Promise<void>((resolve) => setTimeout(resolve, 0));

test('computeScaledRdpCursorMetrics handles dpr <= 1, HiDPI scaling, bounds, and invalid sizes', () => {
  for (const dpr of [Number.NaN, 0, 0.75, 1]) {
    assert.deepEqual(computeScaledRdpCursorMetrics(32, 32, 10.4, 15.6, dpr), {
      width: 32, height: 32, hotspotX: 10, hotspotY: 16, scaled: false,
    });
  }

  assert.deepEqual(computeScaledRdpCursorMetrics(32, 32, 16, 15, 1.5), {
    width: 21, height: 21, hotspotX: 11, hotspotY: 10, scaled: true,
  });

  for (const dpr of [1.25, 1.5, 2, 2.5, 3]) {
    const res = computeScaledRdpCursorMetrics(32, 32, 16, 16, dpr);
    assert.ok(res && res.scaled);
    assert.ok(res.width * dpr <= 32 && res.height * dpr <= 32);
    assert.ok(res.hotspotX >= 0 && res.hotspotX < res.width);
    assert.ok(res.hotspotY >= 0 && res.hotspotY < res.height);
  }

  assert.deepEqual(computeScaledRdpCursorMetrics(32, 16, -5, 99, 2), {
    width: 16, height: 8, hotspotX: 0, hotspotY: 7, scaled: true,
  });
  assert.deepEqual(computeScaledRdpCursorMetrics(1, 1, 0, 0, 2), {
    width: 1, height: 1, hotspotX: 0, hotspotY: 0, scaled: false,
  });
  assert.equal(computeScaledRdpCursorMetrics(0, 32, 0, 0, 1.5), null);
  assert.equal(computeScaledRdpCursorMetrics(32, Number.NaN, 0, 0, 1.5), null);
});

test('createRdpCursorStyleHandler keeps hidden, default, and dpr <= 1 url behavior unchanged', (t) => {
  const { pending } = installMockDom(t);
  const applied: string[] = [];
  const handler = createRdpCursorStyleHandler((css) => applied.push(css), 1);

  handler.handleCursorStyle('hidden');
  handler.handleCursorStyle('default');
  handler.handleCursorStyle('url', '', 5, 5);
  handler.handleCursorStyle('url', 'data:image/png;base64,RAW', 6, 9);

  assert.equal(pending.length, 0);
  assert.deepEqual(applied, [
    'none',
    'default',
    'default',
    'url("data:image/png;base64,RAW") 6 9, auto',
  ]);
});

test('createRdpCursorStyleHandler rescales at dpr > 1 and falls back on decode failure', async (t) => {
  const { pending, drawCalls } = installMockDom(t);
  const applied: string[] = [];
  const handler = createRdpCursorStyleHandler((css) => applied.push(css), 1.5);

  handler.handleCursorStyle('url', 'url("data:image/png;base64,OK")', 16, 15);
  handler.handleCursorStyle('url', 'url("data:image/png;base64,OK")', 16, 15);
  assert.equal(pending.length, 1);
  pending[0].resolve(32, 32);
  await flush();

  handler.handleCursorStyle('url', 'data:image/png;base64,BAD', 4, 6);
  pending[1].reject();
  await flush();

  assert.deepEqual(drawCalls, [{ src: 'data:image/png;base64,OK', width: 21, height: 21 }]);
  assert.deepEqual(applied, [
    'url("data:image/png;base64,SCALED:OK") 11 10, auto',
    'url("data:image/png;base64,BAD") 4 6, auto',
  ]);
});

test('createRdpCursorStyleHandler ignores stale async updates and stops after dispose', async (t) => {
  const { pending } = installMockDom(t);
  const applied: string[] = [];
  const handler = createRdpCursorStyleHandler((css) => applied.push(css), 1.5);

  handler.handleCursorStyle('url', 'data:image/png;base64,FIRST', 0, 0);
  handler.handleCursorStyle('url', 'data:image/png;base64,SECOND', 0, 0);
  pending[1].resolve();
  await flush();
  pending[0].resolve();
  await flush();

  handler.handleCursorStyle('url', 'data:image/png;base64,THIRD', 0, 0);
  handler.handleCursorStyle('hidden');
  pending[2].resolve();
  await flush();

  handler.handleCursorStyle('url', 'data:image/png;base64,FOURTH', 0, 0);
  handler.handleCursorStyle('default');
  pending[3].resolve();
  await flush();

  handler.handleCursorStyle('url', 'data:image/png;base64,FIFTH', 0, 0);
  handler.dispose();
  pending[4].resolve();
  handler.handleCursorStyle('default');
  await flush();

  assert.deepEqual(applied, [
    'url("data:image/png;base64,SCALED:SECOND") 0 0, auto',
    'none',
    'default',
  ]);
});

test('createRdpCursorStyleHandler recomputes cursor CSS when devicePixelRatio changes between monitors', async (t) => {
  const { pending, drawCalls } = installMockDom(t);
  const applied: string[] = [];
  const handler = createRdpCursorStyleHandler((css) => applied.push(css), 2);

  // Initial HiDPI cursor at DPR 2 -> 16x16 with hotspot (4, 8)
  handler.handleCursorStyle('url', 'data:image/png;base64,ARROW', 8, 16);
  pending[0].resolve(32, 32);
  await flush();

  // Move to DPR 1 monitor -> restores original unscaled cursor and hotspot
  handler.setDevicePixelRatio(1);
  assert.equal(pending.length, 1);

  // Move back to DPR 1.5 monitor -> rescales from original bitmap
  handler.setDevicePixelRatio(1.5);
  pending[1].resolve(32, 32);
  await flush();

  // Move to DPR 2 while DPR 2 decode is still pending, then immediately drop to DPR 1
  handler.setDevicePixelRatio(2);
  handler.setDevicePixelRatio(1);
  pending[2].resolve(32, 32);
  await flush();

  // Hidden / default clears retained cursor so subsequent DPR change does not resurrect it
  handler.handleCursorStyle('hidden');
  handler.setDevicePixelRatio(2);
  assert.equal(pending.length, 3);

  handler.handleCursorStyle('url', 'data:image/png;base64,IBEAM', 6, 12);
  handler.handleCursorStyle('default');
  handler.setDevicePixelRatio(1);
  pending[3].resolve(32, 32);
  await flush();

  handler.dispose();
  handler.setDevicePixelRatio(1.25);
  assert.equal(pending.length, 4);

  assert.deepEqual(drawCalls, [
    { src: 'data:image/png;base64,ARROW', width: 16, height: 16 },
    { src: 'data:image/png;base64,ARROW', width: 21, height: 21 },
    { src: 'data:image/png;base64,ARROW', width: 16, height: 16 },
    { src: 'data:image/png;base64,IBEAM', width: 16, height: 16 },
  ]);
  assert.deepEqual(applied, [
    'url("data:image/png;base64,SCALED:ARROW") 4 8, auto',
    'url("data:image/png;base64,ARROW") 8 16, auto',
    'url("data:image/png;base64,SCALED:ARROW") 5 11, auto',
    'url("data:image/png;base64,ARROW") 8 16, auto',
    'none',
    'default',
  ]);
});
