import assert from 'node:assert/strict';
import test, { type TestContext } from 'node:test';
import React from 'react';
import type { VncScreen, VncViewport } from '../../domain/vncDisplays';
import { executeRemoteDesktopActions, registerRemoteDesktopController } from '../../infrastructure/remoteDesktop/remoteDesktopControlRegistry';
import { HostRemoteDesktopIndicators } from '../host/HostRemoteDesktopIndicators';
import { createDomRenderer, dispatchDomEvent, installDomEnvironment, runWithAct } from '../test-support/renderReactDom';
import { TooltipProvider } from '../ui/tooltip';
import type { RemoteDesktopCanvasHandle } from './remoteDesktopHelpers';
import { VncCanvasView, type VncCanvasViewProps } from './VncCanvasView';
import { decodeVncScreens, VncFramebuffer, VncRefreshCoverage } from './VncCanvasViewFramebuffer';

const left = { id: 1, x: 0, y: 0, width: 3840, height: 2160 };
const right = { ...left, id: 2, x: 3840 };
const layout = { width: 7680, height: 2160, screens: [left, right] };

test('VNC screen layout rejects stale, duplicate and out-of-bounds screens', () => {
  assert.deepEqual(decodeVncScreens(layout, 7680, 2160), layout.screens);
  assert.equal(decodeVncScreens(layout, 3840, 2160), null);
  for (const invalid of [{ id: 1 }, { primary: 'yes' }, { x: -1 }, { y: 1 }, { width: 0 }, { height: 1.5 }]) {
    assert.equal(decodeVncScreens({ ...layout, screens: [left, { ...right, ...invalid }] }, 7680, 2160), null);
  }
  assert.deepEqual(decodeVncScreens({ ...layout, screens: [] }, 7680, 2160), []);
});

test('VNC keeps offscreen pixels for cross-monitor copies and reuses the full framebuffer', () => {
  const env = installDomEnvironment();
  try {
    const canvas = env.document.createElement('canvas');
    const draws: unknown[][] = [];
    const targets: HTMLCanvasElement[] = [];
    Object.defineProperty(env.window.HTMLCanvasElement.prototype, 'getContext', {
      value(this: HTMLCanvasElement) {
        targets.push(this);
        const draw = (...args: unknown[]) => draws.push([this === canvas ? 'visible' : 'full', ...args]);
        return { drawImage: draw, putImageData: draw };
      },
    });
    const fb = new VncFramebuffer(canvas);
    fb.select(7680, 2160);
    fb.select(7680, 2160, right);
    const backing = targets[1];
    assert.deepEqual(draws, [
      ['full', canvas, 0, 0],
      ['visible', backing, 3840, 0, 3840, 2160, 0, 0, 3840, 2160],
    ]);
    const patch = { width: 10, height: 20 } as ImageData;
    const image = {} as ImageBitmap;
    draws.length = 0;
    fb.raw(patch, 45, 50);
    fb.jpeg(image, 3830, 100, 30, 50);
    fb.copy(45, 50, 3850, 30, 10, 20);
    assert.deepEqual(draws, [
      ['full', patch, 45, 50],
      ['full', image, 3830, 100, 30, 50],
      ['visible', image, -10, 100, 30, 50],
      ['visible', backing, 45, 50, 10, 20, 10, 30, 10, 20],
      ['full', backing, 45, 50, 10, 20, 3850, 30, 10, 20],
    ]);
    fb.select(7680, 2160, left);
    assert.equal(fb.select(7680, 2160, { ...left }), false);
    assert.equal(targets.length, 2);
    fb.select(7680, 2160);
    assert.equal(canvas.width, 7680);
    assert.equal(backing.width, 0);
  } finally {
    env.cleanup();
  }
});

async function mountVnc(t: TestContext, launcher?: React.ReactNode) {
  const env = installDomEnvironment();
  const renderer = await createDomRenderer(env.document);
  const handle = React.createRef<RemoteDesktopCanvasHandle>();
  const previousWebSocket = globalThis.WebSocket;
  t.after(async () => {
    await renderer.unmount();
    globalThis.WebSocket = previousWebSocket;
    env.cleanup();
  });
  const sockets: Socket[] = [];
  const sent: Uint8Array[] = [];
  const layouts: VncScreen[][] = [];
  class Socket {
    static OPEN = 1;
    readyState = Socket.OPEN;
    onmessage?: (event: { data: ArrayBuffer }) => void;
    onclose?: (event: { reason: string }) => void;
    constructor() { sockets.push(this); }
    send(frame: Uint8Array) { sent.push(frame); }
    close() { this.readyState = 3; }
    receive(opcode: number, payload: unknown) {
      const json = new TextEncoder().encode(JSON.stringify(payload));
      this.onmessage?.({ data: new Uint8Array([opcode, ...json]).buffer });
    }
    rect(opcode: number, x: number, y: number, width: number, height: number) {
      const data = new ArrayBuffer(9 + (opcode === 0x02 ? width * height * 4 : 4));
      const view = new DataView(data);
      view.setUint8(0, opcode);
      [x, y, width, height].forEach((value, index) => view.setUint16(1 + index * 2, value));
      this.onmessage?.({ data });
    }
  }
  Object.defineProperty(globalThis, 'WebSocket', { configurable: true, writable: true, value: Socket });
  Object.defineProperty(env.window.HTMLCanvasElement.prototype, 'getContext', {
    value: () => ({ drawImage() {}, clearRect() {}, putImageData() {} }),
  });
  Object.defineProperty(env.window.HTMLCanvasElement.prototype, 'captureStream', {
    value: () => ({ getTracks: () => [] }),
  });
  const render = (viewport: VncViewport | null, visible = true,
    overrides?: Partial<Pick<VncCanvasViewProps, 'clipboardSyncEnabled' | 'viewOnly' | 'isFocused' | 'officeKeys' | 'wsUrl'>>) => renderer.render(
    <>{launcher}<VncCanvasView
      ref={handle} wsUrl="ws://127.0.0.1:9999/test" isVisible={visible} displayMode="fit" viewport={viewport}
      viewOnly={false} clipboardSyncEnabled={false} showRemoteCursor keyboardGrabActive={false}
      onRequestReleaseGrab={() => {}} onConnected={() => {}} onDesktopResize={() => {}}
      onScreensChange={(screens) => layouts.push(screens)} onError={() => {}} onDisconnected={() => {}}
      {...overrides}
    /></>,
  );
  const pointers = () => sent.filter((f) => f[0] === 0x10).map((f) => [
    f[1] * 256 + f[2], f[3] * 256 + f[4], f[5],
  ]);
  await render(null);
  await runWithAct(async () => {
    await new Promise((resolve) => env.window.setTimeout(resolve, 0));
    sockets[0].receive(0x01, { width: 7680, height: 2160, supports: { extendedDesktopSize: true } });
    sockets[0].receive(0x0d, layout);
  });
  assert.deepEqual(layouts.at(-1), layout.screens);
  const canvas = env.document.querySelector('canvas')!;
  canvas.getBoundingClientRect = () => new env.window.DOMRect(100, 50, 960, 540);
  return { env, canvas, sent, pointers, handle, sockets, render };
}

test('VNC never forwards the tail of a companion badge click, including a WebView2 click count reset', async t => {
  const connections: string[] = [];
  const { env, canvas, pointers } = await mountVnc(t, (
    <TooltipProvider>
      <div onClick={() => connections.push('ssh')}>
        <HostRemoteDesktopIndicators
          host={{ id: 'dual', label: 'Dual', hostname: 'dual.example.com', username: 'user', port: 22,
            os: 'linux', protocol: 'ssh', tags: [], vncConfig: { enabled: true } }}
          onConnectRemoteDesktop={(_, protocol) => connections.push(protocol)}
        />
      </div>
    </TooltipProvider>
  ));
  Object.defineProperty(env.window, 'netcatty', { value: { doubleClickMetrics: [840, 4, 4] } });
  const origin = env.document.querySelector('button')!;
  const mouse = (target: Element, type: string, detail: number, time: number, x: number) => {
    const ev = new env.window.MouseEvent(type, { detail, bubbles: true, cancelable: true, clientX: x, clientY: 221 });
    Object.defineProperty(ev, 'timeStamp', { value: time });
    return dispatchDomEvent(target, ev);
  };
  const open = (detail = 1) => mouse(origin, 'click', detail, 100, 410);
  const press = async (detail: number, time: number, x: number) => {
    for (const type of ['pointerdown', 'mousedown', 'pointerup', 'mouseup']) {
      await mouse(canvas, type, type.startsWith('pointer') ? 0 : detail, time, x);
    }
  };
  const masks = () => pointers().map(p => p[2]);
  await open();
  assert.deepEqual(connections, ['vnc']);
  await press(2, 141, 410);
  await open();
  await press(1, 830, 411);
  assert.deepEqual(masks(), []);
  await open();
  await press(1, 153, 580); // Different target immediately after connecting.
  await press(2, 169, 580); // Ordinary double-click within the same desktop.
  assert.deepEqual(masks(), [1, 0, 1, 0]);
  await open();
  await press(1, 941, 410); // Same point, outside the user's double-click interval.
  await open(0); // Keyboard activation.
  await press(1, 199, 410);
  assert.deepEqual(masks(), [1, 0, 1, 0, 1, 0, 1, 0]);
});

test('VNC toolbar dismissal reaches the document, with no pointer packet until the next press', async t => {
  const { env, canvas, pointers } = await mountVnc(t);
  const bar = env.document.createElement('div');
  bar.setAttribute('data-desktop-toolbar', '');
  const trigger = bar.appendChild(env.document.createElement('button'));
  env.document.body.append(bar);
  const press = async (button: number) => {
    for (const type of ['pointerdown', 'mousedown', 'pointerup', 'mouseup']) {
      await dispatchDomEvent(canvas, new env.window.MouseEvent(type, {
        button, bubbles: true, cancelable: true, clientX: 552, clientY: 310,
      }));
    }
  };
  for (const button of [0, 2]) {
    trigger.setAttribute('aria-expanded', 'true');
    // Emulate Radix closing its portal before a compatibility mousedown.
    env.document.addEventListener('pointerdown', () => trigger.setAttribute('aria-expanded', 'false'), { once: true });
    await press(button);
    assert.equal(trigger.getAttribute('aria-expanded'), 'false');
    assert.deepEqual(pointers(), []);
  }
  await press(0);
  assert.deepEqual(pointers().map(p => p[2]), [1, 0]);
});

test('VNC uses absolute viewport refreshes when the bridge advertises region support', async t => {
  const { sent, sockets, render } = await mountVnc(t);
  await runWithAct(() => sockets[0].receive(0x01, { width: 7680, height: 2160, viewportUpdates: true }));
  await render(right);
  assert.deepEqual([...sent.at(-1)!], [0x1a, 15, 0, 0, 0, 15, 0, 8, 112]);
  await render(null);
  assert.deepEqual([...sent.at(-1)!], [0x1a, 0, 0, 0, 0, 30, 0, 8, 112]);
});

test('Mac office shortcuts translate left Ctrl only and release Command', async t => {
  const { env, canvas, sent, render } = await mountVnc(t);
  await render(null, true, { officeKeys: 'CV' });
  const key = (code: string, key: string, type = 'keydown') => dispatchDomEvent(canvas, new env.window.KeyboardEvent(type,
    { code, key, ctrlKey: true, bubbles: true, cancelable: true }));
  const symbols = () => sent.filter(v => v[0] === 0x11).map(v => [new DataView(v.buffer as ArrayBuffer).getUint32(1), v[5]]);
  await key('ControlLeft', 'Control');
  await key('KeyC', 'c');
  await key('ControlLeft', 'Control', 'keyup');
  assert.deepEqual(symbols(), [[65507,1],[65507,0],[65515,1],[99,1],[99,0],[65515,0],[65507,1],[65507,0]]);
  sent.length = 0;
  await key('ControlRight', 'Control');
  await key('KeyC', 'c');
  assert.deepEqual(symbols(), [[65508,1],[99,1]]);
});

test('VNC anchors local input at the click, preserves preedit and consumes WebKit confirmation keys', async t => {
  const { env, sent, canvas } = await mountVnc(t);
  const ime = env.document.querySelector('textarea')!;
  const pane = canvas.parentElement!;
  Object.defineProperties(pane, { clientWidth: { value: 960 }, clientHeight: { value: 540 } });
  pane.getBoundingClientRect = () => new env.window.DOMRect(100, 50, 960, 540);
  for (const type of ['mousedown', 'mouseup']) {
    await dispatchDomEvent(canvas, new env.window.MouseEvent(type, {
      bubbles: true, cancelable: true, clientX: 420, clientY: 210, button: 0,
    }));
  }
  assert.equal(env.document.activeElement, ime);
  assert.equal(ime.style.left, '320px');
  assert.equal(ime.style.top, '176px');
  const keys = () => sent.filter(v => v[0] === 0x11 || v[0] === 0x15);
  sent.length = 0;
  await dispatchDomEvent(ime, new env.window.CompositionEvent('compositionstart', { bubbles: true }));
  ime.value = 'ni';
  await dispatchDomEvent(ime, new env.window.InputEvent('input', {
    inputType: 'insertCompositionText', data: 'ni', bubbles: true,
  }));
  assert.equal(ime.value, 'ni');
  assert.equal(ime.dataset.composing, 'true');
  await dispatchDomEvent(ime, new env.window.KeyboardEvent('keydown', { key: ' ', code: 'Space', bubbles: true }));
  assert.equal(keys().length, 0);
  await dispatchDomEvent(ime, new env.window.CompositionEvent('compositionend', { data: '你', bubbles: true }));
  assert.equal(ime.dataset.composing, undefined);
  assert.equal(ime.value, '');
  assert.equal(keys().length, 2);
  const confirm = new env.window.KeyboardEvent('keydown', { key: 'Enter', code: 'Enter', bubbles: true });
  Object.defineProperty(confirm, 'keyCode', { value: 229 });
  await dispatchDomEvent(ime, confirm);
  assert.equal(keys().length, 2);
  ime.value = 'a';
  await dispatchDomEvent(ime, new env.window.InputEvent('input', { inputType: 'insertText', data: 'a', bubbles: true }));
  assert.equal(keys().length, 4);
});

test('VNC commits Chinese once, ignores input in view-only mode and isolates clipboard events', async t => {
  const { env, sockets, sent, render } = await mountVnc(t);
  const ime = env.document.querySelector('textarea')!;
  const commit = () => dispatchDomEvent(ime, new env.window.CompositionEvent('compositionend', {
    bubbles: true, data: '办公',
  }));
  await runWithAct(() => ime.focus());
  await commit();
  const symbols = () => sent.filter(v => v[0] === 0x11).map(v => [new DataView(v.buffer as ArrayBuffer).getUint32(1), v[5]]);
  assert.deepEqual(symbols(), [...'办公'].flatMap(c => [1, 0].map(d => [0x1000000 + c.charCodeAt(0), d])));
  sent.length = 0;
  for (const [visible, focused] of [[false, true], [true, false]]) {
    await render(null, visible, { isFocused: focused });
    await commit();
    assert.deepEqual(symbols(), []);
  }
  await render(null, true, { viewOnly: true });
  await commit();
  assert.deepEqual(symbols(), []);
  const writes: string[] = [];
  Object.defineProperty(env.window.navigator, 'clipboard', { value: {
    writeText: async (value: string) => { writes.push(value); },
  } });
  const incoming = () => runWithAct(() => sockets[0].onmessage?.({
    data: new Uint8Array([0x07, ...new TextEncoder().encode('办公')]).buffer,
  }));
  for (const [visible, focused] of [[false, true], [true, false], [true, true]]) {
    await render(null, visible, { clipboardSyncEnabled: true, isFocused: focused });
    await incoming();
  }
  assert.deepEqual(writes, ['办公']);
});

test('macOS VNC reads only for the focused session and discards a pending sync when disabled', async t => {
  const { env, sent, render, handle } = await mountVnc(t);
  let nativeReads = 0;
  let browserReads = 0;
  let read = async () => 'local';
  Object.defineProperty(env.window, 'netcatty', { value: {
    readClipboardText: () => { throw new Error('local-only paste'); },
    readClipboardForSync: async (image: boolean) => {
      assert.equal(image, false);
      nativeReads++;
      return { text: await read(), pngBytes: null };
    },
  } });
  Object.defineProperty(env.document, 'hidden', { value: false });
  Object.defineProperty(env.window.navigator, 'platform', { value: 'MacIntel' });
  Object.defineProperty(env.window.navigator, 'clipboard', { value: {
    readText: async () => { browserReads++; return 'browser'; },
  } });
  const focusWindow = () => dispatchDomEvent(env.window, new env.window.Event('focus'));
  const clipboard = () => sent.filter(frame => frame[0] === 0x14)
    .map(frame => new TextDecoder().decode(frame.subarray(1)));
  const enabled = { clipboardSyncEnabled: true };
  await runWithAct(() => env.document.querySelector('textarea')!.focus());
  await focusWindow();
  await render(null, true, { ...enabled, isFocused: false });
  await focusWindow();
  await render(null, true, { ...enabled, viewOnly: true });
  await focusWindow();
  assert.equal(nativeReads, 0);
  await render(null, true, enabled);
  await focusWindow();
  assert.equal(nativeReads, 1);
  assert.deepEqual(clipboard(), ['local']);
  let finish!: (value: string) => void;
  read = () => new Promise(resolve => { finish = resolve; });
  await focusWindow();
  assert.equal(nativeReads, 2);
  const finishFirst = finish;
  await focusWindow();
  finish('new');
  await new Promise(resolve => setImmediate(resolve));
  finishFirst('old');
  await new Promise(resolve => setImmediate(resolve));
  assert.deepEqual(clipboard(), ['local', 'new']);
  await focusWindow();
  await render(null);
  await render(null, true, enabled);
  finish('late');
  await new Promise(resolve => setImmediate(resolve));
  assert.deepEqual(clipboard(), ['local', 'new']);
  assert.equal(browserReads, 0);
  const push = () => handle.current!.syncClipboardNow!();
  read = async () => '';
  assert.equal(await push(), 'empty');
  read = async () => 'manual';
  assert.equal(await push(), 'sent');
  assert.deepEqual(clipboard(), ['local', 'new', 'manual']);
  await render(null, false);
  assert.equal(await push(), 'cancelled');
});

test('a late VNC copy after MCP input cannot overwrite the local clipboard', async t => {
  const { env, sockets, render, canvas, handle } = await mountVnc(t);
  const writes: string[] = [];
  Object.defineProperty(env.window, 'netcatty', { value: {
    readClipboardText: async () => '',
    writeClipboardText: async (value: string) => { writes.push(value); return true; },
  } });
  Object.defineProperty(env.document, 'hidden', { value: false });
  await render(null, true, { clipboardSyncEnabled: true });
  await runWithAct(() => env.document.querySelector('textarea')!.focus());
  const incoming = (text: string) => runWithAct(() => sockets[0].onmessage?.({
    data: new Uint8Array([0x07, ...new TextEncoder().encode(text)]).buffer,
  }));
  await incoming('manual');
  await handle.current!.performAiAction!({ type: 'key', key: 'Ctrl+C' });
  await incoming('automation');
  assert.deepEqual(writes, ['manual']);
  await dispatchDomEvent(canvas, new env.window.MouseEvent('mousedown', { bubbles: true, buttons: 1 }));
  await dispatchDomEvent(canvas, new env.window.MouseEvent('mouseup', { bubbles: true, buttons: 0 }));
  await incoming('resumed');
  assert.deepEqual(writes, ['manual', 'resumed']);
});

function holdRemoteDelays(env: ReturnType<typeof installDomEnvironment>) {
  const pending: Array<{ ms: number; resume: () => void }> = [];
  const delayInput = (ms: number) => new Promise<void>(resume => pending.push({ ms, resume }));
  Object.defineProperty(env.window, 'netcatty', { value: { remoteDesktop: { delayInput } } });
  return async (ms: number) => {
    await new Promise(resolve => setImmediate(resolve));
    const next = pending.shift();
    assert.ok(next);
    assert.equal(next.ms, ms);
    return next.resume;
  };
}

test('a VNC MCP run releases its chord before the next run presses it on the same socket', async t => {
  const { env, sent, handle } = await mountVnc(t);
  const next = holdRemoteDelays(env);
  const sessionId = 'vnc-takeover';
  t.after(registerRemoteDesktopController(sessionId, {
    getState: () => ({ connected: true, viewOnly: false, protocol: 'vnc', desktopWidth: 7680, desktopHeight: 2160 }),
    performAction: (action, options) => handle.current!.performAiAction!(action, options),
    releaseAllInputs: () => handle.current!.releaseAllInputs(),
  }));
  const run = () => executeRemoteDesktopActions(sessionId, [{ type: 'key', key: 'Ctrl+C' }], {
    chatSessionId: '__external_mcp__',
  });
  const keys = () => sent.filter(f => f[0] === 0x11).map(f => [new DataView(f.buffer).getUint32(1), f[5]]);
  const down = [[0xffe3, 1], [99, 1]];
  const up = [[99, 0], [0xffe3, 0]];
  const first = run();
  const resumeFirst = await next(20);
  const second = run();
  assert.deepEqual(keys(), [...down, ...up, ...down]);
  const resumeSecond = await next(20);
  resumeFirst();
  assert.equal((await first).ok, false);
  assert.deepEqual(keys(), [...down, ...up, ...down]);
  resumeSecond();
  assert.equal((await second).ok, true);
  assert.deepEqual(keys(), [...down, ...up, ...down, ...up]);
});

test('VNC releases a drag synchronously at its last position and cannot reset a later physical drag', async t => {
  const { env, canvas, pointers, handle, render } = await mountVnc(t);
  const next = holdRemoteDelays(env);
  const drag = handle.current!.performAiAction!({
    type: 'drag', fromX: 0, fromY: 0, toX: 800, toY: 800, steps: 6,
  });
  (await next(20))();
  (await next(16))();
  const late = await next(16);
  const [x, y, mask] = pointers().at(-1)!;
  assert.ok(x > 0 && y > 0 && mask === 1);
  await dispatchDomEvent(canvas, new env.window.MouseEvent('mousemove', { bubbles: true, clientX: 300, clientY: 200 }));
  await dispatchDomEvent(env.window, new env.window.Event('blur'));
  await render(null, false);
  await render(null, true);
  assert.deepEqual(pointers().at(-1), [x, y, 1]);
  handle.current!.releaseAllInputs();
  handle.current!.releaseAllInputs();
  assert.deepEqual(pointers().at(-1), [x, y, 0]);
  const mouse = (type: string, buttons: number) => dispatchDomEvent(canvas, new env.window.MouseEvent(type, {
    bubbles: true, clientX: 580, clientY: 320, buttons,
  }));
  await mouse('mousedown', 1);
  late();
  await drag;
  assert.deepEqual(pointers().map(frame => frame[2]), [0, 1, 1, 0, 1]);
  await mouse('mouseup', 0);
  assert.deepEqual(pointers().at(-1), [3840, 1080, 0]);
});

test('aborting a VNC modified double click releases the button and modifier before local takeover', async t => {
  const { env, canvas, sent, handle } = await mountVnc(t);
  const next = holdRemoteDelays(env);
  const abort = new AbortController();
  const click = handle.current!.performAiAction!({
    type: 'click', x: 0, y: 0, clickCount: 2, modifiers: ['shift'],
  }, { signal: abort.signal });
  const resume = await next(24);
  const input = () => sent.filter(f => f[0] === 0x11 || f[0] === 0x10).map(f => [f[0], f[5]]);
  abort.abort();
  const released = [[0x10, 0], [0x11, 1], [0x10, 1], [0x10, 0], [0x11, 0]];
  assert.deepEqual(input(), released);
  const key = (type: string) => dispatchDomEvent(canvas, new env.window.KeyboardEvent(type, {
    key: 'Shift', code: 'ShiftLeft', bubbles: true,
  }));
  await key('keydown');
  resume();
  await click;
  assert.deepEqual(input(), [...released, [0x11, 1]]);
  await key('keyup');
  assert.deepEqual(input(), [...released, [0x11, 1], [0x11, 0]]);
});

test('a VNC chord cannot release keys on a replacement socket', async t => {
  const { env, sockets, sent, render, handle } = await mountVnc(t);
  const next = holdRemoteDelays(env);
  const ctrlC = () => handle.current!.performAiAction!({ type: 'key', key: 'Ctrl+C' });
  const keys = () => sent.filter(f => f[0] === 0x11).map(f => f[5]);
  const old = ctrlC();
  const late = await next(20);
  assert.deepEqual(keys(), [1, 1]);
  await render(null, true, { wsUrl: 'ws://127.0.0.1:9999/reconnected' });
  assert.deepEqual(keys(), [1, 1, 0, 0]);
  await new Promise(resolve => env.window.setTimeout(resolve, 0));
  assert.equal(sockets.length, 2);
  sent.length = 0;
  const current = ctrlC();
  const resume = await next(20);
  late();
  await old;
  assert.deepEqual(keys(), [1, 1]);
  resume();
  await current;
  assert.deepEqual(keys(), [1, 1, 0, 0]);
});

test('VNC refresh coverage requires every pixel even across word boundaries and overlapped tiles', () => {
  for (const width of [1, 7, 31, 32, 33, 64, 65, 800]) {
    const coverage = new VncRefreshCoverage({ x: 10, y: 8, width, height: 10 });
    coverage.paint(0, 0, width + 10, 13);
    coverage.paint(0, 14, width + 10, 4);
    coverage.paint(11, 11, width, 7);
    assert.equal(coverage.complete(), false);
    coverage.paint(10, 13, 1, 1);
    assert.equal(coverage.complete(), true);
  }
});

test('background VNC snapshots wait for a shared full refresh and discard disconnected frames', async t => {
  const { env, handle, sent, sockets, render } = await mountVnc(t);
  const original = globalThis.ImageData;
  Object.defineProperty(globalThis, 'ImageData', {
    configurable: true, writable: true,
    value: class {
      constructor(readonly data: Uint8ClampedArray, readonly width: number, readonly height: number) {}
    },
  });
  t.after(() => { globalThis.ImageData = original; });
  let snapshots = 0;
  Object.defineProperty(env.window.HTMLCanvasElement.prototype, 'toDataURL', {
    value: () => { snapshots++; return 'data:image/jpeg;base64,YQ=='; },
  });
  await render({ x: 100, y: 50, width: 131, height: 3 }, false);
  const start = sent.length;
  const first = handle.current!.captureFrame!();
  const second = handle.current!.captureFrame!();
  assert.deepEqual(sent.slice(start), [new Uint8Array([0x15, 0])]);
  assert.equal(snapshots, 0);
  // LibVNCServer sends ExtendedDesktopSize in its own update ahead of
  // the requested pixels. A queued incremental patch may arrive too.
  const socket = sockets[0];
  socket.receive(0x0d, layout);
  socket.receive(0x0b, {});
  await Promise.resolve();
  assert.equal(snapshots, 0);
  socket.rect(0x03, 100, 50, 131, 3);
  socket.rect(0x02, 0, 0, 10, 10);
  socket.rect(0x02, 100, 50, 130, 3);
  socket.rect(0x02, 100, 50, 130, 3);
  socket.receive(0x0b, {});
  await Promise.resolve();
  assert.equal(snapshots, 0);
  socket.rect(0x02, 230, 50, 5, 3);
  await Promise.resolve();
  assert.equal(snapshots, 0);
  socket.receive(0x0b, {});
  assert.equal((await first)?.base64Data, 'YQ==');
  assert.equal((await second)?.base64Data, 'YQ==');
  assert.deepEqual(sent.slice(start), [new Uint8Array([0x15, 0])]);
  const pending = handle.current!.captureFrame!();
  sockets[0].onclose?.({ reason: 'disconnected' });
  assert.equal(await pending, null);
  assert.equal(snapshots, 2);
});

test('background VNC snapshots ignore JPEG decodes started before the request and wait for the new paint', async t => {
  const { env, handle, sockets, render } = await mountVnc(t);
  const original = globalThis.createImageBitmap;
  const decodes: Array<() => void> = [];
  let closed = 0;
  Object.defineProperty(globalThis, 'createImageBitmap', {
    configurable: true, writable: true,
    value: () => new Promise(resolve => decodes.push(() => resolve({ close: () => { closed++; } }))),
  });
  t.after(() => { globalThis.createImageBitmap = original; });
  let captures = 0;
  Object.defineProperty(env.window.HTMLCanvasElement.prototype, 'toDataURL', {
    value: () => { captures++; return 'data:image/jpeg;base64,Yg=='; },
  });
  await render(null, false);
  const socket = sockets[0];
  socket.rect(0x04, 0, 0, layout.width, layout.height);
  const pending = handle.current!.captureFrame!();
  socket.receive(0x0b, {});
  socket.rect(0x04, 0, 0, layout.width, layout.height);
  socket.receive(0x0b, {});
  decodes[0]();
  await new Promise(resolve => setImmediate(resolve));
  assert.equal(closed, 1);
  assert.equal(captures, 0);
  decodes[1]();
  assert.equal((await pending)?.base64Data, 'Yg==');
  assert.equal(closed, 2);
  assert.equal(captures, 1);
});

test('switching VNC screens projects input, cancels drags and keeps one connection without resizing the server', async t => {
  const { env, canvas, sent, pointers, handle, sockets, render } = await mountVnc(t);
  handle.current?.resizeToPreset?.(800, 600);
  await render(right);
  assert.equal(canvas.dataset.vncViewport, '3840,0,3840,2160');
  assert.deepEqual([canvas.width, canvas.height], [3840, 2160]);
  // The recorder must see the selected 16:9 source, not the 32:9 backing store.
  const recording = handle.current?.createRecordingCapture?.(10);
  assert.ok(recording);
  try {
    assert.deepEqual([recording.width, recording.height], [1920, 1080]);
  } finally {
    recording.dispose();
  }
  const mouse = { bubbles: true, cancelable: true, clientX: 580, clientY: 320 };
  await dispatchDomEvent(canvas, new env.window.WheelEvent('wheel', { ...mouse, deltaY: 1, deltaMode: 1 }));
  assert.deepEqual(pointers().slice(-2), [[5760, 1080, 16], [5760, 1080, 0]]);
  await dispatchDomEvent(canvas, new env.window.MouseEvent('mousedown', { ...mouse, buttons: 1 }));
  assert.deepEqual(pointers().at(-1), [5760, 1080, 1]);
  assert.equal(handle.current?.isLocalInputHeld?.(), true);
  await render(left);
  assert.deepEqual(pointers().at(-1), [5760, 1080, 0]);
  assert.equal(handle.current?.isLocalInputHeld?.(), false);
  await render(right);
  await handle.current?.performAiAction?.({ type: 'move', x: 1000, y: 1000 });
  assert.deepEqual(pointers().at(-1), [7679, 2159, 0]);
  await render({ x: 256, y: 960, width: 1920, height: 1200 });
  await dispatchDomEvent(canvas, new env.window.MouseEvent('mousedown', { ...mouse, buttons: 1 }));
  assert.deepEqual(pointers().at(-1), [1216, 1560, 1]);
  await render(right);
  assert.deepEqual(pointers().at(-1), [1216, 1560, 0]);
  await runWithAct(() => sockets[0].receive(0x0d, { ...layout, screens: [] }));
  handle.current?.resizeToPreset?.(800, 600);
  assert.equal(sent.some((f) => f[0] === 0x13), false);
  await render(null);
  assert.equal(canvas.width, 7680);
  handle.current?.resizeToPreset?.(800, 600);
  assert.equal(sent.at(-1)?.[0], 0x13);
  assert.equal(sockets.length, 1);
  assert.equal(sockets[0].readyState, WebSocket.OPEN);
});

test('VNC maps a drag against the restored window before ResizeObserver fires', async t => {
  const { env, canvas, pointers, render } = await mountVnc(t);
  await render(right);
  const mouse = (type: string, x: number, y: number, buttons: number) =>
    dispatchDomEvent(canvas, new env.window.MouseEvent(type, {
      bubbles: true, cancelable: true, clientX: x, clientY: y, buttons,
    }));
  const frames = new Map<number, FrameRequestCallback>();
  let frameId = 0;
  env.window.requestAnimationFrame = callback => {
    frames.set(++frameId, callback);
    return frameId;
  };
  env.window.cancelAnimationFrame = id => { frames.delete(id); };
  canvas.getBoundingClientRect = () => new env.window.DOMRect(0, 89.125, 1692, 951.75);
  await mouse('mousedown', 423, 327, 1);
  assert.deepEqual(pointers().at(-1), [4800, 540, 1]);
  canvas.getBoundingClientRect = () => new env.window.DOMRect(0, 92.25, 1400, 787.5);
  await mouse('mousemove', 700, 486, 1);
  assert.equal(frames.size, 1);
  frames.forEach(callback => callback(0));
  frames.clear();
  assert.deepEqual(pointers().at(-1), [5760, 1080, 1]);
  await mouse('mouseup', 1050, 683, 0);
  assert.deepEqual(pointers().at(-1), [6720, 1620, 0]);

  // A release outside can arrive before the next animation frame.
  await mouse('mousedown', 1050, 683, 1);
  await mouse('mousemove', 700, 486, 1);
  await dispatchDomEvent(env.window, new env.window.MouseEvent('mouseup', { button: 0, buttons: 0 }));
  assert.deepEqual(pointers().at(-1), [5760, 1080, 0]);
  assert.equal(frames.size, 0);
  // Hover still sends only the latest position in the frame.
  await mouse('mousemove', 700, 486, 0);
  await mouse('mousemove', 1050, 683, 0);
  assert.equal(frames.size, 1);
  frames.forEach(callback => callback(0));
  assert.deepEqual(pointers().at(-1), [6720, 1620, 0]);
});

test('VNC releases only the changed mouse button inside and outside the canvas', async t => {
  const { env, canvas, pointers, handle, render } = await mountVnc(t);
  await render(right);
  const mouse = (type: string, button: number, buttons: number, target: EventTarget = canvas) =>
    dispatchDomEvent(target, new env.window.MouseEvent(type, {
      button, buttons, bubbles: true, cancelable: true, clientX: target === canvas ? 580 : 20, clientY: 320,
    }));
  const masks = () => pointers().map(frame => frame[2]);
  await mouse('mousedown', 0, 1);
  await mouse('mousedown', 2, 3);
  await mouse('mouseup', 2, 1);
  assert.deepEqual(masks(), [1, 5, 1]);
  assert.equal(handle.current?.isLocalInputHeld?.(), true);
  await mouse('mousedown', 1, 5);
  env.document.body.addEventListener('mouseup', event => event.stopPropagation(), { once: true });
  await mouse('mouseup', 0, 4, env.document.body);
  assert.deepEqual(pointers().at(-1), [5760, 1080, 2]);
  await mouse('mouseup', 2, 4, env.window); // unrelated button
  await mouse('mouseup', 1, 0, env.window);
  assert.deepEqual(masks(), [1, 5, 1, 3, 2, 0]);
  assert.equal(handle.current?.isLocalInputHeld?.(), false);
});

test('visible VNC split releases held input on focus change and ignores late repeat', async t => {
  const { env, render, sent, canvas } = await mountVnc(t);
  const key = (repeat: boolean) => dispatchDomEvent(canvas, new env.window.KeyboardEvent('keydown', {
    key: 'w', code: 'KeyW', repeat, bubbles: true,
  }));
  await key(false);
  await render(null, true, { isFocused: false });
  await key(false);
  await render(null, true, { isFocused: true });
  await key(true);
  assert.deepEqual(sent.filter(f => f[0] === 0x11).map(f => f[5]), [1, 0]);
});

test('VNC clears held mouse buttons and keys once on window blur and ignores late releases', async t => {
  const { env, canvas, pointers, sent, handle } = await mountVnc(t);
  for (const [button, buttons] of [[0, 1], [2, 3]]) {
    await dispatchDomEvent(canvas, new env.window.MouseEvent('mousedown', { button, buttons, bubbles: true }));
  }
  await dispatchDomEvent(canvas, new env.window.KeyboardEvent('keydown', { key: 'Shift', code: 'ShiftLeft', bubbles: true }));
  await dispatchDomEvent(env.window, new env.window.Event('blur'));
  assert.equal(handle.current?.isLocalInputHeld?.(), false);
  await dispatchDomEvent(canvas, new env.window.MouseEvent('mouseup', { button: 2, buttons: 1, bubbles: true }));
  await dispatchDomEvent(env.window, new env.window.MouseEvent('mouseup', { button: 0, buttons: 0 }));
  assert.deepEqual(pointers().map(frame => frame[2]), [1, 5, 0]);
  assert.deepEqual(sent.filter(f => f[0] === 0x11).map(f => f[5]), [1, 0]);
});

test('VNC reconciles a missed release immediately when the pointer returns before blur', async t => {
  const { env, canvas, pointers, handle } = await mountVnc(t);
  const event = (type: string, button: number, buttons: number) => dispatchDomEvent(
    canvas, new env.window.MouseEvent(type, { bubbles: true, button, buttons, clientX: 580, clientY: 320 }),
  );
  await event('mousedown', 1, 4);
  await event('mousedown', 2, 6);
  await event('mousemove', 0, 2);
  assert.deepEqual(pointers().map(frame => frame[2]), [2, 6, 4]);
  await event('mousemove', 0, 0);
  await dispatchDomEvent(env.window, new env.window.Event('blur'));
  assert.deepEqual(pointers().map(frame => frame[2]), [2, 6, 4, 0]);
  assert.equal(handle.current?.isLocalInputHeld?.(), false);
});
