import assert from 'node:assert/strict';
import test, { type TestContext } from 'node:test';
import { JSDOM } from 'jsdom';
import { observeRdpDisplay, rdpDynamicSize, rdpInitialSize } from './rdpDisplay';

function fixture(t: TestContext) {
  const dom = new JSDOM('<div><canvas width="2560" height="1420"></canvas></div>', { pretendToBeVisual: true });
  const win = dom.window;
  const doc = win.document;
  const container = doc.querySelector('div')!;
  const canvas = doc.querySelector('canvas')!;
  let width = 1707;
  let height = 947;
  let onLayout: (() => void) | undefined;
  let active = true;
  let highDpi = true;
  let scale = 1.5;
  let query: EventTarget | undefined;
  Object.defineProperty(win, 'devicePixelRatio', { get: () => scale });
  Object.defineProperty(win, 'matchMedia', { value: (condition: string) => {
    assert.equal(condition, `(resolution: ${scale}dppx)`);
    query = new win.EventTarget();
    return query;
  } });
  container.getBoundingClientRect = () => new win.DOMRect(0, 0, width, height);
  const timers = new Map<number, () => void>();
  let nextTimer = 0;
  Object.defineProperty(win, 'setTimeout', { value: (fn: () => void) => {
    timers.set(++nextTimer, fn);
    return nextTimer;
  } });
  Object.defineProperty(win, 'clearTimeout', { value: (id: number) => timers.delete(id) });
  Object.defineProperty(win, 'ResizeObserver', { value: class {
    constructor(fn: () => void) { onLayout = fn; }
    observe() {}
    disconnect() { onLayout = undefined; }
  } });
  const confirmations: number[][] = [];
  const requests: number[][] = [];
  const observer = observeRdpDisplay({
    canvas,
    container,
    initialSize: { width: canvas.width, height: canvas.height },
    initialScaleFactor: 150,
    dynamicOptions: () => active ? { highDpi } : null,
    onDesktopResize: (size) => confirmations.push([size.width, size.height]),
    resize: (size) => requests.push([size.width, size.height, size.scaleFactor]),
  });
  t.after(() => {
    observer.dispose();
    win.close();
  });
  return {
    requests, confirmations, observer,
    scale(value: number) {
      scale = value;
      query?.dispatchEvent(new win.Event('change'));
    },
    viewport(w: number, h: number) {
      width = w;
      height = h;
      onLayout?.();
    },
    setHidden(hidden: boolean) {
      Object.defineProperty(doc, 'hidden', { configurable: true, value: hidden });
      doc.dispatchEvent(new win.Event('visibilitychange'));
    },
    focus() { win.dispatchEvent(new win.Event('focus')); },
    setActive(value: boolean) { active = value; observer.refresh(); },
    setHighDpi(value: boolean) { highDpi = value; observer.refresh(); },
    async frame(w: number, h: number) {
      canvas.width = w;
      canvas.height = h;
      await Promise.resolve();
    },
    flush() {
      const pending = [...timers.values()];
      timers.clear();
      pending.forEach((fn) => fn());
    },
  };
}

test('RDP follows backing scale without any CSS resize, including a hidden display transition', (t) => {
  const f = fixture(t);
  f.flush();
  f.scale(2);
  f.flush();
  assert.deepEqual(f.requests, [[3414, 1894, 200]]);
  f.setHidden(true);
  f.scale(1);
  f.flush();
  assert.equal(f.requests.length, 1);
  f.setHidden(false);
  f.flush();
  assert.deepEqual(f.requests[1], [1706, 946, 100]);
  f.observer.dispose();
  f.scale(2);
  f.flush();
  assert.equal(f.requests.length, 2);
});

test('RDP ignores invalid WebView sizes and preserves DPR, codec alignment and upper limits', () => {
  assert.equal(rdpDynamicSize({ width: 0, height: 0 }, true, 1.5), null);
  assert.equal(rdpDynamicSize({ width: NaN, height: 900 }, true, 1), null);
  assert.deepEqual(rdpDynamicSize({ width: 1707, height: 947 }, true, 1.5), {
    width: 2560, height: 1420, scaleFactor: 150,
  });
  assert.deepEqual(rdpDynamicSize({ width: 3840, height: 2160 }, true, 3), {
    width: 3840, height: 2160, scaleFactor: 200,
  });
});

test('opening on a fractional-DPI display agrees with restore, and hidden starts use configured pixels once', () => {
  const input = {
    viewport: { width: 1706.65625, height: 946.65625 },
    configured: { width: 1920, height: 1080 },
    fixed: false,
    preset: null,
    highDpi: true,
    devicePixelRatio: 1.5,
  };
  const opened = rdpInitialSize(input);
  assert.deepEqual(opened, { width: 2560, height: 1420, scaleFactor: 150 });
  assert.deepEqual(opened, rdpDynamicSize(input.viewport, true, 1.5));
  for (const viewport of [null, { width: 0, height: 0 }]) {
    assert.deepEqual(rdpInitialSize({ ...input, viewport }), { width: 1920, height: 1080, scaleFactor: 150 });
  }
  assert.deepEqual(rdpInitialSize({ ...input, fixed: true, configured: { width: 480, height: 360 } }), {
    width: 480, height: 360, scaleFactor: 100,
  });
  assert.deepEqual(rdpInitialSize({ ...input, preset: { width: 1366, height: 768 } }), {
    width: 1366, height: 768, scaleFactor: 150,
  });
});

test('minimize cancels pending resize even when hidden and viewport events arrive out of order', (t) => {
  const f = fixture(t);
  f.viewport(0, 0);
  f.flush();
  f.viewport(158, 12);
  f.flush();
  f.viewport(1024, 768);
  f.setHidden(true);
  f.flush();
  f.viewport(1280, 720);
  f.focus();
  f.flush();
  assert.deepEqual(f.requests, []);
  f.setHidden(false);
  f.focus();
  f.flush();
  assert.deepEqual(f.requests, [[1920, 1080, 150]]);
});

test('restoring the same viewport detects a shrunken framebuffer without a WASM resize callback', async (t) => {
  const f = fixture(t);
  f.flush();
  f.setHidden(true);
  await f.frame(320, 240);
  f.flush();
  assert.deepEqual(f.confirmations, [[320, 240]]);
  assert.deepEqual(f.requests, []);
  f.setHidden(false);
  f.flush();
  assert.deepEqual(f.requests, [[2560, 1420, 150]]);
  await f.frame(2560, 1420);
  f.flush();
  assert.deepEqual(f.confirmations, [[320, 240], [2560, 1420]]);
  assert.equal(f.requests.length, 1);
});

test('late resize acknowledgement after restore triggers correction without a resize feedback loop', async (t) => {
  const f = fixture(t);
  f.viewport(1280, 720);
  f.flush();
  f.viewport(1707, 947);
  f.flush();
  await f.frame(1920, 1080);
  f.flush();
  await f.frame(2400, 1300); // Server chose a different supported size.
  f.flush();
  assert.deepEqual(f.requests, [[1920, 1080, 150], [2560, 1420, 150]]);
  assert.deepEqual(f.confirmations, [[1920, 1080], [2400, 1300]]);
});

test('fixed or background tabs still report actual pixels, and reactivation works without a layout event', async (t) => {
  const f = fixture(t);
  f.setActive(false);
  await f.frame(1920, 1080);
  await f.frame(1920, 1080);
  f.focus();
  f.flush();
  assert.deepEqual(f.requests, []);
  assert.deepEqual(f.confirmations, [[1920, 1080]]);
  f.setActive(true);
  f.flush();
  assert.deepEqual(f.requests, [[2560, 1420, 150]]);
});

test('display-control readiness retries the latest viewport and teardown cancels pending observations', async (t) => {
  const f = fixture(t);
  f.viewport(1024, 768);
  f.viewport(1280, 720);
  f.setHighDpi(false);
  f.flush();
  f.observer.refresh();
  f.flush();
  assert.deepEqual(f.requests, [[1280, 720, 100], [1280, 720, 100]]);
  f.viewport(1440, 900);
  f.observer.dispose();
  await f.frame(1280, 720);
  f.focus();
  f.setHidden(false);
  f.flush();
  assert.deepEqual(f.confirmations, []);
  assert.equal(f.requests.length, 2);
});
