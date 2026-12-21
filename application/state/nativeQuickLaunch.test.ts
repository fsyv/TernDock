import assert from 'node:assert/strict';
import test from 'node:test';
import { withNativeDesktop } from '../../domain/nativeDesktop';
import { extraGrant } from '../../domain/nativeGrants';
import { viewOnly } from '../../domain/nativeHost';
import { sunshine, type SunshineEvent } from '../../infrastructure/sunshine/bridge';
import { forgetQuickLaunch, launchWhenReady, quickLaunchTarget, updateQuickLaunch } from './nativeQuickLaunch';
import { presentationSettings, viewPreferenceKey } from './nativeViewSettings';
import { createHostTerminalSession } from './sessionFactories';

test('a saved application requires a fresh authorized catalog, exact device and one explicit launch', async t => {
  const plugin = 'viewer.example';
  const host = withNativeDesktop({
    id: 'test', label: 'Host', hostname: '192.168.1.10', os: 'windows', username: '', tags: [],
  }, plugin, 45678);
  const app = { id: 'app:editor', title: 'Editor', kind: 'app' } as const;
  const peerId = 'a'.repeat(64);
  const calls: unknown[][] = [];
  t.mock.method(sunshine, 'openNativeSurface', async (...args: unknown[]) => { calls.push(args); });
  for (const scenario of ['changed-peer', 'new-title', 'paused', 'allowed']) {
    const s = createHostTerminalSession(scenario, host);
    t.after(() => forgetQuickLaunch(s.id));
    const emit = (e: Pick<SunshineEvent, 'type'> & Partial<SunshineEvent>) =>
      updateQuickLaunch(s, { sessionId: s.id, hostId: host.id, ...e });
    const pending = launchWhenReady(s.id, host, plugin, { ...app, peerId });
    emit({ type: 'grant', peerId: scenario === 'changed-peer' ? 'b'.repeat(64) : peerId,
      permissions: { ...viewOnly, input: true, extra: extraGrant({ applications: true }) } });
    emit({ type: 'ready' });
    if (scenario === 'paused') emit({ type: 'pause', paused: true });
    assert.equal(calls.length, 0);
    emit({ type: 'surfaces', capabilities: ['window'],
      surfaces: [{ ...app, title: scenario === 'new-title' ? 'Different' : app.title }] });
    emit({ type: 'ready' });
    if (scenario !== 'allowed') await assert.rejects(pending);
    else await pending;
    assert.equal(viewPreferenceKey(s, app, undefined), undefined);
    assert.notEqual(viewPreferenceKey(s, app, peerId), viewPreferenceKey(s, app, 'f'.repeat(64)));
    assert.equal(viewPreferenceKey(s, app, peerId),
      viewPreferenceKey(s, { id: 'window:ephemeral', title: 'private', kind: 'window', parentId: app.id }, peerId));
  }
  assert.deepEqual(calls, [['allowed', app.id, { expectedPeer: peerId, expectedTitle: app.title }]]);
  assert.deepEqual(presentationSettings({ fps: 240, viewOnly: false, gamepad: true, clipboard: true }), { fps: 240 });
});

test('host-menu app launches are bound to the exact live session, current catalog and active permissions', t => {
  const plugin = 'viewer.example';
  const host = withNativeDesktop({
    id: 'pc', label: 'Host', hostname: '192.168.1.10', os: 'windows', username: '', tags: [],
  }, plugin, 45678);
  const session = createHostTerminalSession('native-1', host);
  t.after(() => forgetQuickLaunch(session.id));
  const emit = (event: Pick<SunshineEvent, 'type'> & Partial<SunshineEvent>) =>
    updateQuickLaunch(session, { sessionId: session.id, hostId: host.id, ...event });
  const target = () => quickLaunchTarget(host, plugin);
  const app = { id: 'app:editor', kind: 'app', title: 'Editor' } as const;
  const permissions = { ...viewOnly, input: true, extra: extraGrant({ applications: true }) };
  emit({ type: 'grant', permissions });
  emit({ type: 'surfaces', surfaces: [app, { id: 'window:123', kind: 'window', title: 'Private document', parentId: app.id }],
    capabilities: ['window'] });
  assert.equal(target(), undefined);
  emit({ type: 'ready' });
  assert.deepEqual(target()?.apps.map(a => a.id), [app.id]);
  assert.equal(quickLaunchTarget({ ...host, hostname: '192.168.1.11' }, plugin), undefined);
  assert.equal(quickLaunchTarget(withNativeDesktop(host, plugin, 1234), plugin), undefined);
  emit({ type: 'pause', paused: true });
  assert.equal(target(), undefined);
  emit({ type: 'pause', paused: false });
  assert.equal(target()?.id, session.id);
  emit({ type: 'config', config: { viewOnly: true } });
  assert.equal(target(), undefined);
  emit({ type: 'config', config: { viewOnly: false } });
  assert.equal(target()?.id, session.id);
  emit({ type: 'surfaces', surfaces: [], capabilities: ['window'] });
  assert.equal(target(), undefined);
  emit({ type: 'surfaces', surfaces: [app], capabilities: ['window'] });
  emit({ type: 'grant', permissions: viewOnly });
  assert.equal(target(), undefined);
  emit({ type: 'closed' });
  assert.equal(target(), undefined);
});
