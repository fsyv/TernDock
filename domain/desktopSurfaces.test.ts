import assert from 'node:assert/strict';
import { windowResize } from './desktopSurfaces';
import test from 'node:test';
import { createHostTerminalSession } from '../application/state/sessionFactories';
import { createClosedSessionSnapshot } from './closedTabHistory';
import { findReusableHostSession } from './hostOpenSession';
import { liveDesktopChild, parseDesktopSurface, parseSurfaceCatalog, parseSurfaceFeatures, parseWindowState, sameDesktopGroup, surfaceLabel, surfaceSession, validSurfaceTarget, windowPlacement } from './desktopSurfaces';
import type { Host } from './models';
import { withNativeDesktop } from './nativeDesktop';
import { desktopCapabilities } from './protocols/desktopCapabilities';
import { sanitizeSessionRestorePayload } from './sessionRestore';
import { resolveTerminalSessionHost } from './terminalHostResolution';

const display = { id: 'display:1', kind: 'display', title: 'Screen 1', width: 1920, height: 1080 } as const;
const app = { id: 'app:a', kind: 'app', title: 'Editor' } as const;
const window1 = { id: 'window:x', kind: 'window', parentId: app.id, title: 'Editor · Files' } as const;

test('following an editor only sends a size in host pixels, independent of position', () => {
  const viewport = { width: 860, height: 610, x: 75, y: -90 };
  assert.deepEqual(windowResize(display, 144, viewport), { action: 'resize', width: 1290, height: 915 });
  viewport.x = -1620;
  assert.deepEqual(windowResize(display, 144, viewport), { action: 'resize', width: 1290, height: 915 });
  assert.equal(windowResize(display, 144, {width: 0, height: 1}), undefined);
  assert.equal(windowResize(app, 144, viewport), undefined);
});

test('window placement uses remote DPI, handles edge positions and excludes non-displays', () => {
  const state = { display: display.id, dpi: 144, width: 600, height: 400, x: 30, y: -10,
    popup: false, minimized: true, maximized: false, foreground: false };
  assert.equal(parseWindowState(state)?.minimized, true);
  assert.equal(parseWindowState({ ...state, display: 'display:01' }), undefined);
  assert.equal(parseWindowState({ ...state, minimized: 1 }), undefined);
  const box = { width: 800, height: 600, leftRatio: 0.5, topRatio: 1.2 };
  assert.deepEqual(windowPlacement(display, state.dpi / 96, box),
    { action: 'place', display: display.id, width: 1200, height: 900, x: 360, y: 180 });
  assert.equal(windowPlacement(app, 1.5, box), undefined);
  const intent = { nativeParentSessionId: 'root', nativeSurfaceId: app.id, nativeNewInstance: true };
  assert.equal(validSurfaceTarget(intent), true);
  assert.equal(validSurfaceTarget({ ...intent, nativeSurfaceId: display.id }), false);
});

test('catalog cannot introduce duplicate targets, invalid labels or cyclic parents', () => {
  assert.equal(parseSurfaceCatalog([display, { ...app, width: 0, height: 0 }, window1])?.length, 3);
  assert.deepEqual(parseSurfaceCatalog([]), []);
  for (const invalid of [
    [window1], [display, display], [{ ...window1, parentId: 'window:y' }, { ...window1, id: 'window:y', parentId: 'window:x' }],
    [{ ...display, title: '\u202e.exe' }], [{ ...display, title: ' ' }], [{ ...display, width: 100000 }],
    [{ ...app, id: '屏'.repeat(43) }], Array.from({ length: 2049 }, (_, i) => ({ ...display, id: String(i) })),
  ]) assert.equal(parseSurfaceCatalog(invalid), undefined);
  assert.equal(parseDesktopSurface({ ...display, id: 'a\nb' }), undefined);
  assert.deepEqual(parseSurfaceFeatures(['surfaces', 'host/script']), []);
  assert.ok(new TextEncoder().encode(surfaceLabel('电脑'.repeat(50), '应用'.repeat(50))).length <= 128);
});

test('sibling surface targets survive root closure without becoming vault hosts or restoring as the entire desktop', () => {
  const host = {
    id: 'pc', hostname: '192.168.1.2', protocol: 'ssh', username: 'local', password: 'placeholder',
    os: 'windows', label: 'PC', tags: [], desktopPreferences: { 'example.viewer': { fps: 90 } },
  } satisfies Host;
  const root = createHostTerminalSession('root', withNativeDesktop(host, 'example.viewer', 45970));
  const child = surfaceSession(root, app, 'first');
  const sibling = surfaceSession(child, window1, 'second');
  assert.ok(sameDesktopGroup(root, sibling));
  assert.ok(!sameDesktopGroup({ ...root, id: 'another' }, sibling));
  assert.equal(sibling.desktopView?.nativeParentSessionId, child.id);
  assert.equal(sibling.desktopView?.nativeSurfaceId, window1.id);
  assert.equal(sibling.sunshineConfig?.rememberWindow, false);
  assert.equal(child.sunshineConfig?.resolution, 'remote');
  assert.equal(sibling.sunshineConfig?.resolution, 'remote');
  assert.equal(surfaceSession(root, display, 'monitor').sunshineConfig?.resolution, root.sunshineConfig?.resolution);
  const resolved = resolveTerminalSessionHost({
    session: { ...child, sunshineConfig: { fps: 30 } }, hosts: [host], groupConfigs: [], proxyProfiles: [], localOs: 'windows',
  });
  assert.equal(resolved.sunshineConfig?.fps, 30);
  assert.equal(resolved.password, undefined);
  assert.equal(host.desktopPreferences['example.viewer'].fps, 90);
  assert.equal(createClosedSessionSnapshot(child), null);
  assert.equal(findReusableHostSession([{ ...child, status: 'connected' }], host.id), undefined);
  const endpoint = withNativeDesktop(host, 'example.viewer', 45970);
  const screen = surfaceSession(child, display, 'screen');
  assert.equal(liveDesktopChild(endpoint, [child, screen])?.id, screen.id);
  assert.equal(liveDesktopChild(endpoint, [{ ...child, status: 'connected' }, screen])?.id, child.id);
  assert.equal(liveDesktopChild({ ...endpoint, hostname: '192.168.1.3' }, [screen]), undefined);
  assert.equal(liveDesktopChild(withNativeDesktop(host, 'example.viewer', 45971), [screen]), undefined);
  assert.equal(liveDesktopChild(endpoint, [{ ...screen, status: 'disconnected' }]), undefined);
  assert.equal(findReusableHostSession([{ ...child, status: 'connected' }, { ...root, status: 'connecting' }], host.id)?.sessionId, root.id);
  assert.deepEqual(sanitizeSessionRestorePayload({ sessions: [child, sibling] }).sessions, []);
});

test('feature advertisements do not enable control, assistant or gamepad without matching grants', () => {
  const grant = { input: false, assistant: true, gamepad: true, sound: true };
  const runtime = { hasInventory: true, features: ['input', 'gamepad', 'clipboard', 'window'] };
  assert.equal(desktopCapabilities('native', runtime).independentViews, false);
  const caps = desktopCapabilities('native', { ...runtime, grant, childView: true });
  assert.ok(caps.independentViews && caps.sound);
  assert.ok(!caps.assistant && !caps.gamepad && !caps.clipboard && !caps.switchDisplay && !caps.windowActions);
  const paused = desktopCapabilities('native', { ...runtime, grant, paused: true });
  assert.ok(!paused.sound && !paused.independentViews);
  assert.equal(desktopCapabilities('vnc').dynamicResize, false);
  assert.equal(desktopCapabilities('vnc', { dynamicResize: true }).dynamicResize, true);
  assert.ok(desktopCapabilities('rdp').highDpi && desktopCapabilities('rdp').multiMonitor);
  assert.ok(desktopCapabilities('sunshine').usb && !desktopCapabilities('sunshine', { webInput: true }).usb);
});
