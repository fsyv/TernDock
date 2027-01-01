import assert from 'node:assert/strict';
import test from 'node:test';
import React from 'react';
import { createDomRenderer, installDomEnvironment } from '../test-support/renderReactDom';
import { useRemoteDesktopClipboardTyping } from './useRemoteDesktopClipboardTyping';

test('a delayed Type Clipboard read belongs to the original desktop input target', async t => {
  const env = installDomEnvironment();
  const { document, window } = env;
  Object.defineProperty(document, 'hidden', { value: false });
  const renderer = await createDomRenderer(document);
  t.after(async () => {
    await renderer.unmount();
    env.cleanup();
  });
  const sent: string[] = [];
  let resolve!: (value: string) => void;
  let fail!: () => void;
  let complete!: Promise<void>;
  function Probe() {
    const { type } = useRemoteDesktopClipboardTyping();
    return <>
      <button onClick={() => {
        complete = type(() => new Promise((done, reject) => {
          resolve = done;
          fail = reject;
        }), text => sent.push(text), () => sent.push('failed'));
      }}>Type Clipboard</button>
      <textarea onKeyDown={e => sent.push(e.key)} />
    </>;
  }
  await renderer.render(<Probe />);
  const menu = document.querySelector('button')!;
  const canvas = document.querySelector('textarea')!;
  const begin = () => {
    menu.focus();
    menu.dispatchEvent(new window.Event('pointerdown', { bubbles: true }));
    menu.click();
    // Popover close restores focus to the canvas. This must not abort a read.
    canvas.focus();
    return { resolve, fail, complete };
  };
  const first = begin();
  first.resolve('first');
  await first.complete;
  assert.deepEqual(sent, ['first']);

  for (const interrupt of [
    () => canvas.dispatchEvent(new window.Event('pointerdown', { bubbles: true })),
    () => canvas.dispatchEvent(new window.KeyboardEvent('keydown', { key: 'Escape', bubbles: true })),
    () => canvas.dispatchEvent(new window.WheelEvent('wheel', { bubbles: true })),
    () => document.dispatchEvent(new window.Event('visibilitychange')),
    () => {
      window.dispatchEvent(new window.Event('blur'));
      window.dispatchEvent(new window.Event('focus'));
    },
  ]) {
    const read = begin();
    interrupt();
    read.resolve('must never be submitted\r\n');
    await read.complete;
  }
  const manual = begin();
  canvas.dispatchEvent(new window.KeyboardEvent('keydown', { key: 'A', bubbles: true }));
  manual.resolve('stale');
  await manual.complete;
  assert.deepEqual(sent, ['first', 'A']);

  const old = begin();
  const current = begin();
  old.fail();
  await old.complete;
  current.resolve('current');
  await current.complete;
  const abandoned = begin();
  await renderer.render(null);
  abandoned.resolve('stale');
  await abandoned.complete;
  assert.deepEqual(sent, ['first', 'A', 'current']);
});
