import assert from 'node:assert/strict';
import test from 'node:test';
import { act } from 'react';
import { I18nProvider } from '../../application/i18n/I18nProvider';
import { createDomRenderer, installDomEnvironment } from '../test-support/renderReactDom';
import { SunshineUsb } from './SunshineUsb';

const controller = { busId: '1-3', deviceId: 'fingerprint', name: 'Controller', vidPid: '0001:1234', state: 'ready' };
const devices = [controller, { ...controller, name: 'Keyboard', busId: '1-5', state: 'protected' },
  { ...controller, name: 'Printer', busId: '1-7', state: 'unshared' }];
const status = { devices, local: 'ready', host: 'ready', links: [] };
const mapped = { busId: controller.busId, name: controller.name, state: 'mapped' };
type Call = { action: string; input: Record<string, unknown> };

async function setup(invoke: (call: Call) => unknown) {
  const dom = installDomEnvironment();
  const root = await createDomRenderer(dom.document);
  const calls: Call[] = [];
  Object.assign(dom.window, { __TAURI__: { core: {
    invoke: async (cmd: string, call: Call) => {
      assert.equal(cmd, 'sunshine');
      calls.push(call);
      return invoke(call);
    },
  } } });
  const render = (id: string) => root.render(<I18nProvider locale="en"><SunshineUsb sessionId={id} /></I18nProvider>);
  const buttons = (label: string) => Array.from(root.container.querySelectorAll('button')).filter(b => b.textContent === label);
  const click = async (label: string) => {
    const [button] = buttons(label);
    assert.ok(button && !button.disabled, 'Expected available action ' + label);
    await act(async () => { button.click(); });
  };
  return { render, buttons, click, calls, root, async close() { await root.unmount(); dom.cleanup(); } };
}

test('USB requires per-device confirmation and never maps unshared or protected devices', async () => {
  const ui = await setup(call => {
    if (call.action === 'usbConnect') return { links: [mapped] };
    return status;
  });
  try {
    await ui.render('A');
    assert.equal(ui.buttons('Map').length, 1);
    await ui.click('Map');
    assert.match(ui.root.container.textContent ?? '', /exclusive use/);
    await ui.click('Cancel');
    await ui.click('Map');
    assert.deepEqual(ui.calls, [{ action: 'usbStatus', input: { sessionId: 'A' } }]);
    await ui.click('Confirm mapping');
    assert.deepEqual(ui.calls[1], { action: 'usbConnect', input: {
      sessionId: 'A', busId: '1-3', deviceId: 'fingerprint',
    } });
    assert.match(ui.root.container.textContent ?? '', /USB\/IP connected/);
    await ui.click('Disconnect');
    assert.deepEqual(ui.calls[2], { action: 'usbDisconnect', input: { sessionId: 'A', busId: '1-3' } });
    assert.equal(ui.buttons('Map').length, 1);
  } finally {
    await ui.close();
  }
});

test('changing sessions clears confirmation and preserves disconnect when a probe fails', async () => {
  const ui = await setup(({ input }) => input.sessionId === 'A' ? status : {
    devices: [], links: [mapped], host: 'disabled', local: 'missingExporter',
  });
  try {
    await ui.render('A');
    await ui.click('Map');
    await ui.render('B');
    assert.equal(ui.buttons('Confirm mapping').length, 0);
    assert.match(ui.root.container.textContent ?? '', /Enable USB forwarding/);
    assert.match(ui.root.container.textContent ?? '', /Install usbipd-win/);
    await ui.click('Disconnect');
    assert.deepEqual(ui.calls[2], { action: 'usbDisconnect', input: { sessionId: 'B', busId: '1-3' } });
  } finally {
    await ui.close();
  }
});

test('a failed refresh cannot map a stale USB device, and existing devices can still be disconnected', async () => {
  let fail = false;
  const ui = await setup(call => {
    if (call.action === 'usbDisconnect') return { links: [] };
    if (fail) throw 'exporterError';
    return { ...status, links: [{ ...mapped, busId: '1-2' }] };
  });
  try {
    await ui.render('A');
    await ui.click('Map');
    fail = true;
    await ui.click('Refresh');
    assert.match(ui.root.container.textContent!, /Check the local usbipd-win service/);
    assert.doesNotMatch(ui.root.container.textContent!, /USB\/IP connected/);
    assert.equal(ui.buttons('Map').length, 0);
    assert.equal(ui.buttons('Confirm mapping').length, 0);
    await ui.click('Disconnect');
    assert.deepEqual(ui.calls[2], { action: 'usbDisconnect', input: { sessionId: 'A', busId: '1-2' } });
    fail = false;
    await ui.click('Refresh');
    assert.equal(ui.buttons('Map').length, 1);
    assert.equal(ui.calls.some(call => call.action === 'usbConnect'), false);
  } finally {
    await ui.close();
  }
});

test('a device replacement requires a fresh USB selection and confirmation', async () => {
  let selected = controller;
  const ui = await setup(call => {
    if (call.action === 'usbConnect' && call.input.deviceId !== selected.deviceId) throw 'deviceChanged';
    return { ...status, devices: [selected] };
  });
  try {
    await ui.render('A');
    await ui.click('Map');
    selected = { ...controller, deviceId: 'new-fingerprint', name: 'Replacement' };
    await ui.click('Confirm mapping');
    assert.match(ui.root.container.textContent!, /Device or sharing changed/);
    assert.equal(ui.buttons('Map').length, 0);
    await ui.click('Refresh');
    assert.match(ui.root.container.textContent!, /Replacement/);
    assert.equal(ui.buttons('Confirm mapping').length, 0);
    await ui.click('Map');
    await ui.click('Confirm mapping');
    assert.equal(ui.calls.at(-1)?.input.deviceId, 'new-fingerprint');
  } finally {
    await ui.close();
  }
});

test('USB link polling invalidates confirmations on failure and recovers without remapping', async t => {
  let offline = true;
  const ui = await setup(({ input }) => {
    if (input.linksOnly && offline) throw 'unreachable';
    return { ...status, links: [{ ...mapped, busId: '1-2' }] };
  });
  t.mock.timers.enable({ apis: ['setTimeout'] });
  try {
    await ui.render('A');
    await ui.click('Map');
    await act(async () => { t.mock.timers.tick(750); });
    assert.match(ui.root.container.textContent!, /Connection status unknown/);
    assert.equal(ui.buttons('Confirm mapping').length, 0);
    assert.equal(ui.buttons('Map')[0].disabled, true);
    offline = false;
    await act(async () => { t.mock.timers.tick(1000); });
    assert.match(ui.root.container.textContent!, /USB\/IP connected/);
    assert.equal(ui.buttons('Map')[0].disabled, false);
    assert.ok(ui.calls.every(call => call.action === 'usbStatus'));
  } finally {
    await ui.close();
    t.mock.timers.reset();
  }
});
