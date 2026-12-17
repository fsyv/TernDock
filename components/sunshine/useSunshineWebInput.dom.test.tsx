import assert from 'node:assert/strict';
import test from 'node:test';
import React, { useRef } from 'react';
import { normalizeSunshineConfig } from '../../domain/sunshine';
import { sunshine } from '../../infrastructure/sunshine/bridge';
import { createDomRenderer, dispatchDomEvent, installDomEnvironment } from '../test-support/renderReactDom';
import { useSunshineWebInput } from './useSunshineWebInput';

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
  await down();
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
