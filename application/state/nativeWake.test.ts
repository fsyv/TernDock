import assert from 'node:assert/strict';
import test from 'node:test';
import type { Host } from '../../domain/models';
import { withNativeDesktop } from '../../domain/nativeDesktop';
import { resolveTerminalSessionHost } from '../../domain/terminalHostResolution';
import { localStorageAdapter } from '../../infrastructure/persistence/localStorageAdapter';
import { nativeLan } from '../../infrastructure/services/nativeLan';
import { forgetWake, learnWake, readWake, wakeEndpoint, wakeMac } from './nativeWake';
import { createHostTerminalSession } from './sessionFactories';

const saved: Host = {
  id: 'id', hostname: '192.168.1.7', protocol: 'rdp', port: 3389, os: 'windows',
  label: 'Office', username: 'someone', password: 'test-only', tags: [],
};
const plugin = 'example.viewer';
const port = 45970;
const observed = '001122334455';

function cache(t: test.TestContext) {
  const entries = new Map<string, string>();
  t.mock.method(localStorageAdapter, 'readString', (key: string) => entries.get(key) ?? null);
  t.mock.method(localStorageAdapter, 'writeString', (key: string, value: string) => {
    entries.set(key, value);
    return true;
  });
  t.mock.method(localStorageAdapter, 'removeByPrefix', (prefix: string) => {
    for (const key of entries.keys()) if (key.startsWith(prefix)) entries.delete(key);
  });
  return entries;
}

test('a companion learns only its desktop endpoint, coalesces ready events and clears all projections on removal', async t => {
  const entries = cache(t);
  const calls: unknown[][] = [];
  t.mock.method(nativeLan, 'learnWake', async (...args: unknown[]) => {
    calls.push(args);
    return observed;
  });
  const target = wakeEndpoint(saved, plugin, port)!;
  assert.ok(target);
  assert.doesNotMatch(JSON.stringify(target), /test-only|someone|3389/);
  await Promise.all([1, 2].map(() => learnWake(target, 'tab', () => true)));
  assert.deepEqual(calls, [[plugin, 'tab', saved.hostname]]);
  assert.equal(readWake(target), observed);
  assert.equal(wakeMac(withNativeDesktop(saved, plugin, port)), observed);
  assert.equal(readWake(wakeEndpoint(saved, 'other.viewer', port)), undefined);
  assert.equal(readWake(wakeEndpoint(saved, plugin, port + 1)), undefined);
  assert.equal(readWake(wakeEndpoint({ ...saved, hostname: '192.168.1.8' }, plugin, port)), undefined);
  assert.equal(wakeEndpoint({ ...saved, hostname: '127.0.0.1' }, plugin, port), undefined);
  const other = wakeEndpoint({ ...saved, id: 'id2' }, plugin, port)!;
  await learnWake(other, 'other', () => true);
  await learnWake(wakeEndpoint(saved, 'other.viewer', port)!, 'tab2', () => true);
  forgetWake(saved);
  assert.equal(entries.size, 1);
  assert.equal(readWake(other), observed);
});

test('late lookups and stale plugin settings cannot replace an explicit adapter or enable automatic wake', async t => {
  const entries = cache(t);
  const lookup = t.mock.method(nativeLan, 'learnWake', async () => observed);
  const host = withNativeDesktop(saved, plugin, port);
  const override = { ...host, desktopWakeMac: '02:aa:22:33:44:55', desktopAutoWake: true };
  await learnWake(wakeEndpoint(host)!, 'tab', () => false);
  await learnWake(wakeEndpoint(override)!, 'tab', () => true);
  assert.equal(lookup.mock.callCount(), 1);
  assert.equal(entries.size, 0);
  await learnWake(wakeEndpoint(host)!, 'tab', () => true);
  assert.equal(wakeMac(override), '02AA22334455');
  assert.equal(wakeMac({ ...override, desktopWakeMac: '02:aa' }), undefined);
  assert.equal(wakeEndpoint(override, 'other.viewer', port), undefined);
  assert.equal(wakeEndpoint(override, plugin, port + 1), undefined);
  for (const source of [
    { ...saved, desktopWakeMac: override.desktopWakeMac, desktopAutoWake: true },
    withNativeDesktop(override, 'other.viewer', port),
    withNativeDesktop(override, plugin, port + 1),
  ]) {
    const projection = resolveTerminalSessionHost({
      session: createHostTerminalSession('tab', host), hosts: [source], groupConfigs: [],
      proxyProfiles: [], localOs: 'windows',
    });
    assert.equal(projection.password, undefined);
    assert.equal(projection.desktopWakeMac, undefined);
    assert.equal(projection.desktopAutoWake, undefined);
  }
});
