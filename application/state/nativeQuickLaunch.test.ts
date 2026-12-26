import assert from 'node:assert/strict';
import test from 'node:test';
import { withNativeDesktop } from '../../domain/nativeDesktop';
import { surfaceSession } from '../../domain/desktopSurfaces';
import { extraGrant } from '../../domain/nativeGrants';
import { viewOnly } from '../../domain/nativeHost';
import { sunshine, type SunshineEvent } from '../../infrastructure/sunshine/bridge';
import { createElement } from 'react';
import { installDomEnvironment, createDomRenderer } from '../../components/test-support/renderReactDom';
import { localStorageAdapter } from '../../infrastructure/persistence/localStorageAdapter';
import { desktopScope, useFavoriteApps, forgetQuickLaunch, launchWhenReady, openCatalogItem, quickLaunchTarget, updateQuickLaunch } from './nativeQuickLaunch';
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
  emit({ type: 'grant', permissions });
  assert.equal(target(), undefined);
  emit({ type: 'surfaces', surfaces: [app], capabilities: ['window'] });
  assert.equal(target()?.id, session.id);
  emit({ type: 'grant', permissions, peerId: 'c'.repeat(64) });
  assert.equal(target(), undefined);
  emit({ type: 'closed' });
  assert.equal(target(), undefined);
});

test('a direct launch uses a single existing window without waiting for desktop video and never guesses between documents', async t => {
  const plugin = 'terndock.remote';
  const host = withNativeDesktop({
    id: 'machine', label: 'Host', hostname: '192.168.1.10', os: 'windows', username: '', tags: [],
  }, plugin, 45678);
  const peerId = '7'.repeat(64);
  const app = { id: 'app:editor', title: 'Editor', kind: 'app' } as const;
  const first = { id: 'window:1', parentId: app.id, kind: 'window', title: 'file' } as const;
  const second = { ...first, id: 'window:2' };
  const calls: unknown[][] = [];
  t.mock.method(sunshine, 'openNativeSurface', async (...args: unknown[]) => { calls.push(args); });
  for (const [id, surfaces] of [['one', [app, first]], ['many', [app, first, second]]] as const) {
    const session = { ...createHostTerminalSession(id, host), nativeCatalog: true };
    t.after(() => forgetQuickLaunch(id));
    const emit = (event: Pick<SunshineEvent, 'type'> & Partial<SunshineEvent>) =>
      updateQuickLaunch(session, { sessionId: id, hostId: host.id, ...event });
    const pending = launchWhenReady(id, host, plugin, { ...app, peerId });
    emit({ type: 'grant', peerId, permissions: { ...viewOnly, input: true, extra: extraGrant({ applications: true }) } });
    emit({ type: 'surfaces', capabilities: ['window'], surfaces: [...surfaces] });
    await pending;
    const view = quickLaunchTarget(host, plugin);
    assert.ok(view);
    emit({ type: 'surfaces', capabilities: ['window'], surfaces: [app] });
    await assert.rejects(openCatalogItem(view, first.id));
    emit({ type: 'closed' });
  }
  assert.deepEqual(calls, [['one', first.id, { newInstance: false, catalogPeer: peerId }]]);
});

test('a launcher shortcut ignores windows that only inherit its authorization', async t => {
  const plugin = 'terndock.remote';
  const host = withNativeDesktop({
    id: 'launcher', label: 'Host', hostname: '192.168.1.10', os: 'windows', username: '', tags: [],
  }, plugin, 45678);
  const peerId = '7'.repeat(64);
  const app = { id: 'app:launcher', title: 'Library', kind: 'app' } as const;
  const library = { id: 'window:1', parentId: app.id, kind: 'window', title: 'Library' } as const;
  const game = { ...library, id: 'window:g-' + '1'.repeat(32), title: 'Game' };
  const calls: unknown[][] = [];
  t.mock.method(sunshine, 'openNativeSurface', async (...args: unknown[]) => { calls.push(args); });
  for (const [id, surfaces] of [['both', [app, game, library]], ['only-game', [app, game]]] as const) {
    const session = { ...createHostTerminalSession(id, host), nativeCatalog: true };
    t.after(() => forgetQuickLaunch(id));
    const pending = launchWhenReady(id, host, plugin, { ...app, peerId });
    updateQuickLaunch(session, { sessionId: id, hostId: host.id, type: 'grant', peerId,
      permissions: { ...viewOnly, input: true, extra: extraGrant({ applications: true }) } });
    updateQuickLaunch(session, { sessionId: id, hostId: host.id, type: 'surfaces', capabilities: ['window'], surfaces: [...surfaces] });
    await pending;
    assert.notEqual(viewPreferenceKey(session, game, peerId), viewPreferenceKey(session, library, peerId));
    forgetQuickLaunch(id);
  }
  assert.deepEqual(calls, [
    ['both', library.id, { newInstance: false, catalogPeer: peerId }],
    ['only-game', app.id, { expectedPeer: peerId, expectedTitle: app.title }],
  ]);
});

test('starred apps survive reopening beyond the first 32 without leaking shortcuts to another peer', async t => {
  const dom = installDomEnvironment();
  const renderer = await createDomRenderer(document);
  t.after(async () => { await renderer.unmount(); dom.cleanup(); });
  const saved = new Map<string, string>();
  t.mock.method(localStorageAdapter, 'readString', (key: string) => saved.get(key) ?? null);
  t.mock.method(localStorageAdapter, 'write', (key: string, value: unknown) => {
    saved.set(key, JSON.stringify(value));
    return true;
  });
  let apps!: ReturnType<typeof useFavoriteApps>;
  function Probe({ peer }: { peer: string }) {
    apps = useFavoriteApps('editor', peer);
    return null;
  }
  const peer = 'a'.repeat(64);
  await renderer.render(createElement(Probe, { peer }));
  for (let i = 0; i < 40; i++) {
    assert.ok(apps.toggle({ id: 'app:' + i, kind: 'app', title: 'Editor ' + i }));
  }
  await renderer.render(createElement(Probe, { peer: 'b'.repeat(64) }));
  assert.equal(apps.shortcuts.length, 0);
  await renderer.render(createElement(Probe, { peer }));
  assert.equal(apps.ids.length, 40);
  assert.equal(apps.shortcuts.length, 40);
  assert.equal(apps.shortcuts[39].id, 'app:0');
});

test('recent windows use catalog names and clearing history never unbinds favorites from their device', async t => {
  const dom = installDomEnvironment();
  const renderer = await createDomRenderer(document);
  const plugin = 'terndock.remote';
  const host = withNativeDesktop({
    id: 'studio', label: 'Studio', hostname: '192.168.1.11', os: 'windows', username: '', tags: [],
  }, plugin, 45678);
  const app = { id: 'app:editor', title: 'Editor', kind: 'app' } as const;
  const root = createHostTerminalSession('studio-root', host);
  const child = surfaceSession(root, { kind: 'window', id: 'window:1', parentId: app.id, title: 'private.txt' }, 'studio-child');
  const peer = 'c'.repeat(64);
  const saved = new Map<string, string>();
  t.mock.method(localStorageAdapter, 'readString', (key: string) => saved.get(key) ?? null);
  t.mock.method(localStorageAdapter, 'write', (key: string, value: unknown) => {
    saved.set(key, JSON.stringify(value));
    return true;
  });
  t.mock.method(localStorageAdapter, 'remove', (key: string) => { saved.delete(key); });
  t.after(async () => {
    await renderer.unmount();
    forgetQuickLaunch(root.id);
    forgetQuickLaunch(child.id);
    dom.cleanup();
  });
  let apps!: ReturnType<typeof useFavoriteApps>;
  function Probe({ live }: { live?: string }) {
    apps = useFavoriteApps(desktopScope(plugin, host.id, 45678), live, host.hostname);
    return null;
  }
  const grant = (session: typeof root, peerId: string) => updateQuickLaunch(session, {
    type: 'grant', sessionId: session.id, hostId: host.id, peerId,
    permissions: { ...viewOnly, input: true, extra: extraGrant({ applications: true }) },
  });
  grant(root, peer);
  updateQuickLaunch(root, { type: 'surfaces', sessionId: root.id, hostId: host.id, capabilities: ['window'], surfaces: [app] });
  updateQuickLaunch(child, { type: 'ready', sessionId: child.id, hostId: host.id });
  grant(child, peer);
  await renderer.render(createElement(Probe, { live: peer }));
  assert.deepEqual(apps.recent, [app.id]);
  assert.equal([...saved.values()].some(raw => raw.includes('private.txt')), false);
  assert.ok(apps.toggle(app));
  assert.ok(apps.forgetRecent());
  await renderer.render(createElement(Probe, {}));
  assert.deepEqual(apps.recent, []);
  assert.deepEqual(apps.shortcuts.map(item => item.title), ['Editor']);
  grant(root, 'd'.repeat(64));
  await renderer.render(createElement(Probe, {}));
  assert.deepEqual(apps.shortcuts, []);
});
