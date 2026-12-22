import assert from 'node:assert/strict';
import test, { type TestContext } from 'node:test';
import { JSDOM } from 'jsdom';
import { observeLocalDisplays, observeRdpDisplay, rdpDynamicSize, rdpInitialSize, rdpNativeCanvasSize } from './rdpDisplay';

test('monitor updates ignore stale enumeration after unplug, minimize and unmount', async t => {
  const dom = new JSDOM('', { pretendToBeVisual: true });
  const win = dom.window;
  const timers = new Map<number, () => void>();
  let id = 0;
  Object.defineProperty(win, 'setTimeout', { value: (fn: () => void) => {
    timers.set(++id, fn);
    return id;
  } });
  Object.defineProperty(win, 'clearTimeout', { value: (key: number) => timers.delete(key) });
  const flush = () => {
    for (const [key, fn] of [...timers]) if (timers.delete(key)) fn();
  };
  const monitor = { id: 1, width: 1920, height: 1080, left: 0, top: 0, isPrimary: true, scaleFactor: 1 };
  const pending: Array<(displays: typeof monitor[]) => void> = [];
  const observed: number[] = [];
  const dispose = observeLocalDisplays(win as unknown as Window, true,
    () => new Promise(resolve => pending.push(resolve)), displays => observed.push(displays.length));
  t.after(() => { dispose(); win.close(); });
  win.dispatchEvent(new win.Event('focus'));
  flush();
  pending[1]([monitor]);
  await Promise.resolve();
  pending[0]([monitor, { ...monitor, id: 2 }]);
  await Promise.resolve();
  flush();
  pending[2]([monitor]);
  await Promise.resolve();
  assert.deepEqual(observed, [1]);
  flush();
  pending[3]([monitor, { ...monitor, id: 2 }]);
  await Promise.resolve();
  assert.deepEqual(observed, [1, 2]);
  Object.defineProperty(win.document, 'hidden', { configurable: true, value: true });
  win.document.dispatchEvent(new win.Event('visibilitychange'));
  assert.equal(timers.size, 0);
  Object.defineProperty(win.document, 'hidden', { configurable: true, value: false });
  win.document.dispatchEvent(new win.Event('visibilitychange'));
  flush();
  dispose();
  pending[4]([monitor]);
  await Promise.resolve();
  assert.deepEqual(observed, [1, 2]);
  assert.equal(timers.size, 0);
});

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
  const timers = new Map<number, { fn: () => void; delay: number }>();
  let nextTimer = 0;
  Object.defineProperty(win, 'setTimeout', { value: (fn: () => void, delay: number) => {
    timers.set(++nextTimer, { fn, delay });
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
    flush(ms = 200) {
      for (const [id, { fn, delay }] of [...timers]) {
        if (delay <= ms && timers.delete(id)) fn();
      }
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
  assert.equal(f.requests.length, 1);
  f.flush(2500); // the hidden desktop did not acknowledge the first request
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
    width: 3840, height: 2160, scaleFactor: 100,
  });
  assert.deepEqual(rdpDynamicSize({ width: 1080, height: 1920 }, true, 2), {
    width: 2160, height: 3840, scaleFactor: 200,
  });
});

test('RDP keeps native pixel mapping at laptop scaling and leaves the odd alignment pixel unused', () => {
  for (const dpr of [1, 1.25, 1.5, 1.75, 2, 2.25, 2.5]) {
    const viewport = { width: 1281, height: 801, dpr };
    const frame = rdpDynamicSize(viewport, true, dpr)!;
    assert.equal(frame.scaleFactor, dpr * 100);
    const size = rdpNativeCanvasSize('dynamic', frame, viewport)!;
    assert.equal(Math.round(size.width * dpr), frame.width);
    assert.equal(Math.round(size.height * dpr), frame.height);
  }
  const viewport = { width: 1707, height: 947, dpr: 1.5 };
  const frame = { width: 2560, height: 1420 };
  assert.deepEqual(rdpNativeCanvasSize('dynamic', frame, viewport), { width: 2560 / 1.5, height: 1420 / 1.5 });
});

test('actual size uses physical pixels while fit and stretch retain scaling for mismatched desktops', () => {
  const frame = { width: 1920, height: 1080 };
  const viewport = { width: 1000, height: 600, dpr: 1.5 };
  assert.deepEqual(rdpNativeCanvasSize('actual', frame, viewport), { width: 1280, height: 720 });
  assert.equal(rdpNativeCanvasSize('fit', frame, viewport), null);
  assert.equal(rdpNativeCanvasSize('dynamic', frame, viewport), null);
  assert.equal(rdpNativeCanvasSize('stretch', frame, { ...frame, dpr: 1 }), null);
  assert.deepEqual(rdpDynamicSize({ width: 1920, height: 1200 }, true, 2), {
    width: 3456, height: 2160, scaleFactor: 180,
  });
});

test('a small change in viewport size is negotiated once even when the server rounds its reply', async (t) => {
  const f = fixture(t);
  f.flush();
  f.viewport(1704, 947);
  f.flush();
  assert.deepEqual(f.requests, [[2556, 1420, 150]]);
  await f.frame(2552, 1420);
  f.flush();
  assert.equal(f.requests.length, 1);
  assert.deepEqual(rdpNativeCanvasSize('dynamic', { width: 2552, height: 1420 }, {
    width: 1704, height: 947, dpr: 1.5,
  }), { width: 2552 / 1.5, height: 1420 / 1.5 });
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

test('focus and window changes wait for reactivation, then use only the latest viewport', async t => {
  const f = fixture(t);
  f.viewport(480, 828);
  f.flush();
  f.focus();
  f.flush();
  f.viewport(390, 828);
  f.flush();
  f.viewport(1400, 828);
  f.flush();
  f.viewport(1707, 1067);
  f.flush();
  assert.deepEqual(f.requests, [[720, 1242, 150]]);
  await f.frame(720, 1242);
  f.flush();
  assert.deepEqual(f.requests, [[720, 1242, 150], [2560, 1600, 150]]);
  await f.frame(2560, 1600);
  f.flush(3000);
  assert.equal(f.requests.length, 2);
});

test('channel readiness retries a pre-capabilities request only when no framebuffer arrived', async t => {
  const f = fixture(t);
  f.viewport(1280, 720);
  f.flush();
  f.observer.controlReady();
  f.flush();
  assert.equal(f.requests.length, 1);
  f.flush(2500);
  f.flush();
  assert.equal(f.requests.length, 2);
  f.observer.controlReady();
  await f.frame(1920, 1080);
  f.flush(3000);
  f.flush();
  assert.equal(f.requests.length, 2);
});

test('a scale-only request missed before channel readiness is replayed once even when readiness is late', t => {
  for (const afterTimeout of [false, true]) {
    const f = fixture(t);
    f.viewport(2560, 1420);
    f.scale(1);
    f.flush();
    if (afterTimeout) {
      f.flush(2500);
      f.flush();
      f.focus();
      f.flush();
    }
    assert.deepEqual(f.requests, [[2560, 1420, 100]]);
    f.observer.controlReady();
    f.flush(2500);
    f.flush();
    f.observer.controlReady(); // repeated capabilities must not re-arm the retry
    f.flush(2500);
    f.flush();
    f.focus();
    f.flush();
    assert.deepEqual(f.requests, [[2560, 1420, 100], [2560, 1420, 100]]);
  }
});

test('unacknowledged display requests time out without a retry loop and teardown cancels pending observations', async (t) => {
  const f = fixture(t);
  f.viewport(1024, 768);
  f.viewport(1280, 720);
  f.setHighDpi(false);
  f.flush();
  f.observer.refresh();
  f.flush();
  f.flush(2500);
  f.flush();
  assert.deepEqual(f.requests, [[1280, 720, 100]]);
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
