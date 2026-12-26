import assert from 'node:assert/strict';
import test from 'node:test';
import React from 'react';
import { createDomRenderer, dispatchDomEvent, installDomEnvironment } from '../test-support/renderReactDom';

test('a toolbar popover accepts keyboard focus before the first positioning frame', async () => {
  const env = installDomEnvironment();
  const { window, document } = env;
  // WebView can send Tab before the popover has painted. Hold the first frame.
  const globals = {
    Element: window.Element, HTMLInputElement: window.HTMLInputElement,
    NodeFilter: window.NodeFilter, MutationObserver: window.MutationObserver,
    requestAnimationFrame: () => 1, cancelAnimationFrame: () => {},
  };
  const previous = new Map(Object.keys(globals).map(key => [key, Object.getOwnPropertyDescriptor(globalThis, key)]));
  for (const [key, value] of Object.entries(globals)) Object.defineProperty(globalThis, key, { configurable: true, value });
  const renderer = await createDomRenderer(document);
  try {
    // Radix selects its layout effect at import time, after document exists.
    const { Popover, PopoverContent, PopoverTrigger } = await import('./popover');
    await renderer.render(
      <Popover>
        <PopoverTrigger>Options</PopoverTrigger>
        <PopoverContent>
          <button type="button">Quality</button>
        </PopoverContent>
      </Popover>,
    );
    const trigger = renderer.container.querySelector('button');
    assert.ok(trigger);
    trigger.focus();
    await dispatchDomEvent(trigger, new window.MouseEvent('click', { bubbles: true }));
    const option = document.querySelector('[role="dialog"] button');
    assert.ok(option);
    assert.equal(document.activeElement, option);
    assert.notEqual(window.getComputedStyle(option).visibility, 'hidden');
  } finally {
    await renderer.unmount();
    // FocusScope restores focus on the next task, using this window's events.
    await new Promise(resolve => setTimeout(resolve, 0));
    for (const [key, descriptor] of previous) {
      if (descriptor) Object.defineProperty(globalThis, key, descriptor);
      else Reflect.deleteProperty(globalThis, key);
    }
    env.cleanup();
  }
});
