import assert from 'node:assert/strict';
import test from 'node:test';
import React from 'react';
import { useSunshineDesktop } from '../../application/state/useSunshineDesktop';
import { desktopProtocol } from '../../domain/nativeDesktop';
import { handleRemoteDesktopActionRequest } from '../../infrastructure/ai/remoteDesktopMcpActions';
import { getRemoteDesktopControllerState } from '../../infrastructure/remoteDesktop/remoteDesktopControlRegistry';
import { storeExternalCapturedRemoteDesktopFrame } from '../../infrastructure/remoteDesktop/remoteDesktopSnapshotRegistry';
import { sunshine } from '../../infrastructure/sunshine/bridge';
import { createDomRenderer, dispatchDomEvent, installDomEnvironment, runWithAct } from '../test-support/renderReactDom';
import { useSunshineLayout } from './useSunshineLayout';

test('a hidden native desktop accepts approved MCP input but cannot reuse a pre-pause screenshot', async t => {
  const env = installDomEnvironment();
  const renderer = await createDomRenderer(env.document);
  const storage = Object.getOwnPropertyDescriptor(globalThis, 'localStorage');
  t.after(async () => {
    await renderer.unmount();
    env.cleanup();
    if (storage) Object.defineProperty(globalThis, 'localStorage', storage);
    else Reflect.deleteProperty(globalThis, 'localStorage');
  });
  Object.defineProperty(globalThis, 'localStorage', { configurable: true, value: env.window.localStorage });
  Object.defineProperty(env.document, 'hidden', { get: () => true });
  const id = 'hidden-companion-desktop';
  const protocol = desktopProtocol('example.vendor.viewer');
  t.mock.method(sunshine, 'subscribe', () => () => {});
  const ipc = t.mock.method(sunshine, 'desktopRequest', async () => ({ ok: true }));
  function Probe({ authorized, source = 'display:2' }: { authorized: boolean; source?: string }) {
    useSunshineDesktop(id, authorized, 'PC', 'test.invalid', 1920, 1080, false, false, protocol, source);
    return null;
  }
  const capture = () => storeExternalCapturedRemoteDesktopFrame({
    sessionId: id, protocol, width: 96, height: 54, naturalWidth: 1920, naturalHeight: 1080,
    base64Data: 'YWJj', mediaType: 'image/png',
  }).captureId;
  const act = (observedCaptureId: string) => handleRemoteDesktopActionRequest('remoteDesktop.act', {
    sessionId: id, observedCaptureId, runId: 'background', expiresAt: Date.now() + 10000,
    actions: JSON.stringify([{ type: 'move', x: 302, y: 612 }]),
  });
  await renderer.render(<Probe authorized source="display:1" />);
  const beforeSwitch = capture();
  await renderer.render(<Probe authorized />);
  assert.equal((await act(beforeSwitch)).code, 'SCREEN_CHANGED');
  assert.equal(getRemoteDesktopControllerState(id)?.protocol, protocol);
  const previous = capture();
  await renderer.render(<Probe authorized={false} />);
  assert.equal((await act(previous)).code, 'UNAVAILABLE');
  await renderer.render(<Probe authorized />);
  assert.equal((await act(previous)).code, 'SCREEN_CHANGED');
  assert.equal(ipc.mock.callCount(), 0);
  await runWithAct(async () => {
    assert.equal((await act(capture())).completedActions, 1);
  });
  assert.deepEqual(ipc.mock.calls.map(call => call.arguments), [[id, 'input', { type: 'move', x: 302, y: 612 }]]);
});

test('minimizing without an animation frame releases Sunshine focus and keeps only remote input active', async t => {
  const env = installDomEnvironment();
  const renderer = await createDomRenderer(env.document);
  const id = 'sunshine-hidden';
  const overrides = {
    localStorage: env.window.localStorage,
    MutationObserver: env.window.MutationObserver,
    ResizeObserver: class { observe() {} unobserve() {} disconnect() {} },
    requestAnimationFrame: () => 1,
    cancelAnimationFrame: () => {},
  };
  const previous = Object.keys(overrides).map(key => [key, Object.getOwnPropertyDescriptor(globalThis, key)] as const);
  t.after(async () => {
    await renderer.unmount();
    env.cleanup();
    for (const [key, descriptor] of previous) {
      if (descriptor) Object.defineProperty(globalThis, key, descriptor);
      else Reflect.deleteProperty(globalThis, key);
    }
  });
  for (const [key, value] of Object.entries(overrides)) {
    Object.defineProperty(globalThis, key, { configurable: true, value });
  }
  let hidden = false;
  Object.defineProperty(env.document, 'hidden', { get: () => hidden });
  let scaleQuery: EventTarget | undefined;
  Object.defineProperty(env.window, 'matchMedia', { configurable: true, value: (query: string) => {
    assert.equal(query, `(resolution: ${env.window.devicePixelRatio}dppx)`);
    scaleQuery = new env.window.EventTarget();
    return scaleQuery;
  } });
  const moveAcrossScreens = (ratio: number) => {
    Object.defineProperty(env.window, 'devicePixelRatio', { configurable: true, value: ratio });
    scaleQuery?.dispatchEvent(new env.window.Event('change'));
  };
  t.mock.method(env.window.HTMLElement.prototype, 'getBoundingClientRect', () => new env.window.DOMRect(0, 0, 960, 540));
  t.mock.method(sunshine, 'subscribe', () => () => {});
  const layout = t.mock.method(sunshine, 'layout', async () => {});
  const request = t.mock.method(sunshine, 'desktopRequest', async () => ({ ok: true }));
  const onError = (message: string) => assert.fail(message);
  const releaseInput = { current: t.mock.fn() };
  function Probe({ visible, playing, viewOnly = false }: { visible: boolean; playing: boolean; viewOnly?: boolean }) {
    const surface = useSunshineLayout({ sessionId: id, visible, focused: visible, fullscreen: false, onError, releaseInput });
    useSunshineDesktop(id, playing, 'PC', 'test.invalid', 1920, 1080, false, viewOnly);
    return <div ref={surface} />;
  }
  const focus = () => layout.mock.calls.at(-1)?.arguments[1].focused;
  await renderer.render(<Probe visible playing />);
  assert.equal(focus(), true);
  // A backgrounded WebView may still have a suspended resize callback
  // when the native host has finished authorizing its first frame.
  const restore = (event: 'focus' | 'pageshow') => dispatchDomEvent(env.window, new env.window.Event(event));
  hidden = true;
  await dispatchDomEvent(env.document, new env.window.Event('visibilitychange'));
  await restore('focus');
  assert.equal(layout.mock.calls.at(-1)?.arguments[1].visible, false);
  hidden = false;
  env.document.body.setAttribute('inert', '');
  await restore('pageshow');
  assert.equal(layout.mock.calls.at(-1)?.arguments[1].visible, false);
  env.document.body.removeAttribute('inert');
  await restore('focus');
  assert.equal(focus(), true);
  const first = layout.mock.callCount();
  await restore('pageshow');
  assert.equal(layout.mock.callCount(), first);
  // A portalled list owns keyboard input even before it has a measured area.
  const wrapper = env.document.createElement('div');
  wrapper.setAttribute('data-radix-popper-content-wrapper', '');
  wrapper.innerHTML = '<div data-sunshine-select data-native-view-occluder role="listbox"></div>';
  const list = wrapper.firstElementChild!;
  list.getBoundingClientRect = () => new env.window.DOMRect(0, 0, 0, 0);
  wrapper.getBoundingClientRect = () => new env.window.DOMRect(0, 0, 0, 0);
  Object.defineProperty(env.window, 'devicePixelRatio', { configurable: true, value: 1.5 });
  const releases = releaseInput.current.mock.callCount();
  env.document.body.append(wrapper);
  const measure = () => dispatchDomEvent(env.document, new env.window.Event('visibilitychange'));
  await measure();
  assert.equal(focus(), false);
  assert.ok(releaseInput.current.mock.callCount() > releases);
  // Use the actual painted border, not the differently positioned wrapper.
  wrapper.getBoundingClientRect = () => new env.window.DOMRect(20, 30, 120, 160);
  list.getBoundingClientRect = () => new env.window.DOMRect(20, 34, 120, 160);
  list.setAttribute('style', 'border-top-left-radius:8px;border-top-right-radius:8px;border-bottom-left-radius:8px;border-bottom-right-radius:8px');
  await measure();
  assert.deepEqual(layout.mock.calls.at(-1)?.arguments[1].cutouts, [
    { x: 30, y: 51, width: 180, height: 240, radius: 12 },
  ]);
  // No resize, mutation, visibility change or animation frame on this move.
  moveAcrossScreens(2);
  assert.deepEqual(layout.mock.calls.at(-1)?.arguments[1], {
    x: 0, y: 0, width: 1920, height: 1080, visible: true, focused: false,
    cutouts: [{ x: 40, y: 68, width: 240, height: 320, radius: 16 }],
  });
  moveAcrossScreens(1.5);
  assert.equal(layout.mock.calls.at(-1)?.arguments[1].width, 1440);
  list.setAttribute('style', 'border-top-left-radius: 8px');
  await measure();
  assert.deepEqual(layout.mock.calls.at(-1)?.arguments[1].cutouts, [
    { x: 30, y: 51, width: 180, height: 240 },
  ]);
  list.setAttribute('style', 'opacity: 0');
  await measure();
  assert.deepEqual(layout.mock.calls.at(-1)?.arguments[1].cutouts, []);
  assert.equal(focus(), false);
  wrapper.remove();
  await measure();
  assert.equal(focus(), true);
  assert.deepEqual(layout.mock.calls.at(-1)?.arguments[1].cutouts, []);
  await dispatchDomEvent(env.window, new env.window.Event('resize'));
  hidden = true;
  await dispatchDomEvent(env.document, new env.window.Event('visibilitychange'));
  assert.equal(focus(), false);
  await renderer.render(<Probe visible={false} playing />);
  const count = layout.mock.callCount();
  moveAcrossScreens(1.25);
  assert.equal(layout.mock.callCount(), count);
  await runWithAct(async () => {
    const result = await handleRemoteDesktopActionRequest('remoteDesktop.act', {
      sessionId: id, actions: JSON.stringify([{ type: 'type', text: '后台' }]),
      runId: 'hidden', expiresAt: Date.now() + 10000,
    });
    assert.equal(result.completedActions, 1);
  });
  assert.deepEqual(request.mock.calls[0].arguments, [id, 'input', { type: 'text', text: '后台' }]);
  await renderer.render(<Probe visible={false} playing viewOnly />);
  assert.equal(getRemoteDesktopControllerState(id)?.viewOnly, true);
  const denied = await handleRemoteDesktopActionRequest('remoteDesktop.act', {
    sessionId: id, actions: JSON.stringify([{ type: 'type', text: 'blocked' }]),
    runId: 'view-only', expiresAt: Date.now() + 10000,
  });
  assert.equal(denied.code, 'SESSION_VIEW_ONLY');
  assert.equal(request.mock.callCount(), 1);
  await renderer.render(<Probe visible={false} playing />);
  assert.equal(getRemoteDesktopControllerState(id)?.viewOnly, false);
  assert.equal(layout.mock.callCount(), count);
  hidden = false;
  await dispatchDomEvent(env.document, new env.window.Event('visibilitychange'));
  assert.equal(focus(), false);
  await renderer.render(<Probe visible playing />);
  assert.equal(focus(), true);
  await renderer.render(<Probe visible={false} playing={false} />);
  assert.equal(getRemoteDesktopControllerState(id), null);

  Object.defineProperty(env.window, 'netcatty', { configurable: true, value: { sunshineWebInput: true } });
  t.mock.method(env.document, 'hasFocus', () => true);
  let finishLayout!: () => void;
  const delayed = new Promise<void>(resolve => { finishLayout = resolve; });
  layout.mock.mockImplementation(async () => delayed);
  const action = t.mock.fn();
  const afterFocus: { current: (() => void) | null } = { current: action };
  function ToolbarProbe() {
    const surface = useSunshineLayout({ sessionId: id, visible: true, focused: true, fullscreen: false, onError, afterFocus });
    return <div ref={surface} />;
  }
  await renderer.render(<ToolbarProbe />);
  assert.equal(afterFocus.current, null);
  afterFocus.current = action;
  await dispatchDomEvent(env.window, new env.window.Event('blur'));
  await restore('focus');
  assert.equal(afterFocus.current, null);
  await runWithAct(async () => finishLayout());
  assert.equal(action.mock.callCount(), 0);
});
