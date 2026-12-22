import assert from 'node:assert/strict';
import test from 'node:test';
import React from 'react';
import { deviceChecks, type DeviceSample } from '../../infrastructure/services/nativeDeviceChecks';
import { createDomRenderer, dispatchDomEvent, installDomEnvironment, runWithAct } from '../test-support/renderReactDom';

test('checks are opt-in, vibrate only the selected slot and discard late levels after blur', async t => {
  const env = installDomEnvironment();
  Object.defineProperty(env.window.navigator, 'platform', { configurable: true, value: 'Win32' });
  const renderer = await createDomRenderer(env.document);
  t.after(async () => { await renderer.unmount(); env.cleanup(); });
  const { I18nProvider } = await import('../../application/i18n/I18nProvider');
  const { NativeDeviceChecks } = await import('./NativeDeviceChecks');
  const runs: { id: number; sample: (sample: DeviceSample) => void; finish: () => void }[] = [];
  t.mock.method(deviceChecks, 'start', (id: number, _kind: string, sample: (value: DeviceSample) => void) =>
    new Promise<void>(finish => runs.push({ id, sample, finish })));
  const stop = t.mock.method(deviceChecks, 'stop', async () => {});
  const vibrate = t.mock.method(deviceChecks, 'vibrate', async () => {});
  const button = (label: string) => [...renderer.container.querySelectorAll('button')].find(b => b.textContent === label)!;
  const render = (capabilities: string[]) => renderer.render(
    <I18nProvider locale="en"><NativeDeviceChecks capabilities={capabilities} /></I18nProvider>);
  await render([]);
  assert.equal(renderer.container.querySelector('details'), null);
  await render(['microphone', 'gamepad']);
  await runWithAct(() => renderer.container.querySelector('summary')!.click());
  assert.equal(runs.length, 0);
  await runWithAct(() => button('Test mic').click());
  await runWithAct(() => runs[0].sample({ name: 'Headset', level: 42 }));
  assert.equal(renderer.container.querySelector('meter')?.value, 42);
  await dispatchDomEvent(env.window, new env.window.Event('blur'));
  assert.deepEqual(stop.mock.calls[0].arguments, [runs[0].id]);
  assert.equal(renderer.container.querySelector('meter'), null);
  await runWithAct(() => button('Test gamepad').click());
  await runWithAct(() => {
    runs[1].sample({ controllers: [{ slot: 2, axes: [-32768, 0, 0, 0], triggers: [0, 255], buttons: 4096 }] });
    runs[0].sample({ name: 'Stale mic', level: 90 });
    runs[0].finish();
  });
  assert.doesNotMatch(renderer.container.textContent!, /Stale mic/);
  assert.match(renderer.container.textContent!, /RT 100%/);
  assert.match(renderer.container.textContent!, /L \(-100, 0\)/);
  await runWithAct(() => button('Test vibration').click());
  assert.deepEqual(vibrate.mock.calls[0].arguments, [runs[1].id, 2]);
  await render([]);
  assert.deepEqual(stop.mock.calls[1].arguments, [runs[1].id]);
  runs[1].finish();
});
