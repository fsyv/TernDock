import assert from 'node:assert/strict';
import { registerHooks } from 'node:module';
import test from 'node:test';
import React from 'react';
import { I18nProvider } from '../../application/i18n/I18nProvider';
import { normalizeRdpConfig } from '../../domain/remoteDesktop';
import { ironrdp } from '../../packages/netcatty-ironrdp-wasm/package.json';
import type { RemoteDesktopAction } from '../../domain/remoteDesktopActionCodec';
import {
  executeRemoteDesktopActions,
  registerRemoteDesktopController,
} from '../../infrastructure/remoteDesktop/remoteDesktopControlRegistry';
import { createDomRenderer, dispatchDomEvent, installDomEnvironment, runWithAct } from '../test-support/renderReactDom';
import { RdpCanvasView, type RdpCanvasViewProps } from './RdpCanvasView';
import type { RemoteDesktopCanvasHandle } from './remoteDesktopHelpers';

// Observe the transaction boundary without a network connection. Keep the real
// React bubbling, focus redirection, lock-key synchronizer and animation frames.
const iron = 'data:text/javascript,' + encodeURIComponent(`
  export const events = [];
  export const channel = { fail: false, applied: () => {}, connects: 0, freed: 0 };
  export default async function init() {}
  export function setup() {}
  export class Extension {
    constructor(name, value) {
      channel.extensions.set(name, value);
    }
  }
  channel.extensions = new Map();
  export class DesktopSize {}
  export class ClipboardData {
    addText(mime, text) { this.text = text; }
    free() {}
  }
  export const RotationUnit = { Pixel: 0, Line: 1, Page: 2 };
  export class InputTransaction {
    items = [];
    addEvent(event) { this.items.push(event); }
  }
  export const DeviceEvent = {
    mouseMove: (x, y) => ['move', x, y],
    mouseButtonPressed: button => ['down', button],
    mouseButtonReleased: button => ['up', button],
    wheelRotations: (vertical, amount, unit) => ['wheel', Number(vertical), amount, unit],
    keyPressed: code => ['keyDown', code],
    keyReleased: code => ['keyUp', code],
    unicodePressed: char => ['textDown', char],
    unicodeReleased: char => ['textUp', char],
  };
  export class SessionBuilder {
    remoteClipboardChangedCallback(receive) {
      channel.receive = text => receive({ items: () => [{ mimeType: () => 'text/plain', value: () => text }] });
    }
    forceClipboardUpdateCallback(update) {
      channel.update = update;
    }
    constructor() {
      if (channel.failBuilder) throw new Error('RDP setup failed');
      return new Proxy(this, {
        get(target, key, receiver) {
          return target[key] ?? (() => receiver);
        }
      });
    }
    async connect() {
      channel.connects++;
      return {
        desktopSize: () => ({ width: 1280, height: 800, free() {} }),
        synchronizeLockKeys: () => events.push(['sync']),
        onClipboardPaste: data => events.push(['clipboard', data.text ?? '']),
        applyInputs: tx => {
          if (channel.fail || tx.items.length > 255) throw Error('Transport failed');
          events.push(...tx.items);
          channel.applied();
        },
        releaseAllInputs: () => events.push(['reset']),
        run: () => new Promise(resolve => { channel.disconnect = resolve; }),
        free() { channel.freed++; },
        shutdown() {}
      };
    }
  }
`);

// The parent budget includes all serial subtests. Windows timer granularity
// alone can take over 10s across the paced Unicode and clipboard cases.
test('RDP pointer transactions in the canvas', { timeout: 30000 }, async (t) => {
  const hooks = registerHooks({
    resolve(specifier, context, next) {
      if (specifier === '@netcatty/ironrdp-wasm') return { url: iron, shortCircuit: true };
      return next(specifier, context);
    },
  });
  const { events, channel } = await import(iron) as {
    events: (string | number)[][];
    channel: {
      fail: boolean; applied: () => void; update: () => Promise<void>; receive: (text: string) => void;
      failBuilder?: boolean; disconnect: () => void; connects: number; freed: number;
      extensions: Map<string, unknown>;
    };
  };
  const ref = React.createRef<RemoteDesktopCanvasHandle>();
  const env = installDomEnvironment();
  const renderer = await createDomRenderer(env.document);
  t.after(async () => {
    await renderer.unmount();
    env.cleanup();
    hooks.deregister();
  });
  let frame: FrameRequestCallback | undefined;
  env.window.requestAnimationFrame = (cb) => { frame = cb; return 1; };
  env.window.cancelAnimationFrame = () => { frame = undefined; };
  let ready: () => void;
  const connected = new Promise<void>((resolve) => { ready = resolve; });
  const render = (overrides?: Partial<RdpCanvasViewProps>) => renderer.render(
    <I18nProvider locale="en">
      <RdpCanvasView
        ref={ref}
        sessionId="test-rdp-pointer" wsUrl="ws://localhost" hostname="localhost" port={3389}
        username="" password="" domain=""
        rdpConfig={normalizeRdpConfig({ width: 1280, height: 800, audioEnabled: false })}
        autoFallbackStage="none" isVisible displayMode="fit" viewOnly={false}
        clipboardSyncEnabled={false} audioMuted audioVolume={0} keyboardGrabActive={false}
        onRequestReleaseGrab={() => {}} onConnected={() => ready()} onDesktopResize={() => {}}
        onError={({ message }) => assert.fail(message)} onDisconnected={() => {}} {...overrides}
      />
    </I18nProvider>,
  );
  await render({ onServerRedirection: () => {} });
  await runWithAct(() => connected);
  await t.test('the packaged IronRDP build determines handover support while keeping TernDock drag settings', () => {
    assert.equal(channel.extensions.get('client_name'), 'TernDock');
    assert.equal(channel.extensions.get('performance_flags'), 0x84);
    assert.equal(channel.extensions.has('server_redirection_callback'),
      ironrdp.patches.includes('0014-follow-server-redirection.patch'));
  });
  const canvas = env.document.querySelector('canvas')!;
  canvas.getBoundingClientRect = () => new env.window.DOMRect(50, 10, 640, 400);
  let captured: number | null = null;
  canvas.setPointerCapture = (id) => { captured = id; };
  canvas.hasPointerCapture = (id) => captured === id;
  canvas.releasePointerCapture = () => { captured = null; };
  const mouse = (type: string, buttons: number, x = 70, target: EventTarget = canvas, button = 0) => {
    const event = new env.window.MouseEvent(type, {
      bubbles: true, cancelable: true, clientX: x, clientY: 30, buttons, button,
    });
    Object.assign(event, { pointerId: 9, pointerType: 'mouse' });
    return dispatchDomEvent(target, event);
  };
  const press = async () => {
    events.length = 0;
    await mouse('pointerdown', 1);
    await mouse('mousedown', 1);
  };

  await t.test('closing a toolbar panel consumes only that press, with no capture or RDP button', async () => {
    const bar = env.document.createElement('div');
    bar.setAttribute('data-desktop-toolbar', '');
    const trigger = bar.appendChild(env.document.createElement('button'));
    trigger.setAttribute('aria-expanded', 'true');
    env.document.body.append(bar);
    env.document.addEventListener('pointerdown', () => trigger.setAttribute('aria-expanded', 'false'), { once: true });
    await press();
    assert.equal(trigger.getAttribute('aria-expanded'), 'false');
    assert.equal(captured, null);
    await mouse('pointerup', 0);
    await mouse('mouseup', 0);
    assert.deepEqual(events.filter(([type]) => type === 'down' || type === 'up'), []);
    bar.remove();
  });

  for (const remote of [false, true]) {
    await t.test(`select text or draw a marquee with keyboard grab ${remote ? 'on' : 'off'}`, async () => {
      await render({ keyboardGrabActive: remote });
      await press();
      await mouse('mousemove', 1, 125);
      frame?.(0);
      await mouse('mouseout', 1, 125);
      await mouse('mouseover', 1, 126);
      await mouse('mousemove', 1, 130);
      await mouse('mouseup', 0, 146);
      assert.equal(frame, undefined);
      assert.deepEqual(events.slice(events.findIndex(([type]) => type === 'down')), [
        ['down', 0], ['move', 150, 40], ['move', 192, 40], ['up', 0],
      ]);
    });
  }

  await t.test('mouse capture and an outside release clamp to the edge and release only once', async () => {
    await press();
    assert.equal(ref.current!.isLocalInputHeld?.(), true);
    assert.equal(captured, 9);
    await mouse('mouseup', 0, 900, env.document.body);
    assert.equal(ref.current!.isLocalInputHeld?.(), false);
    await mouse('mouseup', 0, 300);
    assert.deepEqual(events.slice(-2), [['move', 1279, 40], ['up', 0]]);
    assert.equal(events.filter(([type]) => type === 'up').length, 1);
  });

  await t.test('blur clears pending motion, capture and pressed buttons', async () => {
    await press();
    await mouse('mousemove', 1, 340);
    await dispatchDomEvent(env.window, new env.window.Event('blur'));
    assert.equal(frame, undefined);
    assert.equal(captured, null);
    assert.deepEqual(events.at(-1), ['reset']);
    await mouse('mouseup', 0);
    assert.deepEqual(events.at(-1), ['reset']);
  });

  await t.test('drag measures the translated viewport once per animation frame', async (subtest) => {
    await press();
    let left = 50;
    const measure = subtest.mock.method(canvas, 'getBoundingClientRect',
      () => new env.window.DOMRect(left, 10, 640, 400));
    await mouse('mousemove', 1, 180);
    await mouse('mousemove', 1, 205);
    left = 115;
    frame?.(0);
    assert.equal(measure.mock.callCount(), 1);
    assert.deepEqual(events.at(-1), ['move', 180, 40]);
    await mouse('mouseup', 0, 205);
    assert.deepEqual(events.slice(-2), [['move', 180, 40], ['up', 0]]);
  });

  await t.test('minimize during selection releases in place without a jump to (0, 0)', async (subtest) => {
    await press();
    subtest.mock.method(canvas, 'getBoundingClientRect', () => new env.window.DOMRect());
    await mouse('mousemove', 1, 200);
    frame?.(0);
    await mouse('mouseup', 0, 205);
    assert.deepEqual(events.slice(-2), [['down', 0], ['reset']]);
    assert.equal(captured, null);
    assert.equal(ref.current!.isLocalInputHeld!(), false);
  });

  await t.test('stale keyup after a blur and local IME keyup cannot release remote keys', async () => {
    await render({ keyboardGrabActive: false });
    const ime = env.document.querySelector('textarea')!;
    const key = (type: string, isComposing = false) => dispatchDomEvent(ime,
      new env.window.KeyboardEvent(type, { key: 'a', code: 'KeyA', bubbles: true, isComposing }));
    await key('keydown');
    assert.equal(ref.current!.isLocalInputHeld!(), true);
    await dispatchDomEvent(env.window, new env.window.Event('blur'));
    events.length = 0;
    await key('keyup');
    await key('keydown', true);
    await key('keyup');
    assert.deepEqual(events, []);
    assert.equal(ref.current!.isLocalInputHeld!(), false);
  });

  await t.test('a modifier is released with the original mapping even if it changes while held', async () => {
    await render({ mapCmdToCtrl: true });
    const key = (type: string) => dispatchDomEvent(canvas,
      new env.window.KeyboardEvent(type, { key: 'Meta', code: 'MetaLeft', bubbles: true, metaKey: type === 'keydown' }));
    events.length = 0;
    await key('keydown');
    await render({ mapCmdToCtrl: false });
    await key('keyup');
    assert.deepEqual(events.filter(([kind]) => kind !== 'sync'), [['keyDown', 29], ['keyUp', 29]]);
    assert.equal(ref.current!.isLocalInputHeld!(), false);
  });

  await t.test('Shift + click and Ctrl + drag keep modifiers pressed through mouseup', async () => {
    for (const key of ['Shift', 'Control']) {
      events.length = 0;
      const keyEvent = (type: string) => new env.window.KeyboardEvent(type, {
        key, code: key + 'Left', bubbles: true, cancelable: true,
        ctrlKey: key === 'Control' && type === 'keydown', shiftKey: key === 'Shift' && type === 'keydown',
      });
      await dispatchDomEvent(canvas, keyEvent('keydown'));
      await dispatchDomEvent(env.window, new env.window.Event('focus'));
      await mouse('mouseover', 0);
      await mouse('pointerdown', 1);
      await mouse('mousedown', 1);
      await mouse('mousemove', 1, 120);
      frame?.(0);
      await mouse('lostpointercapture', 0);
      await mouse('mouseup', 0, 135);
      await dispatchDomEvent(canvas, keyEvent('keyup'));
      const types = events.map(([kind]) => kind);
      assert.deepEqual(types.slice(types.indexOf('keyDown')), [
        'keyDown', 'move', 'down', 'move', 'move', 'up', 'keyUp', 'sync',
      ]);
    }
  });

  await t.test('lock changes during a button chord wait for the last button release', async () => {
    await press();
    await mouse('mousedown', 3, 78, canvas, 2);
    await dispatchDomEvent(canvas, new env.window.KeyboardEvent('keydown', {
      code: 'CapsLock', key: 'CapsLock', bubbles: true, modifierCapsLock: true,
    }));
    await mouse('mouseup', 2, 92);
    await mouse('mouseup', 0, 110, canvas, 2);
    const actions = events.filter(([kind]) => kind !== 'move');
    assert.deepEqual(actions.slice(actions.findIndex(([kind]) => kind === 'down')), [
      ['down', 0], ['down', 2], ['up', 0], ['up', 2], ['sync'],
    ]);
  });

  await t.test('pointer cancellation, lost capture and a missed release reset local input', async () => {
    for (const [type, buttons] of [['pointercancel', 0], ['lostpointercapture', 1], ['mousemove', 0]] as const) {
      await press();
      await mouse(type, buttons);
      assert.equal(captured, null);
      assert.equal(events.filter(([kind]) => kind === 'reset').length, 1);
      await mouse('mouseup', 0);
      assert.equal(events.filter(([kind]) => kind === 'up').length, 0);
    }
  });

  await t.test('wheel targets the position after a layout change instead of a queued move', async () => {
    events.length = 0;
    await mouse('mousemove', 0, 123);
    canvas.getBoundingClientRect = () => new env.window.DOMRect(80, 15, 640, 400);
    const wheel = new env.window.WheelEvent('wheel', {
      clientX: 240, clientY: 90, deltaY: 90, cancelable: true,
    });
    await dispatchDomEvent(canvas, wheel);
    assert.equal(wheel.defaultPrevented, true);
    assert.equal(frame, undefined);
    assert.deepEqual(events, [['move', 320, 150], ['wheel', 1, -90, 0]]);
  });

  await t.test('RDP forwards Win+D only in capture mode and preserves Mac Command mapping', async () => {
    for (const [keyboardGrabActive, mapCmdToCtrl, modifier] of [
      [true, false, 0xe05b], [false, false, null], [false, true, 0x1d],
    ] as const) {
      await render({ keyboardGrabActive, mapCmdToCtrl });
      events.length = 0;
      const target = keyboardGrabActive ? canvas : env.document.querySelector('textarea')!;
      for (const [phase, code, key, metaKey] of [
        ['keydown', 'MetaLeft', 'Meta', true], ['keydown', 'KeyD', 'd', true],
        ['keyup', 'KeyD', 'd', true], ['keyup', 'MetaLeft', 'Meta', false],
      ] as const) {
        await dispatchDomEvent(target, new env.window.KeyboardEvent(phase, {
          bubbles: true, cancelable: true, code, key, metaKey,
        }));
      }
      assert.deepEqual(events.filter(([kind]) => kind === 'keyDown' || kind === 'keyUp'),
        modifier === null ? [] : [
          ['keyDown', modifier], ['keyDown', 0x20], ['keyUp', 0x20], ['keyUp', modifier],
        ]);
    }
  });

  await t.test('Mac app switching during a grab leaves Tab local and clears held keys before blur', async () => {
    await render({ keyboardGrabActive: true, mapCmdToCtrl: true });
    const platform = Object.getOwnPropertyDescriptor(env.window.navigator, 'platform');
    Object.defineProperty(env.window.navigator, 'platform', { value: 'MacIntel', configurable: true });
    try {
      events.length = 0;
      const down = (code: string, key: string, metaKey: boolean, repeat = false) => new env.window.KeyboardEvent(
        'keydown', { code, key, bubbles: true, cancelable: true, metaKey, repeat });
      await dispatchDomEvent(canvas, down('KeyW', 'w', false));
      const tab = down('Tab', 'Tab', true);
      await dispatchDomEvent(canvas, tab);
      assert.equal(tab.defaultPrevented, false);
      assert.equal(ref.current!.isLocalInputHeld!(), false);
      await dispatchDomEvent(canvas, down('KeyW', 'w', false, true));
      assert.deepEqual(events.filter(([kind]) => kind === 'keyDown'), [['keyDown', 0x11]]);
    } finally {
      if (platform) Object.defineProperty(env.window.navigator, 'platform', platform);
      else Reflect.deleteProperty(env.window.navigator, 'platform');
    }
  });

  await t.test('Mac Command releases a missing shortcut keyup before Ctrl without dropping Shift', async () => {
    await render({ keyboardGrabActive: false, mapCmdToCtrl: true });
    events.length = 0;
    const target = env.document.querySelector('textarea')!;
    const platform = Object.getOwnPropertyDescriptor(env.window.navigator, 'platform');
    Object.defineProperty(env.window.navigator, 'platform', { configurable: true, value: 'MacIntel' });
    try {
      for (const [phase, code, key, metaKey] of [
        ['keydown', 'MetaLeft', 'Meta', true], ['keydown', 'ShiftLeft', 'Shift', true],
        ['keydown', 'KeyC', 'c', true], ['keyup', 'MetaLeft', 'Meta', false],
        ['keyup', 'ShiftLeft', 'Shift', false], ['keyup', 'KeyC', 'c', false],
      ] as const) {
        await dispatchDomEvent(target, new env.window.KeyboardEvent(phase, {
          bubbles: true, cancelable: true, code, key, metaKey,
        }));
      }
      assert.deepEqual(events.filter(([kind]) => kind === 'keyDown' || kind === 'keyUp'), [
        ['keyDown', 0x1d], ['keyDown', 0x2a], ['keyDown', 0x2e],
        ['keyUp', 0x2e], ['keyUp', 0x1d], ['keyUp', 0x2a],
      ]);
    } finally {
      if (platform) Object.defineProperty(env.window.navigator, 'platform', platform);
      else Reflect.deleteProperty(env.window.navigator, 'platform');
    }
  });

  await t.test('RDP local keyboard accepts insertText without a scancode and leaves IME to compositionend', async () => {
    await render({ keyboardGrabActive: false });
    const ime = env.document.querySelector('textarea')!;
    await mouse('mousedown', 1);
    await mouse('mouseup', 0);
    assert.equal(env.document.activeElement, ime);
    events.length = 0;
    ime.value = '17';
    await dispatchDomEvent(ime, new env.window.InputEvent('input', {
      inputType: 'insertText', data: '17', bubbles: true,
    }));
    assert.deepEqual(events, [['textDown', '1'], ['textUp', '1'], ['textDown', '7'], ['textUp', '7']]);
    assert.equal(ime.value, '');
    ime.value = '你';
    await dispatchDomEvent(ime, new env.window.InputEvent('input', {
      inputType: 'insertCompositionText', isComposing: true, data: '你', bubbles: true,
    }));
    assert.equal(events.length, 4);
    assert.equal(ime.value, '你');
    ime.value = '';
    events.length = 0;
    const committed = '中文'.repeat(96);
    await dispatchDomEvent(ime, new env.window.CompositionEvent('compositionend', {
      data: committed, bubbles: true,
    }));
    assert.equal(ime.value, '');
    await t.waitFor(() => assert.equal(ref.current!.isLocalInputHeld!(), false), { timeout: 3500 });
    assert.equal(events.filter(([kind]) => kind === 'textDown').map(([, ch]) => ch).join(''), committed);
  });

  await t.test('IME follows a desktop click in scrolled CSS pixels and stays inside the pane', async (subtest) => {
    const ime = env.document.querySelector('textarea')!;
    const pane = ime.parentElement!;
    subtest.mock.method(pane, 'getBoundingClientRect', () => new env.window.DOMRect(50, 10, 640, 400));
    for (const [el, name, size] of [
      [pane, 'clientWidth', 640], [pane, 'clientHeight', 400], [ime, 'offsetWidth', 240], [ime, 'offsetHeight', 28],
    ] as const) {
      Object.defineProperty(el, name, { configurable: true, value: size });
      subtest.after(() => { Reflect.deleteProperty(el, name); });
    }
    pane.scrollLeft = 100;
    pane.scrollTop = 50;
    for (const [x, y, left, top] of [[120, 90, 170, 146], [680, 405, 500, 401]]) {
      await dispatchDomEvent(canvas, new env.window.MouseEvent('mousedown', {
        clientX: x, clientY: y, bubbles: true, cancelable: true, buttons: 1,
      }));
      await mouse('mouseup', 0, x);
      assert.equal(ime.style.left, left + 'px');
      assert.equal(ime.style.top, top + 'px');
      await dispatchDomEvent(ime, new env.window.CompositionEvent('compositionstart', { bubbles: true }));
      assert.equal(ime.dataset.composing, 'true');
      await dispatchDomEvent(ime, new env.window.CompositionEvent('compositionend', { bubbles: true, data: '' }));
      assert.equal(ime.dataset.composing, undefined);
    }
    pane.scrollLeft = pane.scrollTop = 0;
  });

  await t.test('local IME owns selection keys on both sides of the WebKit composition boundary', async () => {
    await render();
    const ime = env.document.querySelector('textarea')!;
    ime.focus();
    const key = async (key: string, code: string, keyCode: number) => {
      const down = new env.window.KeyboardEvent('keydown', { key, code, keyCode, bubbles: true, cancelable: true });
      await dispatchDomEvent(ime, down);
      await dispatchDomEvent(ime, new env.window.KeyboardEvent('keyup', { key, code, bubbles: true }));
      return down.defaultPrevented;
    };
    events.length = 0;
    for (const word of ['选择', '一个', '应用']) {
      await dispatchDomEvent(ime, new env.window.CompositionEvent('compositionstart', { bubbles: true }));
      ime.value = word;
      // Some keydowns have no isComposing flag despite an active preedit.
      assert.equal(await key('ArrowDown', 'ArrowDown', 40), false);
      await dispatchDomEvent(ime, new env.window.InputEvent('input', {
        inputType: 'insertText', data: word, bubbles: true,
      }));
      await dispatchDomEvent(ime, new env.window.CompositionEvent('compositionend', { data: word, bubbles: true }));
      assert.equal(await key(' ', 'Space', 229), false);
    }
    assert.equal(await key('Enter', 'Enter', 229), false);
    assert.deepEqual(events, Array.from('选择一个应用').flatMap(ch => [['textDown', ch], ['textUp', ch]]));
    // A genuine space and Enter immediately afterwards must still work.
    events.length = 0;
    assert.equal(await key(' ', 'Space', 32), true);
    assert.equal(await key('Enter', 'Enter', 13), true);
    assert.deepEqual(events, [['keyDown', 57], ['keyUp', 57], ['keyDown', 28], ['keyUp', 28]]);
  });

  await t.test('Windows keys without a hardware code keep Enter and overlapping chords distinct', async () => {
    const ime = env.document.querySelector('textarea')!;
    const key = (type: string, name: string, keyCode: number) => dispatchDomEvent(ime,
      new env.window.KeyboardEvent(type, { key: name, keyCode, code: '', bubbles: true, cancelable: true }));
    events.length = 0;
    await key('keydown', 'Enter', 229);
    await key('keyup', 'Enter', 13);
    assert.deepEqual(events, []);
    await key('keydown', 'Enter', 13);
    await key('keyup', 'Enter', 13);
    await key('keydown', 'Control', 17);
    await key('keydown', 'a', 65);
    await key('keyup', 'a', 65);
    await key('keyup', 'Control', 17);
    assert.deepEqual(events.filter(([kind]) => kind !== 'sync'), [
      ['keyDown', 28], ['keyUp', 28], ['keyDown', 29], ['keyDown', 30], ['keyUp', 30], ['keyUp', 29],
    ]);
    assert.equal(ref.current!.isLocalInputHeld!(), false);
  });

  await t.test('late local IME commits cannot type into an inactive RDP pane', async () => {
    const ime = env.document.querySelector('textarea')!;
    for (const change of [{ isVisible: false }, { isFocused: false }, { viewOnly: true }, { keyboardGrabActive: true }]) {
      await render();
      ime.focus();
      await dispatchDomEvent(ime, new env.window.CompositionEvent('compositionstart', { bubbles: true }));
      await render(change);
      events.length = 0;
      ime.value = '旧';
      await dispatchDomEvent(ime, new env.window.CompositionEvent('compositionend', { data: '旧', bubbles: true }));
      assert.equal(ime.value, '');
      assert.deepEqual(events, []);
    }
    // Remote keyboard mode still forwards the physical key, even with 229.
    for (const type of ['keydown', 'keyup']) {
      await dispatchDomEvent(canvas, new env.window.KeyboardEvent(type, {
        code: 'Enter', key: 'Enter', keyCode: 229, bubbles: true,
      }));
    }
    assert.deepEqual(events.filter(([kind]) => kind !== 'sync'), [['keyDown', 28], ['keyUp', 28]]);
    await render();
    await press();
    await mouse('mouseup', 0);
  });

  await t.test('RDP AI drag, chord, long Unicode input and rejected transaction', async () => {
    const act = ref.current!.performAiAction!;
    ref.current!.releaseAllInputs();
    events.length = 0;
    await mouse('mousemove', 0, 220);
    await act({ type: 'drag', fromX: 0, fromY: 0, toX: 1000, toY: 1000, steps: 6 });
    assert.equal(frame, undefined);
    assert.deepEqual(events.slice(-2), [['move', canvas.width - 1, canvas.height - 1], ['up', 0]]);
    assert.deepEqual(events.filter(([kind]) => kind !== 'move'), [['down', 0], ['up', 0]]);
    events.length = 0;
    await act({ type: 'key', key: 'Ctrl+A' });
    assert.deepEqual(events, [['keyDown', 29], ['keyDown', 30], ['keyUp', 30], ['keyUp', 29]]);
    events.length = 0;
    const text = '你好a🚀'.repeat(120);
    await act({ type: 'type', text });
    assert.equal(events.filter(([kind]) => kind === 'textDown').map(([, char]) => char).join(''), text);
    channel.fail = true;
    try {
      await assert.rejects(async () => act({ type: 'type', text: 'secret' }), /^Error: RDP input transaction failed\.$/);
    } finally {
      channel.fail = false;
    }
  });

  await t.test('RDP MCP sends long editor input one character at a time without splitting surrogate pairs', async () => {
    // A single 81-character input lost or reordered characters on a Windows
    // desktop even though the RDP transport accepted the transaction.
    const text = 'a'.repeat(23) + '🚀' + '测'.repeat(23) + '🚀' + '0123456789'.repeat(3) + 'end';
    const bursts: number[] = [];
    let offset = 0;
    events.length = 0;
    channel.applied = () => {
      bursts.push((events.length - offset) / 2);
      offset = events.length;
    };
    try {
      await ref.current!.performAiAction!({ type: 'type', text });
      assert.deepEqual(bursts, Array.from(text, () => 1));
      assert.deepEqual(events, Array.from(text).flatMap(ch => [['textDown', ch], ['textUp', ch]]));
    } finally {
      channel.applied = () => {};
    }
  });

  await t.test('RDP AI yields before the next character and stops on takeover', async () => {
    const abort = new AbortController();
    events.length = 0;
    const prefix = '中🚀'.repeat(12);
    const typing = ref.current!.performAiAction!({ type: 'type', text: prefix + '\r\nnever sent' },
      { signal: abort.signal });
    await Promise.resolve();
    abort.abort();
    await typing;
    assert.deepEqual(events, [['textDown', '中'], ['textUp', '中']]);
  });

  await t.test('RDP terminal input yields before a final CRLF and abort stops the submit', async () => {
    const abort = new AbortController();
    events.length = 0;
    const text = 'A0 你好!'.repeat(14) + '🚀z';
    const chunks: number[] = [];
    let sent = 0;
    channel.applied = () => {
      chunks.push((events.length - sent) / 2);
      sent = events.length;
      if (sent === Array.from(text).length * 2) abort.abort();
    };
    try {
      await ref.current!.performAiAction!({ type: 'type', text: text + '\r\n' }, { signal: abort.signal });
      assert.deepEqual(chunks, Array.from(text, () => 1));
      assert.deepEqual(events, Array.from(text).flatMap(ch => [['textDown', ch], ['textUp', ch]]));
    } finally {
      channel.applied = () => {};
    }
  });

  await t.test('a reset while the last RDP character settles stops the following MCP key', async (subtest) => {
    const sessionId = 'test-rdp-pointer';
    subtest.after(registerRemoteDesktopController(sessionId, {
      getState: () => ({ connected: true, viewOnly: false, protocol: 'rdp', desktopWidth: 1280, desktopHeight: 800 }),
      performAction: (action, options) => ref.current!.performAiAction!(action, options),
      releaseAllInputs: () => ref.current!.releaseAllInputs(),
    }));
    events.length = 0;
    channel.applied = () => {
      if (events.length === 50) queueMicrotask(() => ref.current!.releaseAllInputs());
    };
    try {
      const result = await executeRemoteDesktopActions(sessionId, [
        { type: 'type', text: 'x'.repeat(25) }, { type: 'key', key: 'Enter' },
      ], { chatSessionId: '__external_mcp__', interActionDelayMs: 0 });
      assert.equal(result.ok, false);
      assert.ok(events.some(([kind]) => kind === 'reset'));
      assert.ok(!events.some(([kind]) => kind === 'keyDown'));
    } finally {
      channel.applied = () => {};
    }
  });

  await t.test('RDP manual typing keeps a following commit and physical Enter after the whole line', async () => {
    await render();
    const ime = env.document.querySelector('textarea')!;
    ime.focus();
    events.length = 0;
    const text = '界'.repeat(23) + '🚀' + 'ABC123'.repeat(6);
    ref.current!.typeText(text);
    assert.equal(events.length, 2);
    assert.equal(ref.current!.isLocalInputHeld!(), true);
    ref.current!.typeText('。');
    for (const type of ['keydown', 'keyup']) {
      await dispatchDomEvent(ime, new env.window.KeyboardEvent(type, {
        code: 'Enter', key: 'Enter', keyCode: 13, bubbles: true, cancelable: true,
      }));
    }
    await t.waitFor(() => assert.equal(ref.current!.isLocalInputHeld!(), false), { timeout: 1500 });
    assert.deepEqual(events, [
      ...Array.from(text + '。').flatMap(ch => [['textDown', ch], ['textUp', ch]]),
      ['keyDown', 28], ['keyUp', 28],
    ]);
  });

  await t.test('typing and keypad Enter cannot truncate or submit a partial paste', async () => {
    await render();
    const ime = env.document.querySelector('textarea')!;
    ime.focus();
    events.length = 0;
    const text = 'abc123'.repeat(10);
    ref.current!.typeText(text);
    for (const [code, key] of [['ShiftLeft', 'Shift'], ['KeyA', 'A'], ['NumpadEnter', 'Enter']]) {
      for (const type of ['keydown', 'keyup']) {
        await dispatchDomEvent(ime, new env.window.KeyboardEvent(type, {
          code, key, location: code === 'NumpadEnter' ? 3 : 0, bubbles: true, cancelable: true,
        }));
      }
    }
    await t.waitFor(() => assert.equal(ref.current!.isLocalInputHeld!(), false), { timeout: 1500 });
    assert.deepEqual(events, [
      ...Array.from(text).flatMap(ch => [['textDown', ch], ['textUp', ch]]),
      ...[0x2a, 0x1e, 0xe01c].flatMap(scan => [['keyDown', scan], ['keyUp', scan]]),
    ]);
  });

  await t.test('Escape cancels the remaining paste and the queued keypad submit', async () => {
    await render();
    const ime = env.document.querySelector('textarea')!;
    ime.focus();
    events.length = 0;
    ref.current!.typeText('y'.repeat(55));
    for (const [code, key] of [['NumpadEnter', 'Enter'], ['Escape', 'Escape']]) {
      for (const type of ['keydown', 'keyup']) {
        await dispatchDomEvent(ime, new env.window.KeyboardEvent(type, {
          code, key, bubbles: true, cancelable: true,
        }));
      }
    }
    await new Promise(resolve => setTimeout(resolve, 125));
    assert.equal(ref.current!.isLocalInputHeld!(), false);
    assert.deepEqual(events.filter(([kind]) => kind !== 'reset' && kind !== 'sync'),
      [['textDown', 'y'], ['textUp', 'y']]);
  });

  await t.test('RDP discards pending manual text and submit on blur, tab switch, reset or failure', async () => {
    for (const stop of ['blur', 'tab', 'reset', 'failure']) {
      await render();
      events.length = 0;
      ref.current!.typeText('x'.repeat(24) + 'suffix\r\n');
      if (stop === 'blur') await dispatchDomEvent(env.window, new env.window.Event('blur'));
      if (stop === 'tab') {
        await render({ isVisible: false });
        await render();
      }
      if (stop === 'reset') ref.current!.releaseAllInputs();
      if (stop === 'failure') channel.fail = true;
      try {
        await new Promise(resolve => setTimeout(resolve, 110));
        assert.equal(ref.current!.isLocalInputHeld!(), false);
        assert.deepEqual(events.filter(([kind]) => kind !== 'reset' && kind !== 'sync'),
          [['textDown', 'x'], ['textUp', 'x']]);
      } finally {
        channel.fail = false;
      }
    }
  });

  await t.test('RDP AI never releases the new human input after a takeover', async () => {
    for (const action of [
      { type: 'click', x: 200, y: 300, modifiers: ['ctrl'] },
      { type: 'drag', fromX: 0, fromY: 0, toX: 1000, toY: 1000 },
      { type: 'key', key: 'Ctrl+A' },
    ] satisfies RemoteDesktopAction[]) {
      const abort = new AbortController();
      ref.current!.releaseAllInputs();
      events.length = 0;
      channel.applied = () => {
        if (events.at(-1)?.[0] !== (action.type === 'key' ? 'keyDown' : 'down')) return;
        abort.abort();
        ref.current!.releaseAllInputs();
      };
      await ref.current!.performAiAction!({ ...action }, { signal: abort.signal });
      assert.equal(abort.signal.aborted, true);
      assert.deepEqual(events.at(-1), ['reset']);
    }
    channel.applied = () => {};
  });

  await t.test('a background MCP drag survives tab changes and blur without stealing local focus', async (subtest) => {
    const sessionId = 'test-rdp-pointer';
    const other = env.document.createElement('input');
    env.document.body.appendChild(other);
    subtest.after(() => other.remove());
    subtest.after(registerRemoteDesktopController(sessionId, {
      getState: () => ({ connected: true, viewOnly: false, protocol: 'rdp', desktopWidth: 1280, desktopHeight: 800 }),
      performAction: (action, options) => ref.current!.performAiAction!(action, options),
      releaseAllInputs: () => ref.current!.releaseAllInputs(),
    }));
    ref.current!.releaseAllInputs();
    env.document.querySelector('textarea')!.focus();
    events.length = 0;
    const down = new Promise<void>(resolve => {
      channel.applied = () => { if (events.at(-1)?.[0] === 'down') resolve(); };
    });
    const run = executeRemoteDesktopActions(sessionId, [
      { type: 'drag', fromX: 0, fromY: 0, toX: 1000, toY: 1000, steps: 6 },
      { type: 'key', key: 'Ctrl+A' },
      { type: 'type', text: '测' },
    ], { chatSessionId: '__external_mcp__' });
    await down;
    channel.applied = () => {};
    await mouse('mouseover', 0);
    await mouse('mousemove', 0, 205);
    assert.equal(frame, undefined, 'a passive local hover must not move the remote pointer');
    other.focus();
    await render({ isVisible: false, isFocused: false });
    await dispatchDomEvent(env.window, new env.window.Event('blur'));
    await dispatchDomEvent(env.document, new env.window.Event('visibilitychange'));
    const result = await run;
    assert.equal(result.ok, true);
    assert.equal(result.completedActions, 3);
    assert.equal(env.document.activeElement, other);
    assert.deepEqual(events.filter(([kind]) => kind !== 'move'), [
      ['down', 0], ['up', 0], ['keyDown', 29], ['keyDown', 30], ['keyUp', 30], ['keyUp', 29],
      ['textDown', '测'], ['textUp', '测'],
    ]);
    await render();
  });

  await t.test('RDP clipboard sync isolates hidden, unfocused and automated sessions', async (subtest) => {
    const writes: string[] = [];
    let reads = 0;
    let hidden = false;
    let focused = true;
    let readText = async () => 'local';
    Object.defineProperty(env.document, 'hidden', { configurable: true, get: () => hidden });
    Object.defineProperty(env.document, 'hasFocus', { configurable: true, value: () => focused });
    Object.defineProperty(env.window.navigator, 'clipboard', { configurable: true, value: {
      writeText: async (text: string) => { writes.push(text); },
      readText: () => { reads++; return readText(); },
      read: async () => [],
    } });
    subtest.after(() => {
      Reflect.deleteProperty(env.document, 'hidden');
      Reflect.deleteProperty(env.window.navigator, 'clipboard');
    });
    await press();
    await mouse('mouseup', 0);
    await render({ clipboardSyncEnabled: true });
    await channel.update();
    assert.deepEqual(events.at(-1), ['clipboard', 'local']);
    const push = () => ref.current!.syncClipboardNow!();
    assert.equal(await push(), 'sent');
    readText = async () => '';
    assert.equal(await push(), 'empty');
    focused = false;
    assert.equal(await push(), 'cancelled');
    focused = true;
    channel.receive('remote');
    assert.deepEqual(writes, ['remote']);
    events.length = 0;
    reads = 0;
    for (const state of [{ isVisible: false }, { isFocused: false }, { hidden: true }, { focused: false }]) {
      hidden = state.hidden ?? false;
      focused = state.focused ?? true;
      await render({ clipboardSyncEnabled: true, isVisible: state.isVisible ?? true, isFocused: state.isFocused ?? true });
      channel.receive('background');
      await channel.update();
    }
    focused = true;
    assert.equal(reads, 0);
    assert.deepEqual(events, []);
    let finish!: (text: string) => void;
    readText = () => new Promise<string>(resolve => { finish = resolve; });
    const firstRead = channel.update();
    await Promise.resolve();
    const finishFirst = finish;
    const nextRead = channel.update();
    await Promise.resolve();
    finish('new local');
    await nextRead;
    finishFirst('stale local');
    await firstRead;
    assert.deepEqual(events, [['clipboard', 'new local']]);
    events.length = 0;
    const beforeCopy = channel.update();
    await Promise.resolve();
    channel.receive('new remote');
    finish('before remote copy');
    await beforeCopy;
    assert.deepEqual(events, []);
    assert.equal(writes.pop(), 'new remote');
    const lateRead = channel.update();
    await Promise.resolve();
    await render({ clipboardSyncEnabled: true, isVisible: false });
    await render({ clipboardSyncEnabled: true });
    finish('late local');
    await lateRead;
    assert.deepEqual(events, []);
    await render({ clipboardSyncEnabled: true });
    await ref.current!.performAiAction!({ type: 'key', key: 'Ctrl+C' });
    channel.receive('late MCP reply');
    assert.deepEqual(writes, ['remote']);
    await press();
    await mouse('mouseup', 0);
    channel.receive('manual');
    assert.deepEqual(writes, ['remote', 'manual']);
    await render();
  });

  await t.test('RDP clipboard sync uses the native bridge on macOS and Windows, including when locked', async (subtest) => {
    let platform = 'MacIntel';
    let locked = false;
    let nativeReads = 0;
    const browserReads: string[] = [];
    const bridge = {
      readClipboardText: async () => {
        nativeReads++;
        if (locked) throw new Error('Locked');
        return platform === 'MacIntel' ? 'macOS 剪贴板' : 'Windows 原生剪贴板';
      },
    };
    Object.defineProperty(env.window, 'netcatty', { configurable: true, value: bridge });
    Object.defineProperty(env.document, 'hidden', { configurable: true, value: false });
    Object.defineProperty(env.window.navigator, 'platform', { configurable: true, get: () => platform });
    Object.defineProperty(env.window.navigator, 'clipboard', { configurable: true, value: {
      readText: async () => { browserReads.push('text'); return 'Windows'; },
      read: async () => { browserReads.push('image'); return []; },
    } });
    subtest.after(() => {
      Reflect.deleteProperty(env.window, 'netcatty');
      Reflect.deleteProperty(env.document, 'hidden');
      Reflect.deleteProperty(env.window.navigator, 'platform');
      Reflect.deleteProperty(env.window.navigator, 'clipboard');
    });
    await channel.update();
    assert.equal(nativeReads, 0);
    await render({ clipboardSyncEnabled: true });
    await runWithAct(() => (env.document.activeElement as HTMLElement)?.blur());
    await press();
    await mouse('mouseup', 0);
    assert.equal(nativeReads, 1);
    assert.deepEqual(events.filter(([kind]) => kind === 'clipboard'), [['clipboard', 'macOS 剪贴板']]);
    locked = true;
    events.length = 0;
    await channel.update();
    assert.equal(nativeReads, 2);
    assert.deepEqual(events, []);
    assert.deepEqual(browserReads, []);
    platform = 'Win32';
    await channel.update();
    assert.equal(nativeReads, 3);
    assert.deepEqual(events, []);
    assert.deepEqual(browserReads, []);
    locked = false;
    await channel.update();
    assert.equal(nativeReads, 4);
    assert.deepEqual(browserReads, []);
    assert.deepEqual(events, [['clipboard', 'Windows 原生剪贴板']]);
    events.length = 0;
    let snapshots = 0;
    Object.assign(bridge, { readClipboardForSync: async (includeImage: boolean) => {
      assert.equal(includeImage, true);
      snapshots++;
      if (snapshots === 1) return { text: '', pngBytes: null };
      throw new Error('changed during read');
    } });
    await channel.update();
    await channel.update();
    assert.equal(snapshots, 2);
    assert.equal(nativeReads, 4);
    assert.deepEqual(browserReads, []);
    assert.deepEqual(events, []);
    // Standalone browser preview has no native bridge.
    Reflect.deleteProperty(env.window, 'netcatty');
    await channel.update();
    assert.equal(nativeReads, 4);
    assert.deepEqual(browserReads.sort(), ['image', 'text']);
    assert.deepEqual(events, [['clipboard', 'Windows']]);
    await render();
  });

  const monitorLayout = [0, 640].map(left => ({
    left, top: 0, width: 640, height: 800, scaleFactor: 100, isPrimary: left === 0,
  }));
  await t.test('RDP local and AI pointer events use the selected monitor and release on switch', async () => {
    await render({ monitorLayout, activeMonitorIndex: 1 });
    const viewport = env.document.querySelector<HTMLElement>('[data-testid="rdp-monitor-slice-viewport"]')!;
    const rect = new env.window.DOMRect(50, 10, 320, 400);
    viewport.getBoundingClientRect = () => rect;
    assert.equal(ref.current!.getCanvasRect!(), rect);
    await press();
    assert.deepEqual(events.slice(-2), [['move', 680, 40], ['down', 0]]);
    await render({ monitorLayout, activeMonitorIndex: 0 });
    assert.equal(captured, null);
    assert.equal(ref.current!.isLocalInputHeld!(), false);
    assert.deepEqual(events.at(-1), ['reset']);
    await render({ monitorLayout, activeMonitorIndex: 1 });
    events.length = 0;
    await ref.current!.performAiAction!({ type: 'drag', fromX: 0, fromY: 0, toX: 1000, toY: 1000, steps: 6 });
    const moves = events.filter(([kind]) => kind === 'move');
    assert.deepEqual(moves[0], ['move', 640, 0]);
    assert.deepEqual(moves.at(-1), ['move', 1279, 799]);
    assert.ok(moves.every(([, x]) => Number(x) >= 640));
    await render();
  });

  await t.test('RDP snips, PNG, thumbnails and recording exclude other monitors', async (subtest) => {
    const draws: number[][] = [];
    const fills: number[][] = [];
    const createElement = env.document.createElement.bind(env.document);
    subtest.mock.method(env.document, 'createElement', (name: string, options?: ElementCreationOptions) => {
      const element = createElement(name, options);
      if (name !== 'canvas') return element;
      return Object.assign(element, {
        getContext: () => ({
          drawImage(source: HTMLCanvasElement, ...args: number[]) {
            assert.equal(source, canvas);
            draws.push(args);
          },
          fillRect: (...args: number[]) => fills.push(args),
        }),
        toDataURL: () => 'data:image/png;base64,QUJD',
        toBlob: (done: BlobCallback, type: string) => done(new Blob(['abc'], { type })),
        captureStream: () => ({ getTracks: () => [] }),
      });
    });
    await render({ monitorLayout, activeMonitorIndex: 1 });
    const handle = ref.current!;
    const snap = await handle.captureFrame!({ crop: { x: 500, y: 250, width: 500, height: 500 } });
    assert.equal(snap?.naturalWidth, 640);
    assert.equal(snap?.naturalHeight, 800);
    assert.deepEqual(draws.pop(), [960, 200, 320, 400, 0, 0, 320, 400]);
    assert.equal((await handle.captureScreenshot())?.type, 'image/png');
    assert.deepEqual(draws.pop(), [640, 0, 640, 800, 0, 0, 640, 800]);
    assert.ok(await handle.captureThumbnailJpeg!());
    assert.deepEqual(draws.pop(), [640, 0, 640, 800, 0, 0, 192, 240]);

    let tick!: () => void;
    subtest.mock.method(env.window, 'setInterval', (callback: () => void) => { tick = callback; return 777; });
    const recording = handle.createRecordingCapture!(10);
    assert.ok(recording);
    subtest.after(() => recording.dispose());
    assert.deepEqual(draws.pop(), [640, 0, 640, 800, 0, 0, 640, 800]);
    await render({ monitorLayout, activeMonitorIndex: 0 });
    tick();
    assert.deepEqual(draws.pop(), [0, 0, 640, 800, 0, 0, 640, 800]);
    await render({ activeMonitorIndex: 1, monitorLayout: [] });
    tick();
    assert.equal(canvas.style.visibility, 'hidden');
    assert.equal(handle.getCanvasRect!(), null);
    assert.equal(await handle.captureFrame!(), null);
    assert.equal(await handle.captureScreenshot(), null);
    assert.equal(await handle.captureThumbnailJpeg!(), null);
    assert.equal(handle.createRecordingCapture!(10), null);
    assert.equal(draws.length, 0);
    assert.deepEqual(fills, [[0, 0, 640, 800]]);
    await assert.rejects(async () => handle.performAiAction!({ type: 'click', x: 500, y: 500 }), /unavailable/);
    await render();
    tick();
    assert.deepEqual(draws.pop(), [0, 0, 1280, 800, 0, 200, 640, 400]);
    assert.equal(env.document.querySelector('canvas'), canvas);
  });

  await t.test('switching to view only ends a drag and suppresses further inputs', async () => {
    await press();
    await mouse('mousemove', 1, 270);
    await render({ viewOnly: true, keyboardGrabActive: true });
    assert.equal(frame, undefined);
    assert.equal(captured, null);
    assert.deepEqual(events.at(-1), ['reset']);
    await press();
    await mouse('mousemove', 1, 270);
    await mouse('mouseup', 0, 270);
    await dispatchDomEvent(canvas, new env.window.WheelEvent('wheel', { deltaY: 90 }));
    assert.deepEqual(events, []);
  });

  await t.test('connection setup errors and late drive failures retire only their own attempt', async (subtest) => {
    const releases: string[] = [];
    let rejectRegistration!: (reason: Error) => void;
    const registering = new Promise<never>((_, reject) => { rejectRegistration = reject; });
    let started!: () => void;
    const startedRegistration = new Promise<void>((resolve) => { started = resolve; });
    Object.defineProperty(env.window, 'netcatty', { configurable: true, value: { remoteDesktop: {
      rdpdrRegisterDrives: async (id: string) => {
        if (id === 'old') {
          started();
          return registering;
        }
        return { ok: true, registered: [] };
      },
      rdpdrCleanup: async (id: string) => { releases.push(id); },
    } } });
    subtest.after(() => Reflect.deleteProperty(env.window, 'netcatty'));
    const previous = channel.disconnect;
    await render({ wsUrl: 'ws://localhost/old', sessionId: 'old' });
    await runWithAct(() => startedRegistration);
    channel.failBuilder = true;
    let report!: (message: string) => void;
    const failure = new Promise<string>((resolve) => { report = resolve; });
    await render({ wsUrl: 'ws://localhost/error', sessionId: 'error', onError: ({ message }) => report(message) });
    await runWithAct(async () => { assert.equal(await failure, 'RDP setup failed'); });
    assert.deepEqual(releases, ['old', 'error']);
    channel.failBuilder = false;
    const retry = new Promise<void>((resolve) => { ready = resolve; });
    await render({ wsUrl: 'ws://localhost/new', sessionId: 'new' });
    await runWithAct(() => retry);
    await runWithAct(async () => {
      rejectRegistration(new Error('cancelled'));
      previous();
    });
    assert.equal(channel.connects, 2);
    assert.equal(channel.freed, 1);
    await press();
    assert.equal(ref.current!.isLocalInputHeld!(), true);
    await runWithAct(async () => { channel.disconnect(); });
    assert.equal(captured, null);
    assert.equal(ref.current!.isLocalInputHeld!(), false);
    assert.deepEqual(releases, ['old', 'error', 'new']);
    assert.equal(channel.freed, 2);
  });
});
