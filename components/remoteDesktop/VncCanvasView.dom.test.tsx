import assert from 'node:assert/strict';
import test, { type TestContext } from 'node:test';
import React from 'react';
import type { VncScreen, VncViewport } from '../../domain/vncDisplays';
import { createDomRenderer, dispatchDomEvent, installDomEnvironment, runWithAct } from '../test-support/renderReactDom';
import type { RemoteDesktopCanvasHandle } from './remoteDesktopHelpers';
import { VncCanvasView } from './VncCanvasView';
import { decodeVncScreens, VncFramebuffer } from './VncCanvasViewFramebuffer';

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

async function mountVnc(t: TestContext) {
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
  }
  Object.defineProperty(globalThis, 'WebSocket', { configurable: true, writable: true, value: Socket });
  Object.defineProperty(env.window.HTMLCanvasElement.prototype, 'getContext', {
    value: () => ({ drawImage() {}, clearRect() {} }),
  });
  Object.defineProperty(env.window.HTMLCanvasElement.prototype, 'captureStream', {
    value: () => ({ getTracks: () => [] }),
  });
  const render = (viewport: VncViewport | null, visible = true) => renderer.render(
    <VncCanvasView
      ref={handle} wsUrl="ws://127.0.0.1:9999/test" isVisible={visible} displayMode="fit" viewport={viewport}
      viewOnly={false} clipboardSyncEnabled={false} showRemoteCursor keyboardGrabActive={false}
      onRequestReleaseGrab={() => {}} onConnected={() => {}} onDesktopResize={() => {}}
      onScreensChange={(screens) => layouts.push(screens)} onError={() => {}} onDisconnected={() => {}}
    />,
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

test('background VNC snapshots wait for a shared full refresh and discard disconnected frames', async t => {
  const { env, handle, sent, sockets, render } = await mountVnc(t);
  let snapshots = 0;
  Object.defineProperty(env.window.HTMLCanvasElement.prototype, 'toDataURL', {
    value: () => { snapshots++; return 'data:image/jpeg;base64,YQ=='; },
  });
  await render(null, false);
  const start = sent.length;
  const first = handle.current!.captureFrame!();
  const second = handle.current!.captureFrame!();
  assert.deepEqual(sent.slice(start), [new Uint8Array([0x15, 0])]);
  assert.equal(snapshots, 0);
  sockets[0].receive(0x0b, {});
  assert.equal((await first)?.base64Data, 'YQ==');
  assert.equal((await second)?.base64Data, 'YQ==');
  const pending = handle.current!.captureFrame!();
  sockets[0].onclose?.({ reason: 'disconnected' });
  assert.equal(await pending, null);
  assert.equal(snapshots, 2);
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
