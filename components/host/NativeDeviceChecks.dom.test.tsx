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
