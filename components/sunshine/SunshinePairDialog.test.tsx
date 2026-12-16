import assert from 'node:assert/strict';
import test from 'node:test';
import { setTimeout as delay } from 'node:timers/promises';
import React from 'react';
import { act, create, type ReactTestRenderer } from 'react-test-renderer';
import { I18nProvider } from '../../application/i18n/I18nProvider';
import { sunshine } from '../../infrastructure/sunshine/bridge';
import type { Host } from '../../types';
import { installDomEnvironment } from '../test-support/renderReactDom';
import { SunshinePairDialog } from './SunshinePairDialog';
import { RdpPairingHint } from './RdpPairingHint';
import { activeTabStore } from '../../application/state/activeTabStore';
import { registerAppSessionRuntime, registerAppVaultRuntime, type AppSessionRuntime, type AppVaultRuntime } from '../../application/state/appRuntimeBridge';
import { createDomRenderer } from '../test-support/renderReactDom';

const host: Host = {
  id: 'pc', label: 'PC', hostname: 'pc.test', username: '', os: 'windows',
  protocol: 'sunshine', port: 47989, tags: [],
};

test('pair from a saved RDP host, reveal only on its active tab, then return without stealing focus', async t => {
  const dom = installDomEnvironment();
  const view = await createDomRenderer(document);
  const rdp = { ...host, id: 'saved', protocol: 'rdp', hostname: 'PC.TEST', port: 3389 } as Host;
  const live = { id: 'remote', hostname: 'pc.test', protocol: 'rdp', status: 'connected' };
  const open = t.mock.fn();
  const runtime = (...sessions: typeof live[]) =>
    registerAppSessionRuntime({ sessions, connectToHostRemoteDesktop: open } as unknown as AppSessionRuntime);
  registerAppVaultRuntime({ hosts: [rdp] } as AppVaultRuntime);
  runtime();
  const previous = activeTabStore.getActiveTabId();
  activeTabStore.setActiveTabId('stream');
  let finish!: () => void;
  const pending = new Promise<void>(resolve => { finish = resolve; });
  t.mock.method(sunshine, 'pin', async () => '7654');
  const pair = t.mock.method(sunshine, 'pair', () => pending);
  const connected = t.mock.fn();
  const render = (visible: boolean) => view.render(<I18nProvider locale="en">
    <SunshinePairDialog inTab visible={visible} tabId="stream" host={host} onPaired={connected} onClose={() => {}} />
    <RdpPairingHint sessionId="remote" />
    <div id="other"><RdpPairingHint sessionId="other" /></div>
  </I18nProvider>);
  const click = async (label: string) => {
    const button = Array.from(document.querySelectorAll('button')).find(b => b.textContent?.includes(label));
    assert.ok(button, label);
    await act(async () => { button.click(); await delay(25); });
  };
  try {
    await render(true);
    await act(async () => { await delay(20); });
    await click('Connect via RDP');
    assert.deepEqual(open.mock.calls[0].arguments, [rdp, 'rdp']);
    await act(async () => runtime(live));
    await click('Pair via RDP');
    assert.equal(activeTabStore.getActiveTabId(), 'remote');
    await render(false);
    assert.match(document.body.textContent!, /TernDock-/);
    assert.doesNotMatch(document.body.textContent!, /7654/);
    await click('Show PIN');
    assert.match(document.body.textContent!, /7654/);
    assert.equal(document.getElementById('other')!.textContent, '');
    await act(async () => { window.dispatchEvent(new window.Event('blur')); });
    assert.doesNotMatch(document.body.textContent!, /7654/);
    await act(async () => runtime(live, { ...live, id: 'duplicate' }));
    assert.equal(document.body.textContent, '');
    await act(async () => runtime({ ...live, hostname: 'other.test' }));
    assert.equal(document.body.textContent, '');
    await act(async () => runtime(live));
    await click('Show PIN');
    await act(async () => finish());
    assert.doesNotMatch(document.body.textContent!, /7654/);
    assert.match(document.body.textContent!, /Paired/);
    assert.equal(connected.mock.callCount(), 0);
    await click('Start stream');
    assert.equal(activeTabStore.getActiveTabId(), 'stream');
    await render(true);
    assert.equal(connected.mock.callCount(), 1);
    assert.equal(pair.mock.callCount(), 1);
  } finally {
    await view.unmount();
    registerAppSessionRuntime(null);
    registerAppVaultRuntime(null);
    activeTabStore.setActiveTabId(previous);
    dom.cleanup();
  }
});

test('retry a broken request directly on RDP with a fresh hidden PIN and device name', async t => {
  const dom = installDomEnvironment();
  const view = await createDomRenderer(document);
  const previous = activeTabStore.getActiveTabId();
  const live = { id: 'remote', hostname: host.hostname, protocol: 'rdp', status: 'connected' };
  registerAppSessionRuntime({ sessions: [live] } as unknown as AppSessionRuntime);
  activeTabStore.setActiveTabId(live.id);
  let fail!: (error: Error) => void;
  let attempt = 0;
  t.mock.method(sunshine, 'pin', async () => ++attempt === 1 ? '1234' : '5678');
  const pair = t.mock.method(sunshine, 'pair', () => new Promise<void>((_, reject) => { fail = reject; }));
  t.mock.method(sunshine, 'cancelPair', async () => {});
  const click = async (label: string) => {
    const button = Array.from(document.querySelectorAll('button')).find(b => b.textContent === label);
    assert.ok(button, label);
    await act(async () => button.click());
    await act(async () => { await delay(20); });
  };
  try {
    await view.render(<I18nProvider locale="en">
      <SunshinePairDialog inTab visible={false} tabId="stream" host={host} onPaired={() => {}} onClose={() => {}} />
      <RdpPairingHint sessionId="remote" />
    </I18nProvider>);
    await act(async () => { await delay(20); });
    await click('Show PIN');
    assert.match(document.body.textContent!, /1234/);
    await act(async () => fail(new Error('Connection reset')));
    assert.doesNotMatch(document.body.textContent!, /1234/);
    await click('Try again');
    assert.equal(activeTabStore.getActiveTabId(), live.id);
    assert.equal(pair.mock.callCount(), 2);
    assert.notEqual(pair.mock.calls[0].arguments[4], pair.mock.calls[1].arguments[4]);
    assert.doesNotMatch(document.body.textContent!, /1234|5678/);
    await click('Show PIN');
    assert.match(document.body.textContent!, /5678/);
  } finally {
    await view.unmount();
    registerAppSessionRuntime(null);
    activeTabStore.setActiveTabId(previous);
    dom.cleanup();
  }
});

test('tab pairing survives RDP switches, hides its PIN and defers playback until visible', async t => {
  const dom = installDomEnvironment();
  let finish!: () => void;
  const pending = new Promise<void>(resolve => { finish = resolve; });
  const pin = t.mock.method(sunshine, 'pin', async () => '1234');
  const pair = t.mock.method(sunshine, 'pair', () => pending);
  const cancel = t.mock.method(sunshine, 'cancelPair', async () => {});
  const connected = t.mock.fn();
  let tree: ReactTestRenderer | undefined;
  async function render(visible: boolean) {
    await act(async () => {
      const content = <I18nProvider locale="en"><SunshinePairDialog inTab visible={visible}
        host={host} onPaired={connected} onClose={() => {}} /></I18nProvider>;
      if (tree) tree.update(content);
      else tree = create(content);
    });
    await act(async () => { await delay(15); });
  }
  try {
    await render(true);
    assert.equal(tree!.root.findAllByType('section').length, 1);
    assert.match(JSON.stringify(tree!.toJSON()), /1234/);
    await render(false);
    assert.doesNotMatch(JSON.stringify(tree!.toJSON()), /1234/);
    await render(true);
    await render(false);
    assert.equal(pin.mock.callCount(), 1);
    assert.equal(pair.mock.callCount(), 1);
    assert.equal(cancel.mock.callCount(), 0);
    await act(async () => finish());
    assert.equal(connected.mock.callCount(), 0);
    await render(true);
    assert.equal(connected.mock.callCount(), 1);
    assert.equal(cancel.mock.callCount(), 0);
  } finally {
    await act(async () => tree?.unmount());
    dom.cleanup();
  }
});

test('the pairing tab preserves the failing handshake step after returning from RDP', async t => {
  const dom = installDomEnvironment();
  t.mock.method(sunshine, 'pin', async () => '4567');
  const message = '连接主机超时：验证主机密钥';
  t.mock.method(sunshine, 'pair', async () => { throw new Error(message); });
  const connected = t.mock.fn();
  let tree: ReactTestRenderer | undefined;
  const view = (visible: boolean) => <I18nProvider locale="en"><SunshinePairDialog inTab
    host={host} visible={visible} onPaired={connected} onClose={() => {}} /></I18nProvider>;
  try {
    await act(async () => { tree = create(view(true)); });
    await act(async () => { tree?.update(view(false)); await delay(15); });
    await act(async () => { tree?.update(view(true)); });
    assert.equal(tree!.root.findByProps({ role: 'alert' }).children.join(''), message);
    assert.doesNotMatch(JSON.stringify(tree!.toJSON()), /4567/);
    assert.equal(connected.mock.callCount(), 0);
  } finally {
    await act(async () => tree?.unmount());
    dom.cleanup();
  }
});

test('closing an in-flight tab only cancels its own pairing attempt', async t => {
  const dom = installDomEnvironment();
  t.mock.method(sunshine, 'pin', async () => '4567');
  const pair = t.mock.method(sunshine, 'pair', () => new Promise<void>(() => {}));
  const cancel = t.mock.method(sunshine, 'cancelPair', async () => {});
  let tree: ReactTestRenderer | undefined;
  try {
    await act(async () => {
      tree = create(<I18nProvider locale="en"><SunshinePairDialog host={host} inTab
        onPaired={() => {}} onClose={() => {}} /></I18nProvider>);
    });
    await act(async () => { await delay(15); });
    await act(async () => { tree?.unmount(); });
    assert.equal(pair.mock.callCount(), 1);
    assert.equal(cancel.mock.callCount(), 1);
    const ticket = pair.mock.calls[0].arguments[4];
    assert.ok(ticket);
    assert.deepEqual(cancel.mock.calls[0].arguments, [host.id, ticket]);
  } finally {
    dom.cleanup();
  }
});
