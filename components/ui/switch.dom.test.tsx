import assert from 'node:assert/strict';
import test from 'node:test';
import React, { useState } from 'react';
import { createDomRenderer, installDomEnvironment, runWithAct } from '../test-support/renderReactDom';
import { Switch } from './switch';

test('a switch inside a setting label sends one change per click or key', async t => {
  const env = installDomEnvironment();
  const renderer = await createDomRenderer(env.document);
  t.after(async () => { await renderer.unmount(); env.cleanup(); });
  const changes: boolean[] = [];
  function Field({ disabled }: { disabled?: boolean }) {
    const [value, set] = useState(true);
    return <label><span>Remember window</span>
      <Switch disabled={disabled} checked={value} onCheckedChange={next => { changes.push(next); set(next); }} />
    </label>;
  }
  await renderer.render(<Field />);
  const toggle = env.document.querySelector<HTMLElement>('[role=switch]')!;
  const caption = env.document.querySelector<HTMLElement>('label > span')!;
  const input = env.document.querySelector('input')!;
  await runWithAct(() => toggle.click());
  assert.deepEqual(changes, [false]);
  assert.equal(toggle.getAttribute('aria-checked'), 'false');
  await runWithAct(() => caption.click());
  assert.deepEqual(changes, [false, true]);
  await runWithAct(() => input.click());
  assert.deepEqual(changes, [false, true, false]);
  await runWithAct(() => {
    toggle.dispatchEvent(new env.window.KeyboardEvent('keydown', { key: ' ', bubbles: true }));
  });
  assert.deepEqual(changes, [false, true, false, true]);
  await renderer.render(<Field disabled />);
  await runWithAct(() => { toggle.click(); caption.click(); });
  assert.equal(changes.length, 4);
});
