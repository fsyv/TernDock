import assert from 'node:assert/strict';
import test from 'node:test';
import React from 'react';
import { act, create, type ReactTestRenderer } from 'react-test-renderer';
import { I18nProvider } from '../../application/i18n/I18nProvider';
import { VIRTUAL_SECONDARY_ID, normalizeSunshineConfig, sunshinePeer } from '../../domain/sunshine';
import { sunshine, type SunshineDisplays } from '../../infrastructure/sunshine/bridge';
import type { Host } from '../../types';
import { installDomEnvironment } from '../test-support/renderReactDom';
import { SunshineDisplaysPanel as Panel } from './SunshineDisplaysPanel';
import { SunshineSelect } from './SunshineSelect';
import { useSunshineDisplays } from './useSunshineDisplays';

function SunshineDisplaysPanel(props: Omit<React.ComponentProps<typeof Panel>, 'displayState'> & { sessionId: string }) {
  const state = useSunshineDisplays(props.sessionId, !props.paused, props.config.displayId, true);
  return <Panel {...props} displayState={state} />;
}

const staleInventory: SunshineDisplays = {
  displays: [{ id: 'physical', name: 'QSN-CBB', active: false }],
  vddState: 'ready', currentId: 'vdd', scales: [100, 125],
};
const liveInventory: SunshineDisplays = {
  ...staleInventory,
  displays: [{ id: 'vdd', name: 'Zako HDR', active: true, isVirtual: true }],
};

for (const scenario of ['updates', 'missing', 'inactive', 'unavailable', 'reconnect', 'live-only', 'conflicting-pin'] as const) {
  test('Sunshine display readback after a capture change: ' + scenario, async t => {
    const dom = installDomEnvironment();
    t.mock.timers.enable({ apis: ['setTimeout'] });
    const configure = t.mock.fn();
    let data = staleInventory;
    const fetch = t.mock.method(sunshine, 'displays', async () => data);
    const panel = (paused = false) => (
      <I18nProvider locale="en"><SunshineDisplaysPanel sessionId="abc"
        stats={{ width: 1920, height: 1080 }} config={normalizeSunshineConfig({ width: 3840, height: 2160 })}
        configure={configure} onClose={() => {}} paused={paused} /></I18nProvider>
    );
    let tree: ReactTestRenderer;
    const content = () => JSON.stringify(tree.toJSON());
    const tick = async (ms: number) => act(async () => { t.mock.timers.tick(ms); });
    try {
      await act(async () => { tree = create(panel()); });
      assert.equal(fetch.mock.callCount(), 1);
      assert.match(content(), /Rechecking host displays/);
      assert.match(content(), /1920 × 1080/);
      assert.doesNotMatch(content(), /Create or use|3840|Remote Windows scaling/);
      if (scenario === 'reconnect') {
        await act(async () => { tree.update(panel(true)); });
        await tick(5000);
        assert.equal(fetch.mock.callCount(), 1);
        data = liveInventory;
        await act(async () => { tree.update(panel()); });
      } else {
        if (scenario === 'updates') data = liveInventory;
        if (scenario === 'inactive') data = { ...staleInventory, currentId: 'physical' };
        if (scenario === 'unavailable') data = { ...staleInventory, currentId: undefined };
        if (scenario === 'live-only' || scenario === 'conflicting-pin') {
          data = { ...staleInventory, currentName: 'Zako HDR', currentVirtual: true,
            captureOutputId: scenario === 'conflicting-pin' ? 'physical' : null };
        }
        await tick(3000);
        assert.equal(fetch.mock.callCount(), 1);
        await tick(100);
      }
      await tick(10_000);
      assert.equal(fetch.mock.callCount(), 2);
      assert.equal(configure.mock.callCount(), 0);
      assert.doesNotMatch(content(), /Create or use|Return to default|Rechecking host displays/);
      if (scenario === 'updates' || scenario === 'reconnect') {
        assert.match(content(), /Streaming from a virtual display/);
        assert.match(content(), /Zako HDR/);
        assert.equal(tree!.root.findAllByType(SunshineSelect).length, 1);
      } else if (scenario === 'live-only') {
        assert.match(content(), /Zako HDR/);
        assert.match(content(), /switching is temporarily unavailable/);
        assert.equal(tree!.root.findAllByType(SunshineSelect).length, 1);
      } else {
        assert.match(content(), /could not confirm the current display/);
        assert.doesNotMatch(content(), /Zako HDR/);
        assert.equal(tree!.root.findAllByType(SunshineSelect).length, 0);
        assert.equal(tree!.root.findAllByType('button').filter(b => !b.props.disabled).length, 1);
      }
    } finally {
      await act(async () => tree?.unmount());
      t.mock.timers.reset();
      dom.cleanup();
    }
  });
}

test('same PC extension uses a distinct pairing, never copying passwords or device grants', () => {
  const host: Host = { id: 'rdp', label: 'Office', hostname: 'pc.test', port: 3389,
    protocol: 'rdp', sunshineConfig: {enabled: true, port: 47989}, username: 'fixture',
    tags: ['tag'], password: 'sensitive', os: 'windows' };
  const next = sunshinePeer(host, [host], 48989)!;
  assert.notEqual(next.id, host.id);
  assert.equal(next.port, 48989);
  assert.equal(next.sunshineConfig?.openMode, 'window');
  assert.equal(next.sunshineConfig?.audio, false);
  assert.equal(next.password, undefined);
  assert.equal(next.username, '');
  assert.equal(sunshinePeer(host, [host, next], 48989)?.id, next.id);
  for (const port of [47989, -1, 0, 65536, 4.6]) assert.equal(sunshinePeer(host, [], port), undefined);
});

for (const mode of ['virtual', 'fixed', 'default', 'unsupported'] as const) {
  test('Sunshine display management: ' + mode, async t => {
    const dom = installDomEnvironment();
    const inventory: SunshineDisplays = {
      displays: [{ id: 'screen', name: 'Panel', active: true, primary: true }],
      vddState: mode === 'unsupported' ? null : 'ready',
      captureOutputId: mode === 'fixed' ? 'screen' : null,
      peerPort: mode === 'fixed' ? 48989 : null,
      currentId: 'screen', scale: 100, scales: [100, 125],
    };
    t.mock.method(sunshine, 'displays', async () => inventory);
    const peer = t.mock.method(sunshine, 'openPeer', async () => {});
    const scale = t.mock.method(sunshine, 'displayScale', async () => ({effective: true, restartRequired: false}));
    const change = t.mock.fn();
    const close = t.mock.fn();
    let tree: ReactTestRenderer;
    try {
      await act(async () => {
        tree = create(<I18nProvider locale="en"><SunshineDisplaysPanel sessionId="abc"
          config={normalizeSunshineConfig({ displayId: mode === 'default' ? VIRTUAL_SECONDARY_ID : '' })}
          configure={change} onClose={close} /></I18nProvider>);
      });
      const buttons = (label: string) => tree!.root.findAllByType('button')
        .filter(b => b.children.some(child => typeof child === 'string' && child.includes(label)));
      assert.equal(buttons('Create or use').length, mode === 'virtual' ? 1 : 0);
      assert.equal(buttons('Open extension').length, mode === 'fixed' ? 1 : 0);
      if (mode === 'unsupported') {
        await act(async () => tree!.root.findByType(SunshineSelect).props.onChange('125'));
        assert.deepEqual(scale.mock.calls[0].arguments, ['abc', 'screen', 125]);
        assert.equal(close.mock.callCount(), 0);
      } else {
        const label = mode === 'fixed' ? 'Open extension' : mode === 'virtual' ? 'Create or use' : 'Return to default';
        await act(async () => { buttons(label)[0].props.onClick(); });
        if (mode === 'fixed') assert.deepEqual(peer.mock.calls[0].arguments, ['abc', 48989]);
        else assert.deepEqual(change.mock.calls[0].arguments, [{displayId:mode === 'virtual' ? VIRTUAL_SECONDARY_ID : ''}]);
        assert.equal(close.mock.callCount(), 1);
      }
    } finally {
      await act(async () => tree?.unmount());
      dom.cleanup();
    }
  });
}
