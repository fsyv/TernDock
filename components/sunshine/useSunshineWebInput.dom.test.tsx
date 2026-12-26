import assert from 'node:assert/strict';
import test from 'node:test';
import React, { useRef } from 'react';
import { normalizeSunshineConfig } from '../../domain/sunshine';
import { sunshine } from '../../infrastructure/sunshine/bridge';
import { createDomRenderer, dispatchDomEvent, installDomEnvironment } from '../test-support/renderReactDom';
import { useSunshineWebInput } from './useSunshineWebInput';

test('a WebKit controller forwards standard input and releases vibration on blur', async t => {
  const env = installDomEnvironment();
  const renderer = await createDomRenderer(env.document);
  t.after(async () => { await renderer.unmount(); env.cleanup(); });
  let frame: FrameRequestCallback = () => {};
  env.window.requestAnimationFrame = fn => { frame = fn; return 1; };
  env.window.cancelAnimationFrame = () => {};
  Object.defineProperty(env.window, 'netcatty', { value: { sunshineWebInput: true }, configurable: true });
  const subscribe = t.mock.method(sunshine, 'subscribe', () => () => {});
  const sent = t.mock.method(sunshine, 'manualInput', async () => {});
  const motor = { playEffect: t.mock.fn(async () => 'complete'), reset: t.mock.fn(async () => 'complete') };
  const device = {
    connected: true, mapping: 'standard', axes: [-1, 0, 0, 0],
    buttons: [{ pressed: true, value: 1 }], vibrationActuator: motor,
  };
  Object.defineProperty(navigator, 'getGamepads', { configurable: true, value: () => [device] });
  function Probe() {
    const surface = useRef<HTMLDivElement>(null);
    const config = normalizeSunshineConfig({ gamepad: true, rumble: true });
    useSunshineWebInput({ surface, enabled: true, sessionId: 'fixture', fullscreen: false, size: config, config,
      notify: message => assert.fail(message), reveal: () => {} });
    return <div ref={surface} />;
  }
  await renderer.render(<Probe />);
  const node = renderer.container.firstElementChild!;
  node.getBoundingClientRect = () => new env.window.DOMRect(0, 0, 960, 540);
  const rumble = () => subscribe.mock.calls[0].arguments[1]({
    type: 'rumble', sessionId: 'fixture', hostId: 'pc', slot: 0, low: 65535, high: 0,
  });
  rumble();
  assert.equal(motor.playEffect.mock.callCount(), 0);
  await dispatchDomEvent(node, new env.window.MouseEvent('pointerdown', { clientX: 480, clientY: 270 }));
  frame(0);
  await new Promise(resolve => setTimeout(resolve, 5));
  assert.ok(sent.mock.calls.some(({ arguments: [, e] }) =>
    e.type === 'gamepad' && e.pad?.buttons === 4096 && e.pad.leftX === -32767));
  rumble();
  assert.equal(motor.playEffect.mock.callCount(), 1);
  await dispatchDomEvent(env.window, new env.window.Event('blur'));
  assert.equal(motor.reset.mock.callCount(), 1);
  rumble();
  assert.equal(motor.playEffect.mock.callCount(), 1);
  assert.equal(sent.mock.calls.at(-1)?.arguments[1].type, 'blur');
});

test('WebKit pointerdown supersedes a pending hover while held across a frame', async t => {
  const env = installDomEnvironment();
  const renderer = await createDomRenderer(env.document);
  t.after(async () => { await renderer.unmount(); env.cleanup(); });
  let frame!: FrameRequestCallback;
  env.window.requestAnimationFrame = fn => { frame = fn; return 1; };
  env.window.cancelAnimationFrame = () => {};
  Object.defineProperty(env.window, 'netcatty', { value: { sunshineWebInput: true }, configurable: true });
  t.mock.method(sunshine, 'subscribe', () => () => {});
  const sent = t.mock.method(sunshine, 'manualInput', async () => {});
  function Probe() {
    const surface = useRef<HTMLDivElement>(null);
    const config = normalizeSunshineConfig({ gamepad: false });
    useSunshineWebInput({ surface, native: true, enabled: true, sessionId: 'input', fullscreen: false,
      size: config, config, notify: message => assert.fail(message), reveal: () => {} });
    return <div ref={surface} />;
  }
  await renderer.render(<Probe />);
  const node = renderer.container.firstElementChild!;
  node.getBoundingClientRect = () => new env.window.DOMRect(0, 0, 960, 540);
  const pointer = (type: string, clientX: number) => dispatchDomEvent(node,
    new env.window.MouseEvent(type, { clientX, clientY: 270, buttons: type === 'pointerdown' ? 1 : 0 }));
  await pointer('pointerdown', 480);
  await pointer('pointerup', 480);
  const start = sent.mock.callCount();
  await pointer('pointermove', 240);
  await pointer('pointerdown', 720);
  frame(0);
  await pointer('pointerup', 720);
  assert.deepEqual(sent.mock.calls.slice(start).map(call => call.arguments[1]), [
    { type: 'move', x: 750, y: 500 }, { type: 'button', button: 1, down: true },
    { type: 'move', x: 750, y: 500 }, { type: 'button', button: 1, down: false },
  ]);
});

test('only native WebKit input forwards side buttons and repeats of owned regular keys', async t => {
  const env = installDomEnvironment();
  const renderer = await createDomRenderer(env.document);
  t.after(async () => { await renderer.unmount(); env.cleanup(); });
  env.window.requestAnimationFrame = () => 1;
  env.window.cancelAnimationFrame = () => {};
  Object.defineProperty(env.window, 'netcatty', { value: { sunshineWebInput: true }, configurable: true });
  t.mock.method(sunshine, 'subscribe', () => () => {});
  const sent = t.mock.method(sunshine, 'manualInput', async () => {});
  function Probe({ native }: { native: boolean }) {
    const surface = useRef<HTMLDivElement>(null);
    const config = normalizeSunshineConfig({ gamepad: false });
    useSunshineWebInput({ surface, native, enabled: true, sessionId: 'input', fullscreen: false,
      size: config, config, notify: message => assert.fail(message), reveal: () => {} });
    return <div ref={surface} />;
  }
  for (const native of [false, true]) {
    await renderer.render(<Probe native={native} />);
    const node = renderer.container.firstElementChild!;
    node.getBoundingClientRect = () => new env.window.DOMRect(0, 0, 960, 540);
    const editor = node.querySelector('textarea')!;
    const start = sent.mock.callCount();
    for (const button of [0, 3, 4, 5]) {
      for (const phase of ['pointerdown', 'pointerup']) {
        await dispatchDomEvent(node, new env.window.MouseEvent(phase, { clientX: 400, clientY: 200, button }));
      }
    }
    const key = (code: string, down: boolean, repeat = false) => dispatchDomEvent(editor,
      new env.window.KeyboardEvent(down ? 'keydown' : 'keyup', { code, key: code, repeat }));
    await key('ArrowLeft', true, true);
    for (const code of ['ShiftLeft', 'Backspace']) {
      await key(code, true);
      await key(code, true);
      await key(code, true, true);
      await key(code, false);
      await key(code, true, true);
    }
    await dispatchDomEvent(env.window, new env.window.Event('blur'));
    const events = sent.mock.calls.slice(start).map(call => call.arguments[1]);
    assert.deepEqual(events.filter(e => e.type === 'button'),
      (native ? [1, 4, 5] : [1]).flatMap(button => [true, false].map(down => ({ type: 'button', button, down }))));
    assert.deepEqual(events.filter(e => e.type === 'keyRepeat'),
      native ? [{ type: 'keyRepeat', vk: 8, modifiers: 0 }] : []);
    assert.equal(events.filter(e => e.type === 'key').length, 4);
  }
});

test('game mode consumes activation clicks, handles WebKit lock races and releases held buttons', async t => {
  const env = installDomEnvironment();
  const renderer = await createDomRenderer(env.document);
  t.after(async () => { await renderer.unmount(); env.cleanup(); });
  env.window.requestAnimationFrame = () => 1;
  env.window.cancelAnimationFrame = () => {};
  let focused = false;
  let locked: Element | null = null;
  Object.defineProperties(env.document, {
    hidden: { value: false, configurable: true },
    hasFocus: { value: () => focused, configurable: true },
    pointerLockElement: { get: () => locked, configurable: true },
    exitPointerLock: { value: () => { locked = null; }, configurable: true },
  });
  Object.defineProperty(env.window, 'netcatty', { value: { sunshineWebInput: true }, configurable: true });
  t.mock.method(sunshine, 'subscribe', () => () => {});
  const sent = t.mock.method(sunshine, 'manualInput', async () => {});
  const notify = t.mock.fn();
  function Probe() {
    const surface = useRef<HTMLDivElement>(null);
    const config = normalizeSunshineConfig({ gameMode: true });
    useSunshineWebInput({ surface, enabled: true, sessionId: 'game', fullscreen: true,
      size: config, config, notify, reveal: () => {} });
    return <div ref={surface} />;
  }
  await renderer.render(<Probe />);
  const node = renderer.container.firstElementChild!;
  node.getBoundingClientRect = () => new env.window.DOMRect(0, 0, 960, 540);
  const down = () => dispatchDomEvent(node, new env.window.MouseEvent('pointerdown', { clientX: 480, clientY: 270 }));
  let attempts = 0;
  let rejectLate: (reason: unknown) => void = () => {};
  node.requestPointerLock = () => {
    attempts++;
    const error = new env.window.DOMException('Pointer lock requires focus', 'WrongDocumentError');
    if (attempts === 1) throw error;
    if (attempts === 2) return Promise.reject(error);
    if (attempts === 3) return new Promise<void>((_, reject) => { rejectLate = reject; });
    locked = node;
    env.document.dispatchEvent(new env.window.Event('pointerlockchange'));
    return Promise.resolve();
  };
  await down();
  assert.equal(attempts, 0);
  assert.equal(sent.mock.callCount(), 0);
  focused = true;
  await down();
  await down();
  await down();
  await down();
  assert.equal(attempts, 3, 'do not stack outstanding requests');
  await dispatchDomEvent(env.window, new env.window.Event('blur'));
  rejectLate(new Error('stale lock request'));
  await down();
  assert.equal(locked, node);
  const events = () => sent.mock.calls.map(call => call.arguments[1]);
  assert.equal(events().some(e => e.type === 'button' || e.type === 'move'), false);
  const aim = new env.window.MouseEvent('pointermove');
  Object.defineProperties(aim, { movementX: { value: 17 }, movementY: { value: -3 } });
  node.dispatchEvent(aim);
  await down();
  assert.deepEqual(events().slice(-2), [
    { type: 'relative', delta: [17, -3] }, { type: 'button', button: 1, down: true },
  ]);
  await dispatchDomEvent(env.window, new env.window.Event('blur'));
  assert.equal(locked, null);
  assert.deepEqual(events().slice(-2), [{ type: 'button', button: 1, down: true }, { type: 'blur' }]);
  assert.equal(notify.mock.callCount(), 0);
});

test('manual Sunshine IPC is scoped to the clicked macOS pane and releases on blur or view only', async t => {
  const env = installDomEnvironment();
  const renderer = await createDomRenderer(env.document);
  t.after(async () => { await renderer.unmount(); env.cleanup(); });
  env.window.requestAnimationFrame = () => 1;
  env.window.cancelAnimationFrame = () => {};
  Object.defineProperty(env.document, 'hidden', { value: false, configurable: true });
  Object.defineProperty(env.window, 'netcatty', { value: { sunshineWebInput: true }, configurable: true });
  t.mock.method(sunshine, 'subscribe', () => () => {});
  const sent = t.mock.method(sunshine, 'manualInput', async () => {});
  const reveal = t.mock.fn();
  function Probe({ viewOnly = false, detached = false }: { viewOnly?: boolean; detached?: boolean }) {
    const surface = useRef<HTMLDivElement>(null);
    const config = normalizeSunshineConfig({ viewOnly, toolbarPinned: detached });
    useSunshineWebInput({ surface, enabled: true, sessionId: 'fixture', fullscreen: !detached, detached, size: config, config,
      notify: message => assert.fail(message), reveal });
    return <div ref={surface} />;
  }
  await renderer.render(<Probe />);
  const node = renderer.container.firstElementChild!;
  node.getBoundingClientRect = () => new env.window.DOMRect(0, 0, 960, 540);
  Object.defineProperties(node, { clientWidth: { value: 960 }, clientHeight: { value: 540 } });
  const pointer = (type: string) => dispatchDomEvent(node, new env.window.MouseEvent(type, { clientX: 480, clientY: 270 }));
  await pointer('pointermove');
  const top = (x: number, buttons = 0) => dispatchDomEvent(node,
    new env.window.MouseEvent('pointermove', { clientX: x, clientY: 1, buttons }));
  const center = env.window.innerWidth / 2;
  await top(center);
  await pointer('pointermove');
  await top(1);
  await top(center, 1);
  await new Promise(resolve => setTimeout(resolve, 450));
  assert.equal(reveal.mock.callCount(), 0, 'crossing, dragging or hovering at a corner should not open the toolbar');
  await top(center);
  await new Promise(resolve => setTimeout(resolve, 450));
  assert.equal(reveal.mock.callCount(), 1);
  await new Promise(resolve => setTimeout(resolve, 1050));
  assert.equal(reveal.mock.callCount(), 2, 'keep a stationary edge reachable without another move');
  assert.equal(sent.mock.callCount(), 0);
  await pointer('pointerdown');
  await pointer('pointerup');
  const editor = node.querySelector('textarea')!;
  assert.equal(env.document.activeElement, editor);
  for (const code of ['Escape', 'F8', 'F11']) {
    for (const phase of ['keydown', 'keyup']) {
      await dispatchDomEvent(editor, new env.window.KeyboardEvent(phase, { code, key: code, bubbles: true }));
    }
  }
  await dispatchDomEvent(editor, new env.window.KeyboardEvent('keydown', { code: 'KeyA' }));
  assert.equal(editor.style.left, '480px');
  assert.equal(editor.style.top, '286px');
  const overlay = env.document.createElement('button');
  overlay.dataset.sunshineOverlay = '';
  node.appendChild(overlay);
  await dispatchDomEvent(overlay, new env.window.WheelEvent('wheel', { deltaY: 42, bubbles: true }));
  await dispatchDomEvent(editor, new env.window.CompositionEvent('compositionstart'));
  assert.ok(editor.hasAttribute('data-sunshine-overlay'));
  assert.equal(editor.dataset.composing, 'true');
  await dispatchDomEvent(editor, new env.window.KeyboardEvent('keydown', { code: 'Space', key: ' ' }));
  await dispatchDomEvent(editor, new env.window.CompositionEvent('compositionend', { data: '测试' }));
  assert.equal(editor.dataset.composing, undefined);
  await dispatchDomEvent(editor, new env.window.KeyboardEvent('keyup', { code: 'Space' }));
  await dispatchDomEvent(editor, new env.window.KeyboardEvent('keydown', { code: 'Space', keyCode: 229 }));
  await dispatchDomEvent(editor, new env.window.KeyboardEvent('keyup', { code: 'Space' }));
  for (const phase of ['keydown', 'keyup']) {
    await dispatchDomEvent(editor, new env.window.KeyboardEvent(phase, { code: 'Space', key: ' ' }));
  }
  await dispatchDomEvent(env.window, new env.window.Event('blur'));
  const events = sent.mock.calls.map(call => {
    assert.equal(call.arguments[0], 'fixture');
    return call.arguments[1];
  });
  assert.deepEqual(events, [
    { type: 'focus' }, { type: 'move', x: 500, y: 500 }, { type: 'button', button: 1, down: true },
    { type: 'move', x: 500, y: 500 }, { type: 'button', button: 1, down: false },
    { type: 'key', vk: 27, modifiers: 0, down: true }, { type: 'key', vk: 27, modifiers: 0, down: false },
    { type: 'key', vk: 119, modifiers: 0, down: true }, { type: 'key', vk: 119, modifiers: 0, down: false },
    { type: 'key', vk: 122, modifiers: 0, down: true }, { type: 'key', vk: 122, modifiers: 0, down: false },
    { type: 'key', vk: 65, modifiers: 0, down: true }, { type: 'text', text: '测试' },
    { type: 'key', vk: 32, modifiers: 0, down: true }, { type: 'key', vk: 32, modifiers: 0, down: false },
    { type: 'blur' },
  ]);
  await renderer.render(<Probe viewOnly detached />);
  await top(center);
  await new Promise(resolve => setTimeout(resolve, 450));
  assert.equal(reveal.mock.callCount(), 3, 'view-only popup remains accessible even if fullscreen is pinned');
  await pointer('pointerdown');
  await pointer('pointerup');
  assert.equal(sent.mock.callCount(), events.length);
});
