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
