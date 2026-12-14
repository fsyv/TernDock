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

const host: Host = {
  id: 'pc', label: 'PC', hostname: 'pc.test', username: '', os: 'windows',
  protocol: 'sunshine', port: 47989, tags: [],
};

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
