import assert from 'node:assert/strict';
import test from 'node:test';
import { installDomEnvironment } from '../test-support/renderReactDom';
import { bindFullscreenExit } from './fullscreenExit';

test('fullscreen exits before the remote canvas receives the key, repeat or keyup', () => {
  const env = installDomEnvironment();
  const canvas = env.document.createElement('canvas');
  env.document.body.append(canvas);
  let fullscreen = false;
  let dialogOpen = false;
  let exits = 0;
  const forwarded: string[] = [];
  const stop = bindFullscreenExit(env.window, () => fullscreen, () => dialogOpen, () => {
    fullscreen = false;
    exits++;
  });
  for (const type of ['keydown', 'keyup']) {
    canvas.addEventListener(type, () => forwarded.push(type));
  }
  const send = (code: string, type = 'keydown', options: KeyboardEventInit = {}) =>
    canvas.dispatchEvent(new env.window.KeyboardEvent(type, {
      code, key: code, bubbles: true, cancelable: true, ...options,
    }));
  try {
    for (const code of ['F11', 'Escape']) {
      fullscreen = true;
      assert.equal(send(code), false);
      assert.equal(send(code, 'keydown', { repeat: true }), false);
      assert.equal(send(code, 'keyup'), false);
    }
    assert.equal(exits, 2);
    assert.deepEqual(forwarded, []);
    assert.equal(send('F11'), true);
    fullscreen = true;
    assert.equal(send('Escape', 'keydown', { ctrlKey: true }), true);
    canvas.dataset.composing = 'true';
    assert.equal(send('Escape'), true);
    delete canvas.dataset.composing;
    assert.equal(send('Escape', 'keydown', { keyCode: 229 }), true);
    assert.equal(send('Escape', 'keydown', { isComposing: true }), true);
    dialogOpen = true;
    assert.equal(send('Escape'), true);
    assert.equal(send('Enter'), true);
    assert.equal(exits, 2);
    stop();
    assert.equal(send('F11'), true);
    assert.equal(forwarded.length, 8);
  } finally {
    stop();
    env.cleanup();
  }
});
