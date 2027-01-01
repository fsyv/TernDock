import assert from 'node:assert/strict';
import test from 'node:test';
import React from 'react';
import type { useNativeDeviceChecks } from '../../application/state/useNativeDeviceChecks';
import { createDomRenderer, dispatchDomEvent, installDomEnvironment, runWithAct } from '../test-support/renderReactDom';

test('checks are opt-in, vibrate only the selected slot and discard late levels after blur', async t => {
  const env = installDomEnvironment();
  Object.defineProperty(env.window.navigator, 'platform', { configurable: true, value: 'Win32' });
  const renderer = await createDomRenderer(env.document);
  t.after(async () => { await renderer.unmount(); env.cleanup(); });
  const { I18nProvider } = await import('../../application/i18n/I18nProvider');
  const { NativeDeviceChecks } = await import('./NativeDeviceChecks');
  type DeviceSample = NonNullable<ReturnType<typeof useNativeDeviceChecks>['sample']>;
  class Channel {
    constructor(readonly sample: (value: DeviceSample) => void) {}
  }
  type Start = { id: number; device: string; output: Channel };
  type Control = { id: number; slot: number | null };
  const runs: (Start & { finish: () => void })[] = [];
  const controls: Control[] = [];
  Object.defineProperty(env.window, '__TAURI__', { value: { core: {
    Channel,
    invoke(...[command, args]: ['check_local_device', Start] | ['control_local_check', Control]) {
      if (command === 'check_local_device') return new Promise<void>(finish => runs.push({ ...args, finish }));
      assert.equal(command, 'control_local_check');
      controls.push(args);
      return Promise.resolve();
    },
  } } });
  const button = (label: string) => [...renderer.container.querySelectorAll('button')].find(b => b.textContent === label)!;
  const render = (capabilities: string[]) => renderer.render(
    <I18nProvider locale="en"><NativeDeviceChecks capabilities={capabilities} /></I18nProvider>);
  await render([]);
  assert.equal(renderer.container.querySelector('details'), null);
  await render(['microphone', 'gamepad']);
  await runWithAct(() => renderer.container.querySelector('summary')!.click());
  assert.equal(runs.length, 0);
  await runWithAct(() => button('Test mic').click());
  assert.equal(runs[0].device, 'microphone');
  await runWithAct(() => runs[0].output.sample({ name: 'Headset', level: 42 }));
  assert.equal(renderer.container.querySelector('meter')?.value, 42);
  await dispatchDomEvent(env.window, new env.window.Event('blur'));
  assert.deepEqual(controls, [{ id: runs[0].id, slot: null }]);
  assert.equal(renderer.container.querySelector('meter'), null);
  await runWithAct(() => button('Test gamepad').click());
  assert.equal(runs[1].device, 'gamepad');
  await runWithAct(() => {
    runs[1].output.sample({ controllers: [{ slot: 2, axes: [-32768, 0, 0, 0], triggers: [0, 255], buttons: 4096 }] });
    runs[0].output.sample({ name: 'Stale mic', level: 90 });
    runs[0].finish();
  });
  assert.doesNotMatch(renderer.container.textContent!, /Stale mic/);
  assert.match(renderer.container.textContent!, /RT 100%/);
  assert.match(renderer.container.textContent!, /L \(-100, 0\)/);
  await runWithAct(() => button('Test vibration').click());
  assert.deepEqual(controls[1], { id: runs[1].id, slot: 2 });
  await render([]);
  assert.deepEqual(controls[2], { id: runs[1].id, slot: null });
  assert.equal(controls.length, 3);
  runs[1].finish();
});

test('Mac exercises the live controller mapping, stops rumble on lock and explains denied microphone access', async t => {
  const env = installDomEnvironment();
  const renderer = await createDomRenderer(env.document);
  t.after(async () => { await renderer.unmount(); env.cleanup(); });
  const { I18nProvider } = await import('../../application/i18n/I18nProvider');
  const { NativeDeviceChecks } = await import('./NativeDeviceChecks');
  let plays = 0;
  let resets = 0;
  let reads = 0;
  let requests = 0;
  let lock: ((state: { locked: boolean }) => void) | undefined;
  const buttons = Array.from({ length: 17 }, (_, i) => ({ value: i === 7 ? 1 : 0, pressed: i === 0 }));
  const pad = { id: 'first', index: 2, mapping: 'standard', connected: true, buttons, axes: [-1, 0, 0, 1],
    vibrationActuator: {
      playEffect: async (type: string, effect: { duration: number }) => {
        assert.equal(type, 'dual-rumble');
        assert.equal(effect.duration, 250);
        plays++;
      },
      reset: async () => { resets++; },
    },
  };
  Object.defineProperties(env.window.navigator, {
    platform: { value: 'MacIntel' },
    getGamepads: { value: () => {
      reads++;
      return [null, null, pad, { ...pad, id: 'second', index: 3, vibrationActuator: undefined }];
    } },
  });
  Object.defineProperty(env.document, 'hidden', { value: false });
  Object.assign(env.window, {
    netcatty: { onAppLockRuntimeStateChanged(cb: typeof lock) { lock = cb; return () => { lock = undefined; }; } },
    __TAURI__: { core: { Channel: class {}, invoke: async (command: string, args: { device: string }) => {
      assert.equal(command, 'check_local_device');
      assert.equal(args.device, 'microphone');
      requests++;
      return Promise.reject('mic-permission');
    } } },
  });
  const button = (label: string) => [...renderer.container.querySelectorAll('button')].find(b => b.textContent === label)!;
  await renderer.render(<I18nProvider locale="en"><NativeDeviceChecks capabilities={['microphone', 'gamepad']} /></I18nProvider>);
  await runWithAct(() => renderer.container.querySelector('summary')!.click());
  assert.equal(reads, 0);
  assert.equal(requests, 0);
  await runWithAct(() => button('Test gamepad').click());
  assert.match(renderer.container.textContent!, /RT 100%/);
  assert.match(renderer.container.textContent!, /L \(-100, 0\)/);
  assert.match(renderer.container.textContent!, /Vibration unavailable/);
  await runWithAct(() => button('Test vibration').click());
  assert.equal(plays, 1);
  await runWithAct(() => lock!({ locked: true }));
  assert.equal(resets, 1);
  assert.equal(lock, undefined);
  assert.doesNotMatch(renderer.container.textContent!, /RT 100%/);
  await runWithAct(() => button('Test mic').click());
  assert.equal(requests, 1);
  assert.match(renderer.container.querySelector('[role=alert]')!.textContent!, /Privacy & Security → Microphone/);
  assert.equal(renderer.container.querySelector('meter'), null);
});
