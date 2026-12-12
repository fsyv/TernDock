import assert from 'node:assert/strict';
import test from 'node:test';
import React, { useRef } from 'react';
import { normalizeSunshineConfig } from '../../domain/sunshine';
import { netcattyBridge } from '../../infrastructure/services/netcattyBridge';
import { sunshine } from '../../infrastructure/sunshine/bridge';
import { createDomRenderer, dispatchDomEvent, installDomEnvironment } from '../test-support/renderReactDom';
import { useSunshineWebInput } from './useSunshineWebInput';

test('manual Sunshine IPC is scoped to the clicked macOS pane and releases on blur or view only', async t => {
  const env = installDomEnvironment();
  const renderer = await createDomRenderer(env.document);
  t.after(async () => { await renderer.unmount(); env.cleanup(); });
  env.window.requestAnimationFrame = () => 1;
  env.window.cancelAnimationFrame = () => {};
  t.mock.method(netcattyBridge, 'get', () => ({ sunshineWebInput: true }));
  t.mock.method(sunshine, 'subscribe', () => () => {});
  const sent = t.mock.method(sunshine, 'manualInput', async () => {});
  function Probe({ viewOnly = false }: { viewOnly?: boolean }) {
    const surface = useRef<HTMLDivElement>(null);
    const config = normalizeSunshineConfig({ viewOnly });
    useSunshineWebInput({ surface, enabled: true, sessionId: 'fixture', fullscreen: false, size: config, config,
      notify: message => assert.fail(message), reveal() {} });
    return <div ref={surface} />;
  }
  await renderer.render(<Probe />);
  const node = renderer.container.firstElementChild!;
  node.getBoundingClientRect = () => new env.window.DOMRect(0, 0, 960, 540);
  const pointer = (type: string) => dispatchDomEvent(node, new env.window.MouseEvent(type, { clientX: 480, clientY: 270 }));
  await pointer('pointermove');
  assert.equal(sent.mock.callCount(), 0);
  await pointer('pointerdown');
  await pointer('pointerup');
  const editor = node.querySelector('textarea')!;
  assert.equal(env.document.activeElement, editor);
  await dispatchDomEvent(editor, new env.window.KeyboardEvent('keydown', { code: 'KeyA' }));
  await dispatchDomEvent(editor, new env.window.CompositionEvent('compositionend', { data: '测试' }));
  await dispatchDomEvent(env.window, new env.window.Event('blur'));
  const events = sent.mock.calls.map(call => {
    assert.equal(call.arguments[0], 'fixture');
    return call.arguments[1];
  });
  assert.deepEqual(events, [
    { type: 'focus' }, { type: 'move', x: 500, y: 500 }, { type: 'button', button: 1, down: true },
    { type: 'move', x: 500, y: 500 }, { type: 'button', button: 1, down: false },
    { type: 'key', vk: 65, modifiers: 0, down: true }, { type: 'text', text: '测试' }, { type: 'blur' },
  ]);
  await renderer.render(<Probe viewOnly />);
  await pointer('pointerdown');
  await pointer('pointerup');
  assert.equal(sent.mock.callCount(), events.length);
});
