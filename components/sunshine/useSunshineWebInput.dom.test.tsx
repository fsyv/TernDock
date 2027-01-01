import assert from 'node:assert/strict';
import test, { type TestContext } from 'node:test';
import React, { useRef } from 'react';
import { normalizeSunshineConfig, type SunshineConfig } from '../../domain/sunshine';
import { sunshine, type SunshineEvent } from '../../infrastructure/sunshine/bridge';
import { isTargetInsideRemoteDesktopCapture } from '../remoteDesktop/remoteDesktopHelpers';
import { createDomRenderer, dispatchDomEvent, installDomEnvironment } from '../test-support/renderReactDom';
import { useSunshineWebInput } from './useSunshineWebInput';

async function nativeInput(t: TestContext, { gameWindow, applicationWindow, native = true, macHost, systemCapture = false, ...options }:
  SunshineConfig & { native?: boolean; macHost?: boolean; systemCapture?: boolean; gameWindow?: boolean; applicationWindow?: boolean } = {}) {
  const env = installDomEnvironment();
  const renderer = await createDomRenderer(env.document);
  t.after(async () => { await renderer.unmount(); env.cleanup(); });
  let frame!: FrameRequestCallback;
  env.window.requestAnimationFrame = fn => { frame = fn; return 1; };
  env.window.cancelAnimationFrame = () => {};
  Object.defineProperty(env.document, 'hidden', { value: false, configurable: true });
  Object.defineProperty(env.window, 'netcatty', { value: { sunshineWebInput: true, sunshineMouseCapture: systemCapture }, configurable: true });
  let listener: ((event: SunshineEvent) => void) | undefined;
  t.mock.method(sunshine, 'subscribe', (_sessionId: string, next: (event: SunshineEvent) => void) => {
    assert.equal(listener, undefined);
    listener = next;
    return () => { listener = undefined; };
  });
  const sent = t.mock.method(sunshine, 'manualInput', async () => {});
  const releaseInput = { current: null as (() => void) | null };
  function Probe({ sourceKey, viewOnly = options.viewOnly, enabled = true }: { sourceKey?: string; viewOnly?: boolean; enabled?: boolean }) {
    const surface = useRef<HTMLDivElement>(null);
    const config = normalizeSunshineConfig({ ...options, viewOnly });
    useSunshineWebInput({ surface, native, macHost, gameWindow, applicationWindow, releaseInput, sourceKey, enabled, sessionId: 'input', fullscreen: false,
      size: config, config, notify: message => assert.fail(message), reveal: () => {} });
    return <div ref={surface} />;
  }
  await renderer.render(<Probe />);
  const node = renderer.container.firstElementChild!;
  node.getBoundingClientRect = () => new env.window.DOMRect(0, 0, 960, 540);
  const editor = node.querySelector('textarea')!;
  const focus = async () => {
    for (const type of ['pointerdown', 'pointerup']) {
      await dispatchDomEvent(node, new env.window.MouseEvent(type, { clientX: 480, clientY: 270 }));
    }
  };
  const key = async (code: string, options: KeyboardEventInit = {}, phase = 'keydown') => {
    const e = new env.window.KeyboardEvent(phase, { code, key: code, bubbles: true, cancelable: true, ...options });
    await dispatchDomEvent(editor, e);
    return e.defaultPrevented;
  };
  const insert = (data: string) => {
    editor.value = data;
    return dispatchDomEvent(editor, new env.window.InputEvent('input', { inputType: 'insertText', data, bubbles: true }));
  };
  const emit = (event: Omit<SunshineEvent, 'sessionId' | 'hostId'>) =>
    listener?.({ ...event, sessionId: 'input', hostId: 'pc' });
  const lockPointer = () => {
    let locked: Element | null = null;
    Object.defineProperties(env.document, {
      pointerLockElement: { get: () => locked, configurable: true },
      exitPointerLock: { value: () => { locked = null; }, configurable: true },
    });
    node.requestPointerLock = async () => {
      locked = node;
      env.document.dispatchEvent(new env.window.Event('pointerlockchange'));
    };
  };
  return {
    ...env, editor, node, focus, key, insert, emit, lockPointer, releaseInput, frame: () => frame(0),
    update: (props: React.ComponentProps<typeof Probe>) => renderer.render(<Probe {...props} />),
    stallNext: (response: Promise<void>) => sent.mock.mockImplementationOnce(() => response),
    events: () => sent.mock.calls.map(call => call.arguments[1]),
    release: () => emit({ type: 'release' }),
  };
}

for (const applicationWindow of [false, true]) {
  test(`Mac host ${applicationWindow ? 'app' : 'desktop'} retains Command editing and distinct Control/Option gestures`, async t => {
    const { focus, key, events, editor, node, window } = await nativeInput(t, { applicationWindow, macHost: true });
    await focus();
    const start = events().length;
    await key('KeyC', { metaKey: true });
    await key('ArrowLeft', { metaKey: true });
    await key('KeyZ', { metaKey: true, shiftKey: true });
    await dispatchDomEvent(editor, new window.Event('paste', { bubbles: true, cancelable: true }));
    await key('ControlLeft', { ctrlKey: true });
    await key('KeyC', { ctrlKey: true });
    await key('KeyC', { ctrlKey: true }, 'keyup');
    await key('ControlLeft', {}, 'keyup');
    await key('KeyV', { ctrlKey: true }); // Ctrl already down when this window regained focus.
    await key('AltLeft', { altKey: true });
    await key('ArrowRight', { altKey: true });
    await key('ArrowRight', { altKey: true }, 'keyup');
    await key('AltLeft', {}, 'keyup');
    for (const options of [{ metaKey: true }, { altKey: true }, { ctrlKey: true }]) {
      for (const type of ['pointerdown', 'pointerup']) {
        await dispatchDomEvent(node, new window.MouseEvent(type, { ...options, clientX: 450, clientY: 250 }));
      }
    }
    assert.deepEqual(events().slice(start).flatMap<number | string>(e => e.type === 'key' ? [e.down ? e.vk : -e.vk]
      : e.type === 'button' ? [e.down ? 'down' : 'up'] : []), [
      91, 67, -67, -91, 91, 37, -37, -91, 91, 160, 90, -90, -160, -91,
      91, 86, -86, -91, 162, 67, -67, -162, 162, 86, -86, -162, 164, 39, -39, -164,
      91, 'down', 'up', -91, 164, 'down', 'up', -164, 162, 'down', 'up', -162,
    ]);
  });
}

for (const native of [false, true]) test(`${native ? 'TD Remote' : 'Sunshine'} right-edge preedit grows left and follows the next click`, async t => {
  const { node, editor, window, focus } = await nativeInput(t, { native, applicationWindow: native });
  Object.defineProperties(node, { clientWidth: { value: 960 }, clientHeight: { value: 540 } });
  Object.defineProperties(editor, { offsetWidth: { value: 48 }, offsetHeight: { value: 28 } });
  node.scrollLeft = 110;
  node.scrollTop = 40;
  for (const type of ['pointerdown', 'pointerup']) {
    await dispatchDomEvent(node, new window.MouseEvent(type, { clientX: 930, clientY: 530 }));
  }
  await dispatchDomEvent(editor, new window.CompositionEvent('compositionstart'));
  assert.equal(editor.style.left, 'auto');
  assert.equal(editor.style.right, '-88px');
  assert.equal(editor.style.top, '526px');
  await dispatchDomEvent(editor, new window.CompositionEvent('compositionend', { data: '' }));
  await focus();
  assert.equal(editor.style.right, '');
  assert.equal(editor.style.left, '590px');
});

test('Mac application editing sends local text once without physical keys for the Windows IME', async t => {
  const { focus, document, window, editor, key, insert, emit, events } = await nativeInput(t, { applicationWindow: true });
  await focus();
  const start = events().length;
  assert.equal(isTargetInsideRemoteDesktopCapture(editor), true);
  // A document-level plugin keybinding must not cancel the default text edit.
  document.addEventListener('keydown', e => e.preventDefault());
  const source = 'const sum = 42;';
  for (const ch of source) {
    const code = ch === ' ' ? 'Space' : ch === '=' ? 'Equal' : ch === ';' ? 'Semicolon'
      : /\d/.test(ch) ? 'Digit' + ch : 'Key' + ch.toUpperCase();
    assert.equal(await key(code, { key: ch }), false);
    await insert(ch);
    await key(code, { key: ch }, 'keyup');
  }
  await dispatchDomEvent(editor, new window.CompositionEvent('compositionstart'));
  await key('KeyN', { key: 'n', isComposing: true });
  await insert('ni');
  await key('Space', { key: ' ', isComposing: true });
  await dispatchDomEvent(editor, new window.CompositionEvent('compositionend', { data: '你' }));
  await insert('你');
  assert.equal(await key('Space', { key: ' ', keyCode: 229 }), true);
  await insert(' ');
  await key('Space', { key: ' ' }, 'keyup');
  await insert(' ');
  await insert('你');
  assert.equal(await key('Space', { key: ' ' }), false);
  await insert(' ');
  await key('Space', { key: ' ' }, 'keyup');
  assert.deepEqual(events().slice(start), [...source, '你', ' ', '你', ' '].map(text => ({ type: 'text', text })));
  assert.equal(editor.value, '');
  await key('KeyA', { key: 'a' });
  await insert('a');
  emit({ type: 'video' });
  emit({ type: 'ready' });
  assert.equal(await key('KeyA', { key: 'a', repeat: true }), true);
  await key('KeyA', { key: 'a' }, 'keyup');
  assert.deepEqual(events().slice(-3), [{ type: 'text', text: 'a' }, { type: 'blur' }, { type: 'focus' }]);
});

for (const native of [false, true]) test(`Mac ${native ? 'TD Remote' : 'Sunshine'} suppresses IME echoes but forwards the next physical space`, async t => {
  const { focus, window, editor, key, insert, events } = await nativeInput(t, { native });
  await focus();
  const start = events().length;
  const prevented: boolean[] = [];
  for (let n = 0; n < 2; n++) {
    await dispatchDomEvent(editor, new window.CompositionEvent('compositionstart'));
    await insert('zhongwen');
    await dispatchDomEvent(editor, new window.CompositionEvent('compositionend', { data: '中文' }));
    await insert('中文');
    prevented.push(await key('Space', { key: ' ', keyCode: 229 }));
    await insert(' ');
    await key('Space', { key: ' ' }, 'keyup');
  }
  await insert('。');
  assert.equal(await key('Space', { key: ' ' }), true);
  await key('Space', { key: ' ' }, 'keyup');
  assert.deepEqual(events().slice(start), [
    { type: 'text', text: '中文' }, { type: 'text', text: '中文' }, { type: 'text', text: '。' },
    { type: 'key', vk: 32, down: true, modifiers: 0 }, { type: 'key', vk: 32, down: false, modifiers: 0 },
  ]);
  assert.deepEqual(prevented, [true, true]);
});

test('Mac application Shift, Option symbols, repeats and dead keys do not leak physical key events', async t => {
  const { focus, key, insert, events } = await nativeInput(t, { applicationWindow: true });
  await focus();
  const start = events().length;
  await key('ShiftLeft', { shiftKey: true });
  assert.equal(await key('Digit1', { key: '!', shiftKey: true }), false);
  await insert('!');
  assert.equal(await key('Digit1', { key: '!', shiftKey: true, repeat: true }), false);
  await insert('!');
  await key('Digit1', { shiftKey: true }, 'keyup');
  await key('ShiftLeft', {}, 'keyup');
  await key('AltLeft', { altKey: true });
  assert.equal(await key('KeyM', { key: 'µ', altKey: true }), false);
  await insert('µ');
  await key('KeyM', { altKey: true }, 'keyup');
  assert.equal(await key('KeyE', { key: 'Dead', altKey: true }), false);
  await key('KeyE', { altKey: true }, 'keyup');
  await key('AltLeft', {}, 'keyup');
  await key('KeyE', { key: 'é' });
  await insert('é');
  await key('KeyE', {}, 'keyup');
  assert.deepEqual(events().slice(start), ['!', '!', 'µ', 'é'].map(text => ({ type: 'text', text })));
});

test('Mac application Ctrl shortcuts survive a missing modifier down after switching focus', async t => {
  const { focus, key, events } = await nativeInput(t, { applicationWindow: true });
  await focus();
  for (const code of ['KeyA', 'KeyZ']) {
    const shiftKey = code === 'KeyZ';
    assert.equal(await key(code, { key: code.slice(-1), ctrlKey: true, shiftKey }), true);
    await key(code, { ctrlKey: true, shiftKey }, 'keyup');
  }
  await key('ControlLeft', {}, 'keyup');
  assert.deepEqual(events().flatMap(e => e.type === 'key' ? [e.down ? e.vk : -e.vk] : []), [
    162, 65, -65, -162, 162, 160, 90, -90, -160, -162,
  ]);
});

test('Mac application editing keeps physical chords, navigation, selection and local Command mappings', async t => {
  const { focus, key, node, window, events } = await nativeInput(t, { applicationWindow: true });
  await focus();
  const pair = async (code: string, flags: KeyboardEventInit = {}) => {
    assert.equal(await key(code, flags), true);
    await key(code, flags, 'keyup');
  };
  await key('ControlLeft', { ctrlKey: true });
  await pair('Tab', { ctrlKey: true });
  await pair('KeyS', { ctrlKey: true, key: 's' });
  await key('ControlLeft', {}, 'keyup');
  await key('AltLeft', { altKey: true });
  await pair('KeyF', { key: 'f', altKey: true });
  await key('AltLeft', {}, 'keyup');
  await key('ShiftLeft', { shiftKey: true });
  await pair('ArrowLeft', { shiftKey: true });
  await key('ShiftLeft', {}, 'keyup');
  await pair('F5');
  await pair('Escape');
  await key('MetaLeft', { metaKey: true });
  await key('ShiftLeft', { shiftKey: true, metaKey: true });
  assert.equal(await key('KeyP', { metaKey: true, shiftKey: true, key: 'P', keyCode: 229 }), true);
  await key('ShiftLeft', { metaKey: true }, 'keyup');
  await key('MetaLeft', {}, 'keyup');
  assert.equal(await key('KeyQ', { metaKey: true, key: 'q' }), false);
  assert.deepEqual(events().flatMap(e => e.type === 'key' ? [e.down ? e.vk : -e.vk] : []), [
    162, 9, -9, 83, -83, -162, 164, 70, -70, -164, 160, 37, -37, -160,
    116, -116, 27, -27, 162, 160, 80, -80, -160, -162,
  ]);
  const start = events().length;
  await key('ShiftLeft', { shiftKey: true });
  for (const phase of ['pointerdown', 'pointerup']) {
    await dispatchDomEvent(node, new window.MouseEvent(phase, { shiftKey: true, clientX: 320, clientY: 240 }));
  }
  await key('ShiftLeft', {}, 'keyup');
  assert.deepEqual(events().slice(start).map(e => e.type), ['key', 'move', 'button', 'move', 'button', 'key']);
});

test('Mac application Command-click follows a definition and Shift-click extends selection on first focus', async t => {
  const { node, window, key, events } = await nativeInput(t, { applicationWindow: true });
  const mouse = (phase: string, flags: MouseEventInit) => dispatchDomEvent(node,
    new window.MouseEvent(phase, { clientX: 320, clientY: 240, ...flags }));
  const keysAndButtons = () => events().flatMap(e => e.type === 'key' ? [e.down ? e.vk : -e.vk]
    : e.type === 'button' ? [e.down ? e.button : -e.button] : []);
  // The user held both modifiers before the editor got keyboard focus.
  await mouse('pointerdown', { metaKey: true, shiftKey: true });
  await mouse('pointerup', { metaKey: true, shiftKey: true });
  assert.deepEqual(keysAndButtons(), [162, 160, 1, -1, -160, -162]);
  await mouse('pointerdown', { metaKey: true });
  await key('MetaLeft', {}, 'keyup');
  await mouse('pointerup', {});
  assert.deepEqual(keysAndButtons().slice(6), [162, 1, -162, -1]);
  // Never release the user's actual Ctrl on mouseup, even when it arrived mid-drag.
  await key('ControlRight', { ctrlKey: true });
  await mouse('pointerdown', { ctrlKey: true });
  await mouse('pointerup', { ctrlKey: true });
  assert.deepEqual(keysAndButtons().slice(10), [163, 1, -1]);
  await key('ControlRight', {}, 'keyup');
  await mouse('pointerdown', { metaKey: true });
  await key('ControlLeft', { ctrlKey: true, metaKey: true });
  await key('MetaLeft', { ctrlKey: true }, 'keyup');
  await mouse('pointerup', { ctrlKey: true });
  assert.deepEqual(keysAndButtons().slice(13), [-163, 162, 1, -1]);
  await key('ControlLeft', {}, 'keyup');
  assert.deepEqual(keysAndButtons().slice(17), [-162]);
});

for (const variant of ['desktop', 'game', 'locked', 'forwarded'] as const) {
  test('Mac ' + variant + ' input keeps physical characters and spaces', async t => {
    const { focus, key, events, lockPointer } = await nativeInput(t, {
      remoteKeys: variant === 'forwarded', applicationWindow: variant !== 'desktop', gameWindow: variant === 'game', lockMouse: variant === 'locked',
    });
    if (variant === 'locked') lockPointer();
    await focus();
    for (const [code, ch] of [['KeyW', 'w'], ['Space', ' ']]) {
      assert.equal(await key(code, { key: ch }), true);
      await key(code, { key: ch }, 'keyup');
    }
    assert.deepEqual(events().flatMap(e => e.type === 'key' ? [e.down ? e.vk : -e.vk] : []), [87, -87, 32, -32]);
  });
}

test('Mac editing maps Command without borrowing the system clipboard or leaking a missing keyup', async t => {
  const { focus, window, editor, key, events } = await nativeInput(t);
  await focus();
  const command = { metaKey: true };
  await key('MetaLeft', command);
  assert.equal(await key('KeyV', command), true);
  assert.equal(await key('KeyV', { ...command, repeat: true }), true);
  // WebKit may omit the letter keyup and send only Command release.
  await key('MetaLeft', {}, 'keyup');
  await key('KeyV');
  await key('KeyV', {}, 'keyup');
  assert.equal(await key('KeyQ', command), false);
  assert.equal(await key('KeyW', command), false);
  const menuPaste = new window.Event('paste', { bubbles: true, cancelable: true });
  await dispatchDomEvent(editor, menuPaste);
  assert.equal(menuPaste.defaultPrevented, true);
  const paste = [[162, true, 2], [86, true, 2], [86, false, 2], [162, false, 0]];
  assert.deepEqual(events().flatMap(e => e.type === 'key' ? [[e.vk, e.down, e.modifiers]] : []),
    [...paste, [86, true, 0], [86, false, 0], ...paste]);
  assert.equal(editor.value, '');
});

test('physical Control and explicit system-key forwarding keep their own Windows key codes', async t => {
  const { key, focus, events } = await nativeInput(t, { remoteKeys: true });
  await focus();
  for (const [code, options] of [['ControlLeft', { ctrlKey: true }], ['MetaLeft', { metaKey: true }]] as const) {
    await key(code, options);
    await key('KeyC', options);
    await key('KeyC', options, 'keyup');
    await key(code, {}, 'keyup');
  }
  assert.deepEqual(events().flatMap(e => e.type === 'key' && e.down ? [[e.vk, e.modifiers]] : []),
    [[162, 2], [67, 2], [91, 24], [67, 8]]);
});

test('Mac Edit > Paste after app switching resumes only the focused editing session once', async t => {
  const { node, document, editor, window, focus, events, release } = await nativeInput(t);
  let focused = true;
  Object.defineProperty(document, 'hasFocus', { value: () => focused, configurable: true });
  const paste = async (consumed = false) => {
    const event = new window.Event('paste', { bubbles: true, cancelable: true });
    if (consumed) event.preventDefault();
    await dispatchDomEvent(editor, event);
    return event.defaultPrevented;
  };
  await focus();
  assert.equal(isTargetInsideRemoteDesktopCapture(editor), false);
  focused = false;
  await dispatchDomEvent(window, new window.Event('blur'));
  const start = events().length;
  assert.equal(await paste(), false);
  focused = true;
  await dispatchDomEvent(window, new window.Event('focus'));
  await paste(true);
  node.setAttribute('inert', '');
  assert.equal(await paste(), false);
  node.removeAttribute('inert');
  assert.equal(events().length, start);
  assert.equal(await paste(), true);
  assert.deepEqual(events().slice(start), [
    { type: 'focus' },
    { type: 'key', vk: 162, down: true, modifiers: 2 }, { type: 'key', vk: 86, down: true, modifiers: 2 },
    { type: 'key', vk: 86, down: false, modifiers: 2 }, { type: 'key', vk: 162, down: false, modifiers: 0 },
  ]);
  await dispatchDomEvent(editor, new window.CompositionEvent('compositionstart'));
  assert.equal(await paste(), false);
  await dispatchDomEvent(window, new window.Event('blur'));
  release();
  await dispatchDomEvent(window, new window.Event('focus'));
  assert.equal(await paste(), false);
  assert.deepEqual(events().slice(start + 5), [{ type: 'blur' }]);
});

test('view-only Mac sessions ignore edit menu actions even if the IME editor receives focus', async t => {
  const { focus, editor, window, events } = await nativeInput(t, { viewOnly: true });
  await focus();
  editor.focus();
  await dispatchDomEvent(window, new window.Event('blur'));
  await dispatchDomEvent(window, new window.Event('focus'));
  const paste = new window.Event('paste', { bubbles: true, cancelable: true });
  await dispatchDomEvent(editor, paste);
  assert.equal(paste.defaultPrevented, false);
  assert.deepEqual(events(), []);
});

test('Mac app switching resumes on a fresh gesture, never a held key, stale composition or explicit release', async t => {
  const { editor, window, key, focus, events, release } = await nativeInput(t);
  await focus();
  await key('KeyW');
  await dispatchDomEvent(editor, new window.CompositionEvent('compositionstart'));
  await dispatchDomEvent(window, new window.Event('blur'));
  await dispatchDomEvent(window, new window.Event('focus'));
  await dispatchDomEvent(editor, new window.CompositionEvent('compositionend', { data: '过期' }));
  await key('KeyW', { repeat: true });
  await key('KeyW', {}, 'keyup');
  assert.equal(events().at(-1)?.type, 'blur');
  await dispatchDomEvent(editor, new window.CompositionEvent('compositionstart'));
  await key('Space', { key: ' ', isComposing: true });
  await dispatchDomEvent(editor, new window.CompositionEvent('compositionend', { data: '中文' }));
  await key('Space', { key: ' ', keyCode: 229 });
  await key('Space', {}, 'keyup');
  assert.deepEqual(events().slice(-3), [{ type: 'blur' }, { type: 'focus' }, { type: 'text', text: '中文' }]);
  release();
  await key('KeyA');
  assert.equal(events().at(-1)?.type, 'blur');
});

test('returning to the same Mac app editor arms only Edit, even after WebKit occlusion', async t => {
  const { editor, window, document, key, focus, events, release, emit, releaseInput } = await nativeInput(t, { applicationWindow: true });
  await focus();
  let hidden = true;
  Object.defineProperty(document, 'hidden', { get: () => hidden, configurable: true });
  const start = events().length;
  // Layout observes visibility before the input hook and can run again while hidden.
  releaseInput.current?.();
  await dispatchDomEvent(document, new window.Event('visibilitychange'));
  releaseInput.current?.();
  await dispatchDomEvent(window, new window.Event('blur'));
  await dispatchDomEvent(window, new window.Event('focus'));
  assert.deepEqual(events().slice(start), [{ type: 'blur' }]);
  hidden = false;
  await dispatchDomEvent(document, new window.Event('visibilitychange'));
  await dispatchDomEvent(window, new window.Event('focus'));
  await key('KeyW', { repeat: true });
  await key('KeyW', {}, 'keyup');
  assert.deepEqual(events().slice(start), [{ type: 'blur' }, { type: 'focus', editOnly: true }]);
  assert.equal(isTargetInsideRemoteDesktopCapture(editor), false);
  emit({ type: 'windowActivated' });
  await dispatchDomEvent(window, new window.Event('focus'));
  assert.deepEqual(events().slice(start + 2), [{ type: 'focus', editOnly: true }]);
  // A different local field ends the old editor's ownership.
  const other = document.createElement('input');
  document.body.appendChild(other);
  other.focus();
  await dispatchDomEvent(window, new window.Event('focus'));
  editor.focus();
  await key('KeyW');
  assert.deepEqual(events().slice(start + 3), [{ type: 'blur' }]);
  await focus();
  await dispatchDomEvent(window, new window.Event('blur'));
  await dispatchDomEvent(window, new window.Event('focus'));
  assert.deepEqual(events().at(-1), { type: 'focus', editOnly: true });
  release();
  emit({ type: 'windowActivated' });
  await dispatchDomEvent(window, new window.Event('focus'));
  assert.equal(events().at(-1)?.type, 'blur');
});

test('native format changes discard stale IPC, IME and gestures before resuming only once', async t => {
  const { focus, editor, key, window, node, emit, stallNext, events } = await nativeInput(t);
  await focus();
  const start = events().length;
  let reject!: (error: Error) => void;
  stallNext(new Promise<void>((_, fail) => { reject = fail; }));
  await key('KeyW');
  await key('KeyA'); // Queued behind an IPC reply from the old format.
  await dispatchDomEvent(editor, new window.CompositionEvent('compositionstart'));
  emit({ type: 'video' });
  emit({ type: 'video' });
  assert.equal(editor.dataset.composing, undefined);
  await key('KeyB');
  await focus();
  await dispatchDomEvent(node, new window.WheelEvent('wheel', { clientX: 400, clientY: 290, deltaY: 100 }));
  await dispatchDomEvent(editor, new window.Event('paste', { bubbles: true, cancelable: true }));
  emit({ type: 'ready' });
  emit({ type: 'ready' });
  reject(new Error('old format'));
  await dispatchDomEvent(editor, new window.CompositionEvent('compositionend', { data: '旧画面' }));
  await key('KeyW', { repeat: true });
  await key('KeyW', {}, 'keyup');
  await key('KeyB', {}, 'keyup');
  await key('KeyD');
  assert.deepEqual(events().slice(start), [
    { type: 'key', vk: 87, down: true, modifiers: 0 },
    { type: 'blur' }, { type: 'focus' }, { type: 'key', vk: 68, down: true, modifiers: 0 },
  ]);
});

for (const native of [false, true]) test(`a new ${native ? 'TD Remote' : 'Sunshine'} generation retires held keys and IME without stealing focus`, async t => {
  const { focus, editor, key, window, emit, events } = await nativeInput(t, { native });
  const ready = (desktopGeneration: number) => emit({ type: 'ready', desktopGeneration });
  await focus();
  const start = events().length;
  await key('KeyW');
  ready(7);
  emit({ type: 'ready' });
  ready(7);
  await dispatchDomEvent(editor, new window.CompositionEvent('compositionstart'));
  assert.deepEqual(events().slice(start), [{ type: 'key', vk: 87, down: true, modifiers: 0 }]);
  ready(8);
  ready(8);
  assert.equal(editor.dataset.composing, undefined);
  await dispatchDomEvent(editor, new window.CompositionEvent('compositionend', { data: '旧画面' }));
  await key('KeyW', { repeat: true });
  await key('KeyW', {}, 'keyup');
  await key('KeyD');
  assert.deepEqual(events().slice(start + 1), [
    { type: 'blur' }, { type: 'focus' }, { type: 'key', vk: 68, down: true, modifiers: 0 },
  ]);
  emit({ type: 'video' });
  ready(9);
  ready(9);
  await key('KeyD', {}, 'keyup');
  assert.deepEqual(events().slice(start + 4), [{ type: 'blur' }, { type: 'focus' }]);
  await dispatchDomEvent(window, new window.Event('blur'));
  ready(10);
  await key('KeyW');
  assert.deepEqual(events().slice(start + 6), [{ type: 'blur' }]);
  await focus();
  const count = events().length;
  emit({ type: 'patch', patch: { viewOnly: true } });
  ready(11);
  await focus();
  assert.deepEqual(events().slice(count), [{ type: 'blur' }]);
});

for (const native of [false, true]) test(`the first ${native ? 'TD Remote' : 'Sunshine'} ready establishes the decoder generation before input`, async t => {
  const { update, focus, emit, events, node, releaseInput } = await nativeInput(t, { native });
  assert.equal(typeof releaseInput.current, 'function');
  assert.equal((node as HTMLElement).style.cursor, '');
  await update({ enabled: false });
  emit({ type: 'ready', desktopGeneration: 3 });
  await update({ enabled: true });
  await focus();
  const start = events().length;
  emit({ type: 'ready', desktopGeneration: 4 });
  await new Promise(resolve => setTimeout(resolve, 0));
  assert.deepEqual(events().slice(start), [{ type: 'blur' }, { type: 'focus' }]);
});

test('native video renewal retains a live lock, discards drags and waits for an idle controller', async t => {
  const { focus, key, editor, node, document, window, emit, frame, events, lockPointer } =
    await nativeInput(t, { lockMouse: true, gamepad: true });
  const trigger = { pressed: false };
  const device = { index: 0, connected: true, mapping: 'standard', axes: [], buttons: [trigger] };
  Object.defineProperty(navigator, 'getGamepads', { configurable: true, value: () => [device] });
  const sample = async () => { frame(); await new Promise(resolve => setTimeout(resolve, 0)); };
  const drag = () => {
    const event = new window.MouseEvent('pointermove', { buttons: 1 });
    Object.defineProperties(event, { movementX: { value: 7 }, movementY: { value: -2 } });
    return dispatchDomEvent(node, event);
  };
  lockPointer();
  await focus();
  emit({ type: 'ready', desktopGeneration: 1 });
  trigger.pressed = true;
  await sample();
  await dispatchDomEvent(node, new window.MouseEvent('pointerdown', { buttons: 1 }));
  await drag();
  const start = events().length;
  emit({ type: 'video' });
  await sample();
  await drag();
  assert.equal(document.pointerLockElement, node);
  assert.deepEqual(events().slice(start), [{ type: 'blur' }]);
  emit({ type: 'ready', desktopGeneration: 2 });
  await drag();
  await dispatchDomEvent(node, new window.MouseEvent('pointerup'));
  await sample();
  assert.equal(document.activeElement, editor);
  assert.equal(document.pointerLockElement, node);
  assert.deepEqual(events().slice(start), [{ type: 'blur' }, { type: 'focus' }]);
  trigger.pressed = false;
  await sample();
  trigger.pressed = true;
  await sample();
  assert.deepEqual(events().slice(start + 2).map(e => e.type === 'gamepad' && e.pad?.buttons), [0, 4096]);
  emit({ type: 'ready', desktopGeneration: 3 });
  await sample();
  assert.equal(document.pointerLockElement, node);
  assert.deepEqual(events().slice(start + 4), [{ type: 'blur' }, { type: 'focus' }]);
  emit({ type: 'video' });
  await key('ShiftLeft', { ctrlKey: true, altKey: true, shiftKey: true });
  emit({ type: 'ready' });
  await key('KeyW');
  assert.equal(document.pointerLockElement, null);
  assert.equal(events().at(-1)?.type, 'blur');
});

test('ready never reclaims control after release, pause, grant loss, focus change or a new target', async t => {
  const { focus, emit, key, document, window, events, update, editor } = await nativeInput(t);
  const permissions = { input: false, sound: false, assistant: false, gamepad: false };
  const other = document.createElement('button');
  document.body.appendChild(other);
  emit({ type: 'video' });
  await focus();
  emit({ type: 'ready' });
  await key('KeyA');
  assert.deepEqual(events(), [], 'a click before the first usable frame cannot acquire a session');
  for (const cancel of [
    () => emit({ type: 'release' }),
    () => { emit({ type: 'pause', paused: true }); emit({ type: 'pause', paused: false }); },
    () => { emit({ type: 'grant', permissions }); emit({ type: 'grant', permissions: { ...permissions, input: true } }); },
    () => { other.focus(); editor.focus(); },
    () => window.dispatchEvent(new window.Event('blur')),
    () => emit({ type: 'detached' }),
    () => emit({ type: 'patch', patch: { viewOnly: true } }),
  ]) {
    await focus();
    const start = events().length;
    emit({ type: 'video' });
    cancel();
    emit({ type: 'ready' });
    await key('KeyW');
    assert.deepEqual(events().slice(start), [{ type: 'blur' }]);
  }
  const count = events().length;
  await focus();
  assert.equal(events().length, count, 'a confirmed view-only setting blocks clicks before React rerenders');
  emit({ type: 'patch', patch: { viewOnly: false } });
  await focus();
  assert.equal(events().at(-1)?.type, 'button');
  emit({ type: 'video' });
  await update({ sourceKey: 'another-window' });
  const next = document.querySelector('textarea')!;
  assert.notEqual(next, editor);
  next.focus();
  emit({ type: 'ready' });
  await dispatchDomEvent(next, new window.KeyboardEvent('keydown', { code: 'KeyB' }));
  assert.equal(events().at(-1)?.type, 'blur');
});

test('Mac game surfaces keep physical WASD and Escape under a Chinese input source', async t => {
  const { editor, window, key, focus, events } = await nativeInput(t, { gameWindow: true });
  await focus();
  assert.equal(editor.readOnly, true);
  await dispatchDomEvent(editor, new window.CompositionEvent('compositionstart'));
  for (const code of ['KeyW', 'KeyD', 'Escape']) {
    assert.equal(await key(code, { keyCode: 229, isComposing: true }), true);
  }
  await key('KeyW', { repeat: true, keyCode: 229 });
  await dispatchDomEvent(editor, new window.CompositionEvent('compositionend', { data: '误输入' }));
  await dispatchDomEvent(window, new window.Event('blur'));
  assert.deepEqual(events().slice(-5), [
    { type: 'key', vk: 87, down: true, modifiers: 0 }, { type: 'key', vk: 68, down: true, modifiers: 0 },
    { type: 'key', vk: 27, down: true, modifiers: 0 }, { type: 'keyRepeat', vk: 87, modifiers: 0 },
    { type: 'blur' },
  ]);
});

test('Alt+M belongs only to the active Mac game editor, never its toolbar or a released window', async t => {
  const { editor, node, document, window, key, focus, events, release } = await nativeInput(t, { gameWindow: true });
  const toolbar = document.createElement('button');
  node.appendChild(toolbar);
  assert.equal(isTargetInsideRemoteDesktopCapture(editor), false);
  await focus();
  assert.equal(isTargetInsideRemoteDesktopCapture(toolbar), false);
  const captures: boolean[] = [];
  window.addEventListener('keydown', event => {
    if (event.code === 'KeyM') captures.push(isTargetInsideRemoteDesktopCapture(event.target, () => event.composedPath()));
  }, { capture: true });
  await key('AltLeft', { altKey: true });
  await key('KeyM', { key: 'm', altKey: true });
  await key('KeyM', { key: 'm', altKey: true }, 'keyup');
  await key('AltLeft', {}, 'keyup');
  assert.deepEqual(captures, [true]);
  assert.deepEqual(events().slice(-4), [
    { type: 'key', vk: 164, down: true, modifiers: 4 }, { type: 'key', vk: 77, down: true, modifiers: 4 },
    { type: 'key', vk: 77, down: false, modifiers: 4 }, { type: 'key', vk: 164, down: false, modifiers: 0 },
  ]);
  await dispatchDomEvent(window, new window.Event('blur'));
  assert.equal(isTargetInsideRemoteDesktopCapture(editor), false);
  await dispatchDomEvent(window, new window.Event('focus'));
  await key('AltLeft', { altKey: true });
  assert.equal(isTargetInsideRemoteDesktopCapture(editor), true);
  release();
  assert.equal(isTargetInsideRemoteDesktopCapture(editor), false);
});

test('native pointer lock marks each press after aim including idle and chorded clicks, never on release', async t => {
  const { node, editor, document, window, focus, events, lockPointer } = await nativeInput(t, { lockMouse: true });
  lockPointer();
  await focus();
  assert.deepEqual(events(), [{ type: 'focus' }], 'the lock gesture itself must not click');
  assert.equal(isTargetInsideRemoteDesktopCapture(editor), true);
  const mouse = (type: string, button: number, buttons: number, dx = 0, dy = 0) => {
    const event = new window.MouseEvent(type, { button, buttons });
    Object.defineProperties(event, {
      pointerType: { value: 'mouse' }, movementX: { value: dx }, movementY: { value: dy },
    });
    return dispatchDomEvent(node, event);
  };
  await mouse('pointerdown', 0, 1);
  await mouse('pointermove', 2, 3, 18, -2);
  await mouse('pointermove', 2, 1);
  await mouse('pointermove', 2, 3);
  await mouse('pointermove', 2, 1);
  await mouse('pointerup', 0, 0);
  await mouse('pointermove', -1, 0, -7, 3);
  await mouse('pointerdown', 0, 1);
  await mouse('pointerup', 0, 0);
  const marker = { type: 'relative', delta: [0, 0] };
  assert.deepEqual(events().slice(1), [
    marker, { type: 'button', button: 1, down: true },
    { type: 'relative', delta: [18, -2] }, marker, { type: 'button', button: 3, down: true },
    { type: 'button', button: 3, down: false },
    marker, { type: 'button', button: 3, down: true }, { type: 'button', button: 3, down: false },
    { type: 'button', button: 1, down: false },
    { type: 'relative', delta: [-7, 3] }, marker, { type: 'button', button: 1, down: true },
    { type: 'button', button: 1, down: false },
  ]);
  await dispatchDomEvent(window, new window.Event('blur'));
  assert.equal(isTargetInsideRemoteDesktopCapture(editor), false);
  assert.equal(document.pointerLockElement, null);
});

test('a TD Remote menu releases mouse lock and stale keystrokes even when focus stays on the editor', async t => {
  const { editor, document, key, focus, lockPointer, releaseInput, events, update } = await nativeInput(t, { lockMouse: true });
  lockPointer();
  await focus();
  await key('KeyW');
  assert.ok(document.pointerLockElement);
  const start = events().length;
  releaseInput.current?.();
  assert.equal(document.pointerLockElement, null);
  assert.equal(isTargetInsideRemoteDesktopCapture(editor), false);
  await key('KeyW', { repeat: true });
  await key('KeyW', {}, 'keyup');
  assert.deepEqual(events().slice(start), [{ type: 'blur' }]);
  await focus();
  assert.equal(events().at(-1)?.type, 'focus');
  await update({ enabled: false });
  assert.equal(releaseInput.current, null);
});

for (const native of [false, true]) test(`${native ? 'TD Remote' : 'Sunshine'} relative mouse retains fine movements without leaking across focus changes`, async t => {
  const { node, window, focus, frame, events, lockPointer } = await nativeInput(t, { native, lockMouse: true });
  lockPointer();
  await focus();
  const aim = async (x: number, y: number) => {
    const e = new window.MouseEvent('pointermove', { button: -1 });
    Object.defineProperties(e, { movementX: { value: x }, movementY: { value: y } });
    await dispatchDomEvent(node, e);
  };
  const moves = () => events().flatMap(e => e.type === 'relative' ? [e.delta] : []);
  for (let i = 0; i < 4; ++i) {
    await aim(0.25, -0.25);
    if (i < 2) frame();
  }
  frame();
  await dispatchDomEvent(node, new window.MouseEvent('pointerover'));
  assert.deepEqual(moves().reduce(([x, y], [dx, dy]) => [x + dx, y + dy], [0, 0]), [1, -1]);
  assert.ok(moves().every(([x, y]) => x || y), 'only a button can create a zero movement marker');
  const count = moves().length;
  await aim(0.25, -0.25);
  frame();
  await dispatchDomEvent(window, new window.Event('blur'));
  await focus();
  await aim(0.75, -0.75);
  frame();
  await dispatchDomEvent(node, new window.MouseEvent('pointerover'));
  assert.equal(moves().length, count);
});

test('the local release chord takes effect before any supervisor reply', async t => {
  const { key, focus, events } = await nativeInput(t, { gameWindow: true });
  await focus();
  await key('ControlLeft', { ctrlKey: true });
  await key('AltLeft', { ctrlKey: true, altKey: true });
  await key('ShiftLeft', { ctrlKey: true, altKey: true, shiftKey: true });
  await key('KeyW');
  assert.deepEqual(events().slice(-3), [
    { type: 'key', vk: 162, down: true, modifiers: 2 },
    { type: 'key', vk: 164, down: true, modifiers: 6 },
    { type: 'blur' },
  ]);
});

test('Mac trackpad retains fractional motion on both axes and ignores letterbox borders', async t => {
  const { node, window, focus, events } = await nativeInput(t);
  await focus();
  node.getBoundingClientRect = () => new window.DOMRect(0, 0, 960, 760);
  for (const clientY of [30, 240, 240, 240, 240]) {
    await dispatchDomEvent(node, new window.WheelEvent('wheel', { clientX: 320, clientY, deltaX: 0.25, deltaY: 0.25 }));
  }
  const total = [0, 0];
  for (const e of events()) if (e.type === 'scroll') { total[0] += e.horizontal; total[1] += e.vertical; }
  assert.deepEqual(total, [1, -1]);
});

test('switching Mac game views waits for neutral on each held controller independently', async t => {
  const { focus, events, frame } = await nativeInput(t, { gameWindow: true });
  const devices = [0, 1].map(index => ({
    index, connected: true, mapping: 'standard', axes: [], buttons: [{ pressed: index === 0 }],
  }));
  Object.defineProperty(navigator, 'getGamepads', { configurable: true, value: () => devices });
  await focus();
  const sample = async () => {
    frame();
    await new Promise(resolve => setTimeout(resolve, 0));
  };
  devices[1].buttons[0].pressed = true;
  await sample();
  const pressed = () => events().flatMap(e => e.type === 'gamepad' && e.pad?.buttons ? [e.slot] : []);
  assert.deepEqual(pressed(), [1]);
  devices[0].buttons[0].pressed = false;
  await sample();
  devices[0].buttons[0].pressed = true;
  await sample();
  assert.deepEqual(pressed(), [1, 0]);
});

for (const native of [false, true]) {
  test(`${native ? 'TD Remote' : 'Sunshine'} keeps four player slots and targets vibration across hotplug`, async t => {
    const { focus, events, frame, emit } = await nativeInput(t, { native, gamepad: true, rumble: true });
    const players = [1, 3, 4, 7, 9].map(index => ({
      index, connected: true, mapping: 'standard', axes: [], buttons: [{ pressed: false }],
      vibrationActuator: { playEffect: t.mock.fn(async () => 'complete'), reset: t.mock.fn(async () => 'complete') },
    }));
    Object.defineProperty(navigator, 'getGamepads', { configurable: true, value: () => players });
    const sample = async () => { frame(); await new Promise(resolve => setImmediate(resolve)); };
    const pads = () => events().flatMap(e => e.type === 'gamepad' ? [[e.slot, e.pad?.buttons ?? null]] : []);
    const rumble = (slot: number) => emit({ type: 'rumble', slot, low: 65535, high: 10 });
    await focus();
    await sample();
    assert.deepEqual(pads(), [[0, 0], [1, 0], [2, 0], [3, 0]]);
    rumble(1);
    rumble(4);
    assert.deepEqual(players.map(p => p.vibrationActuator.playEffect.mock.callCount()), [0, 1, 0, 0, 0]);
    players[1].connected = false;
    players[3].buttons[0].pressed = players[4].buttons[0].pressed = true;
    await sample();
    assert.deepEqual(pads().slice(4), [[1, null], [3, 4096]]);
    assert.equal(players[1].vibrationActuator.reset.mock.callCount(), 1);
    rumble(1);
    assert.equal(players[4].vibrationActuator.playEffect.mock.callCount(), 0);
    players[4].buttons[0].pressed = false;
    await sample();
    assert.deepEqual(pads().at(-1), [1, 0]);
    rumble(1);
    assert.equal(players[4].vibrationActuator.playEffect.mock.callCount(), 1);
    if (native) {
      emit({ type: 'grant', permissions: { input: true, assistant: false, gamepad: false, sound: false } });
      rumble(1);
      assert.equal(players[4].vibrationActuator.reset.mock.callCount(), 1);
      assert.equal(players[4].vibrationActuator.playEffect.mock.callCount(), 1);
    }
  });
}

test('Sunshine waits for a held controller to rest, then forwards input and releases vibration on blur', async t => {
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
  await new Promise(resolve => setImmediate(resolve));
  assert.equal(sent.mock.calls.some(({ arguments: [, e] }) => e.type === 'gamepad'), false);
  rumble();
  assert.equal(motor.playEffect.mock.callCount(), 0);
  device.axes[0] = 0;
  device.buttons[0] = { pressed: false, value: 0 };
  frame(0);
  device.axes[0] = -1;
  device.buttons[0] = { pressed: true, value: 1 };
  // Plain Sunshine has a separate media lifecycle. Native video events
  // must never suspend this existing input stream.
  subscribe.mock.calls[0].arguments[1]({ type: 'video', sessionId: 'fixture', hostId: 'pc' });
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

for (const native of [true, false]) {
  test(`Mac app switch is local and cannot replay a held key (native=${native})`, async t => {
    const { key, focus, events, window, releaseInput } = await nativeInput(t, { native, remoteKeys: true });
    await focus();
    await key('KeyW');
    assert.equal(await key('Tab', { metaKey: true }), false);
    await dispatchDomEvent(window, new window.Event('blur'));
    await dispatchDomEvent(window, new window.Event('focus'));
    const after = events().length;
    assert.deepEqual(events().at(-1), { type: 'blur' });
    assert.equal(events().some(e => e.type === 'key' && e.vk === 9), false);
    await key('KeyW', { repeat: true });
    await key('KeyW', {}, 'keyup');
    assert.equal(events().length, after);
    await key('KeyA');
    assert.deepEqual(events().slice(after), [
      { type: 'focus' }, { type: 'key', vk: 65, modifiers: 0, down: true },
    ]);
    releaseInput.current?.();
    await key('KeyB');
    assert.deepEqual(events().at(-1), { type: 'blur' });
  });
}

test('Sunshine shows the Mac cursor outside active video and releases it on focus and permission changes', async t => {
  const { node, window, document, focus, key, emit, update, frame, events } = await nativeInput(t, { native: false });
  const cursor = () => (node as HTMLElement).style.cursor;
  node.getBoundingClientRect = () => new window.DOMRect(0, 0, 960, 740);
  const controls = document.createElement('div');
  controls.dataset.sunshineOverlay = '';
  node.appendChild(controls);
  const hover = (y: number, target = node) => dispatchDomEvent(target, new window.MouseEvent('pointermove',
    { clientX: 480, clientY: y, bubbles: true }));
  await hover(200);
  assert.equal(cursor(), '');
  assert.deepEqual(events(), []);
  await focus();
  assert.equal(cursor(), 'none');
  const start = events().length;
  await hover(200);
  await hover(50);
  assert.equal(cursor(), '');
  await dispatchDomEvent(node, new window.WheelEvent('wheel', { clientX: 480, clientY: 50, deltaY: 20 }));
  frame();
  await hover(200, controls);
  assert.equal(cursor(), '');
  await hover(200);
  assert.equal(cursor(), 'none');
  await dispatchDomEvent(node, new window.Event('pointerleave'));
  assert.equal(cursor(), '');
  frame();
  await dispatchDomEvent(window, new window.Event('blur'));
  assert.deepEqual(events().slice(start), [{ type: 'blur' }]);
  await hover(200);
  assert.equal(cursor(), '');
  await focus();
  await key('ShiftLeft', { ctrlKey: true, altKey: true, shiftKey: true });
  assert.equal(cursor(), '');
  await focus();
  emit({ type: 'reconnecting' });
  assert.equal(cursor(), '');
  await focus();
  emit({ type: 'patch', patch: { viewOnly: true } });
  assert.equal(cursor(), '');
  await focus();
  assert.equal(cursor(), '');
  await update({ viewOnly: true });
  await hover(200);
  assert.equal(cursor(), '');
});

test('a local menu interrupts a Sunshine drag and returns the pointer to the Mac', async t => {
  const { node, window, releaseInput, events, update } = await nativeInput(t, { native: false });
  let captured = false;
  node.setPointerCapture = () => { captured = true; };
  node.hasPointerCapture = () => captured;
  node.releasePointerCapture = () => { captured = false; };
  const down = new window.MouseEvent('pointerdown', { clientX: 100, clientY: 100 });
  Object.defineProperty(down, 'pointerId', { value: 7 });
  await dispatchDomEvent(node, down);
  assert.equal(captured, true);
  assert.equal((node as HTMLElement).style.cursor, 'none');
  releaseInput.current?.();
  assert.equal(captured, false);
  assert.equal((node as HTMLElement).style.cursor, '');
  await dispatchDomEvent(node, new window.MouseEvent('pointerup', { clientX: 160, clientY: 160 }));
  assert.equal(events().at(-1)?.type, 'blur');
  await update({ enabled: false });
  assert.equal(releaseInput.current, null);
});

test('Sunshine preserves fractional trackpad motion and releases drags beyond the video', async t => {
  const { node, window, focus, events, update } = await nativeInput(t, { native: false });
  await focus();
  const start = events().length;
  for (let i = 0; i < 5; i++) {
    await dispatchDomEvent(node, new window.WheelEvent('wheel',
      { clientX: 480, clientY: 270, deltaX: 0.2, deltaY: -0.2 }));
  }
  assert.deepEqual(events().slice(start), [
    { type: 'move', x: 500, y: 500 }, { type: 'scroll', vertical: 1, horizontal: 1 },
  ]);
  for (const [phase, x] of [['pointerdown', 480], ['pointermove', -5], ['pointerup', -10]] as const) {
    await dispatchDomEvent(node, new window.MouseEvent(phase, { clientX: x, clientY: 270 }));
    assert.equal((node as HTMLElement).style.cursor, x < 0 ? '' : 'none');
  }
  assert.deepEqual(events().slice(-2), [
    { type: 'move', x: 0, y: 500 }, { type: 'button', button: 1, down: false },
  ]);
  await focus();
  await update({ enabled: false });
  assert.equal((node as HTMLElement).style.cursor, '');
});

test('both WebKit transports forward side buttons and repeats of owned regular keys', async t => {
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
      [1, 4, 5].flatMap(button => [true, false].map(down => ({ type: 'button', button, down }))));
    assert.deepEqual(events.filter(e => e.type === 'keyRepeat'),
      [{ type: 'keyRepeat', vk: 8, modifiers: 0 }]);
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
    new env.window.MouseEvent('pointermove', { clientX: x, clientY: 20, buttons }));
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
  await top(center);
  await dispatchDomEvent(editor, new env.window.KeyboardEvent('keydown', { code: 'KeyA' }));
  await top(center);
  await new Promise(resolve => setTimeout(resolve, 450));
  assert.equal(reveal.mock.callCount(), 2, 'keyboard input cancels dwell and held keys prevent rearming');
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

test('Mac preedit follows the selection end through a window resize with letterboxing', async t => {
  const { window, node, editor } = await nativeInput(t, { scaling: 'fit', width: 1920, height: 1080 });
  let height = 540;
  let width = 960;
  Object.defineProperties(node, {
    clientWidth: { get: () => width },
    clientHeight: { get: () => height },
  });
  node.getBoundingClientRect = () => new window.DOMRect(30, 20, width, height);
  await dispatchDomEvent(node, new window.MouseEvent('pointerdown', { clientX: 150, clientY: 120 }));
  await dispatchDomEvent(node, new window.MouseEvent('pointerup', { clientX: 510, clientY: 200 }));
  assert.deepEqual([editor.style.left, editor.style.top], ['480px', '196px']);
  height = 800;
  width = 640;
  await dispatchDomEvent(editor, new window.CompositionEvent('compositionstart'));
  // 640 × 360 centered within an 800px-tall window, 16px under the last selection.
  assert.deepEqual([editor.style.left, editor.style.top], ['320px', '356px']);
});

for (const native of [false, true]) {
  test(`Windows desktop shortcuts need no mode switch and never leak Win into Cmd+Tab (native=${native})`, async t => {
    const { focus, key, events } = await nativeInput(t, { native, remoteKeys: false });
    await focus();
    await key('MetaLeft', { metaKey: true });
    await key('MetaLeft', {}, 'keyup');
    await key('MetaRight', { metaKey: true });
    await key('KeyD', { metaKey: true });
    await key('KeyD', { metaKey: true, repeat: true });
    await key('MetaRight', {}, 'keyup');
    await key('KeyE', { metaKey: true });
    await key('MetaLeft', { metaKey: true });
    await key('Tab', { metaKey: true });
    await key('MetaLeft', {}, 'keyup');
    assert.deepEqual(events().flatMap(e => e.type === 'key' ? [e.down ? e.vk : -e.vk] : []),
      [91, -91, 92, 68, -68, -92, 91, 69, -69, -91]);
  });

  test(`Mac capture accepts only a live grant and drops stale game input (native=${native})`, async t => {
    const { focus, key, events, emit, release, editor } = await nativeInput(t, {
      native, gameMode: true, lockMouse: true, remoteKeys: true, systemCapture: true,
    });
    await focus();
    const request = events().at(-1);
    assert.ok(request?.type === 'focus' && request.capture);
    assert.ok(editor.readOnly);
    emit({ type: 'captureResult', id: request.capture + 1, locked: true });
    await key('KeyW');
    assert.equal(events().length, 1);
    emit({ type: 'captureResult', id: request.capture, locked: true });
    await key('MetaLeft', { metaKey: true });
    await key('MetaLeft', {}, 'keyup'); // The native menu consumed Cmd+C.
    await key('KeyS', { keyCode: 229, key: 'Process' });
    await key('KeyS', {}, 'keyup');
    if (native) {
      emit({ type: 'video' });
      emit({ type: 'ready', desktopGeneration: 2 });
    } else release();
    emit({ type: 'captureResult', id: request.capture, locked: true });
    await key('KeyA');
    assert.deepEqual(events().flatMap(e => e.type === 'key' ? [e.down ? e.vk : -e.vk] : []), [83, -83]);
    assert.equal(events().at(-1)?.type, 'blur');
  });
}
