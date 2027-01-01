import assert from 'node:assert/strict';
import test, { type TestContext } from 'node:test';
import React from 'react';
import { act, create, type ReactTestRenderer } from 'react-test-renderer';
import type { Host } from '../../domain/models';
import { nativeLan } from '../../infrastructure/services/nativeLan';
import { extraGrant } from '../../domain/nativeGrants';
import type { PowerEvent } from '../../domain/nativePower';
import { VIRTUAL_SECONDARY_ID } from '../../domain/sunshine';
import { sunshinePoint } from '../../domain/sunshineWebInput';
import { withNativeDesktop } from '../../domain/nativeDesktop';
import { sunshine, type SunshineEvent } from '../../infrastructure/sunshine/bridge';
import { useSunshineSession } from './useSunshineSession';
import { useSunshineLifecycle } from './useSunshineLifecycle';

const host: Host = {
  id: 'office', label: 'PC', hostname: 'office.example', username: 'user', port: 22, protocol: 'ssh',
  sunshineConfig: { enabled: true, port: 51989, fps: 90 }, os: 'windows', tags: [],
};

function setup(t: TestContext) {
  const environment = globalThis as typeof globalThis & { IS_REACT_ACT_ENVIRONMENT?: boolean };
  const previous = { act: environment.IS_REACT_ACT_ENVIRONMENT, window: globalThis.window };
  environment.IS_REACT_ACT_ENVIRONMENT = true;
  globalThis.window = { setTimeout, clearTimeout } as unknown as Window & typeof globalThis;
  const status: string[] = [];
  let paired = false;
  let listener: ((event: SunshineEvent) => void) | undefined;
  const probe = t.mock.method(sunshine, 'probe', async () => ({ name: host.label, paired, displays: [] }));
  const start = t.mock.method(sunshine, 'start', async () => {});
  const command = t.mock.method(sunshine, 'command', async () => {});
  const configure = t.mock.method(sunshine, 'configure', async () => {});
  t.mock.method(sunshine, 'subscribe', (_id: string, callback: (event: SunshineEvent) => void) => {
    listener = callback;
    return () => { listener = undefined; };
  });
  let session!: ReturnType<typeof useSunshineSession>;
  let renderer: ReactTestRenderer | undefined;
  function Probe(props: Partial<Parameters<typeof useSunshineSession>[0]>) {
    session = useSunshineSession({
      host, sessionId: 'desktop', isVisible: true, onAction: () => {},
      onStatusChange: value => status.push(value), ...props,
    });
    return null;
  }
  t.after(async () => {
    await act(async () => { renderer?.unmount(); });
    globalThis.window = previous.window;
    environment.IS_REACT_ACT_ENVIRONMENT = previous.act;
    assert.equal(listener, undefined);
    assert.ok(command.mock.calls.every(call => call.arguments[1] !== 'stop'));
  });
  return {
    get current() { return session; },
    probe, start, command, configure, status,
    paired: () => { paired = true; },
    render: (props: Partial<Parameters<typeof useSunshineSession>[0]>) => act(async () => {
      const node = <React.StrictMode><Probe {...props} /></React.StrictMode>;
      if (renderer) renderer.update(node);
      else renderer = create(node);
    }),
    emit: (type: SunshineEvent['type'], data: Partial<SunshineEvent> = {}) => act(async () => {
      listener?.({ type, hostId: host.id, sessionId: 'desktop', ...data });
    }),
  };
}

test('discard obsolete input hints without clearing another notice on blur or recapture', async t => {
  const s = setup(t);
  await s.render({ resumeExisting: true });
  await act(async () => s.current.notify('Pointer locked', 'locked'));
  await act(async () => s.current.dismissInputHint('locked'));
  assert.equal(s.current.notice, '');
  await act(async () => {
    s.current.notify('Click to resume', 'released');
    s.current.dismissInputHint('locked');
  });
  assert.equal(s.current.notice, 'Click to resume');
  await act(async () => s.current.dismissInputHint('released'));
  assert.equal(s.current.notice, '');
  await act(async () => {
    s.current.notify('Connection interrupted');
    s.current.dismissInputHint('released');
    s.current.dismissInputHint('locked');
  });
  assert.equal(s.current.notice, 'Connection interrupted');
});

test('macOS Sunshine displays only a live mic grant and never persists it across reconnects', async t => {
  const s = setup(t);
  Object.defineProperty(window, 'netcatty', { value: { sunshineWebInput: true }, configurable: true });
  s.paired();
  await s.render({ host: { ...host, sunshineConfig: { ...host.sunshineConfig, microphone: true } } });
  await s.emit('ready', { desktopGeneration: 1 });
  assert.equal(s.current.config.microphone, false);
  await s.emit('microphone', { enabled: true });
  assert.equal(s.current.config.microphone, true);
  await s.emit('microphone', { enabled: false, error: 'Input changed' });
  assert.equal(s.current.notice, 'Input changed');
  assert.equal(s.current.config.microphone, false);
  await s.emit('microphone', { enabled: true });
  await s.emit('reconnecting');
  await s.emit('ready', { desktopGeneration: 2 });
  assert.equal(s.current.config.microphone, false);
  assert.equal(s.configure.mock.callCount(), 0);
});

for (const nativeTarget of [undefined, { nativeParentSessionId: 'parent', nativeSurfaceId: 'app:editor' }]) {
  test(`TD Remote ${nativeTarget ? 'child' : 'desktop'} uses the host platform of this grant only`, async t => {
    const s = setup(t);
    const desktop = withNativeDesktop({ ...host, hostname: '192.168.1.9' }, 'terndock.remote', 45970);
    await s.render({ host: desktop, nativeTarget });
    const permissions = { input: true, sound: false, assistant: false, gamepad: false };
    await s.emit('grant', { hostPlatform: 'macos', permissions });
    assert.equal(s.current.native?.hostPlatform, 'macos');
    assert.equal(s.current.macHostHint, true);
    await s.emit('reconnecting');
    assert.equal(s.current.native?.hostPlatform, undefined, 'a previous grant cannot capture input');
    assert.equal(s.current.macHostHint, true, 'login guidance stays relevant while reconnecting');
    await s.emit('grant', { permissions });
    assert.equal(s.current.native?.hostPlatform, undefined);
    assert.equal(s.current.macHostHint, false);
  });
}

test('the app browser requests only the additional application capability, without a video or a persistent change', async t => {
  const s = setup(t);
  const target = withNativeDesktop({ ...host, hostname: '192.168.1.55' }, 'terndock.remote', 45970);
  target.sunshineConfig = { audio: false, viewOnly: true, extra: extraGrant() };
  await s.render({ host: target, nativeCatalog: true });
  assert.equal(s.start.mock.callCount(), 1);
  assert.equal(s.probe.mock.callCount(), 0);
  const [, request, surface, catalog] = s.start.mock.calls[0].arguments;
  assert.equal(surface, undefined);
  assert.equal(catalog, true);
  assert.equal(request.sunshineConfig?.viewOnly, true);
  assert.deepEqual(request.sunshineConfig?.extra, extraGrant({ applications: true }));
  assert.equal(target.sunshineConfig.extra?.applications, false);
  await s.emit('grant', { peerId: 'a'.repeat(64), permissions: {
    input: false, assistant: false, sound: false, gamepad: false, extra: extraGrant({ applications: true }),
  } });
  assert.notEqual(s.status.at(-1), 'connected');
  await s.emit('surfaces', { capabilities: ['window'], surfaces: [] });
  assert.equal(s.status.at(-1), 'connected');
  assert.notEqual(s.current.phase, 'playing');
});

test('a rejected Sunshine identity waits for explicit pairing and rechecks before starting', async t => {
  const s = setup(t);
  let rejected = true;
  s.probe.mock.mockImplementation(async () => ({
    name: host.label, paired: !rejected, pairingRejected: rejected, displays: [],
  }));
  await s.render({});
  assert.equal(s.current.phase, 'failed');
  assert.equal(s.current.failureCode, 'pairing_rejected');
  assert.equal(s.start.mock.callCount(), 0);
  await act(async () => s.current.pair());
  assert.equal(s.current.phase, 'pairing');
  rejected = false;
  await act(async () => s.current.reconnect());
  assert.equal(s.current.failureCode, undefined);
  assert.equal(s.start.mock.callCount(), 1);
});

test('a saved link-local desktop fails before opening the adapter, then retries once after editing', async t => {
  const s = setup(t);
  const desktop = (hostname: string, port: number) => ({
    ...withNativeDesktop({ ...host, hostname }, 'example.viewer', port),
    sunshineConfig: { fps: 90, audio: false, viewOnly: true },
  });
  await s.render({ host: desktop('169.254.12.34', 45970) });
  assert.equal(s.current.phase, 'failed');
  assert.equal(s.current.failedAt, 'endpoint');
  assert.equal(s.start.mock.callCount(), 0);
  await s.render({ host: desktop('192.168.1.9', 45971) });
  assert.equal(s.start.mock.callCount(), 1);
  const attempt = s.start.mock.calls[0].arguments[1];
  assert.equal(attempt.hostname, '192.168.1.9');
  assert.equal(attempt.sunshineConfig?.port, 45971);
  assert.equal(attempt.sunshineConfig?.fps, 90);
  assert.equal(attempt.sunshineConfig?.viewOnly, true);
  assert.equal(attempt.sunshineConfig?.audio, false);
  await s.emit('grant', { permissions: { input: false, sound: false, assistant: false, gamepad: false } });
  await s.emit('error', { message: 'Capture unavailable' });
  assert.equal(s.current.failedAt, 'firstFrame');
  assert.ok(!s.current.native?.granted);
  assert.equal(s.current.detail, 'Capture unavailable');
});

test('a missing native grant cannot open a desktop or re-enable input on a late frame', async t => {
  const s = setup(t);
  await s.render({ host: withNativeDesktop({ ...host, hostname: '192.168.1.9' }, 'example.viewer', 45970) });
  await s.emit('grant');
  await s.emit('ready');
  assert.ok(!s.current.native?.granted);
  assert.equal(s.current.config.viewOnly, true);
  assert.equal(s.current.config.clipboard, false);
  assert.notEqual(s.status.at(-1), 'connected');
});

test('native pointer mapping follows each video header before stats and discards the previous app dimensions', async t => {
  const s = setup(t);
  const desktop = withNativeDesktop({ ...host, hostname: '192.168.1.9' }, 'terndock.remote', 45970);
  const preferred = { width: 1920, height: 1080 };
  const first = { width: 1024, height: 768 };
  const next = { width: 1600, height: 900 };
  desktop.sunshineConfig = { ...preferred, scaling: 'fit' };
  await s.render({ host: desktop });
  await s.emit('grant', { permissions: { input: true, sound: false, assistant: true, gamepad: false } });
  await s.emit('video', first);
  assert.deepEqual(s.current.videoSize, first);
  assert.equal(s.current.stats, undefined);
  await s.emit('ready');
  const pointer = () => sunshinePoint({ left: 0, top: 0, width: 800, height: 600 },
    s.current.videoSize, s.current.config.scaling, 2, 400, 60);
  assert.deepEqual(pointer(), { type: 'move', x: 500, y: 100 });
  await s.emit('stats', first);
  assert.equal(s.current.stats?.width, first.width);
  await s.emit('video', next);
  assert.deepEqual(s.current.videoSize, next);
  assert.equal(pointer(), undefined); // The same point now falls in the top letterbox.
  assert.equal(s.current.stats, undefined);
  await s.emit('stats', first);
  await s.emit('video', { width: 1280 });
  await s.emit('video', { width: 8192, height: 8192 });
  assert.equal(s.current.stats, undefined);
  assert.deepEqual(s.current.videoSize, next);
  assert.equal(s.current.config.width, preferred.width);
  assert.equal(s.current.config.height, preferred.height);
  await s.emit('stats', next);
  assert.equal(s.current.stats?.width, next.width);
  await s.emit('pause', { paused: true, recovering: true });
  await s.emit('stats', next);
  assert.equal(s.current.stats, undefined);
  assert.deepEqual(s.current.videoSize, preferred);
  await s.emit('video', first);
  await s.emit('pause', { paused: false });
  assert.deepEqual(s.current.videoSize, first);
  await s.emit('reconnecting');
  await s.emit('video', next);
  await s.emit('stats', first);
  assert.equal(s.current.stats, undefined);
  assert.deepEqual(s.current.videoSize, preferred);
  assert.ok(!s.current.native?.video);
});

test('Sunshine still maps input from the received frame size and resets it on reconnect', async t => {
  const s = setup(t);
  s.paired();
  await s.render({});
  await s.emit('ready');
  const preferred = { width: s.current.config.width, height: s.current.config.height };
  assert.deepEqual(s.current.videoSize, preferred);
  await s.emit('stats', { width: 1366, height: 768 });
  await s.emit('video', { width: 1024, height: 768 });
  assert.deepEqual(s.current.videoSize, { width: 1366, height: 768 });
  await s.emit('reconnecting');
  assert.deepEqual(s.current.videoSize, preferred);
});

test('app mix follows the current output without losing mute or rewriting saved volume', async t => {
  const s = setup(t);
  const desktop = withNativeDesktop({ ...host, hostname: '192.168.1.9' }, 'terndock.remote', 45970);
  desktop.sunshineConfig = { audio: true, volume: 80 };
  await s.render({ host: desktop, nativeTarget: { nativeParentSessionId: 'parent', nativeSurfaceId: 'app:test' } });
  await s.emit('grant', { permissions: { input: true, sound: true, assistant: false, gamepad: false } });
  await s.emit('video', { width: 1280, height: 720 });
  await s.emit('ready');
  const sample = { appMix: { volume: 5, viewVolume: 80 } };
  await s.emit('stats', sample);
  assert.equal(s.current.config.volume, 5);
  assert.equal(s.current.nativePreferences?.volume, 80);
  await act(async () => { s.current.configure({ volume: 30 }); });
  await s.emit('stats', sample);
  assert.equal(s.current.config.volume, 30);
  await act(async () => { s.current.configure({ volume: 0 }); });
  await s.emit('stats', { appMix: { volume: 5, viewVolume: 0 } });
  assert.equal(s.current.config.volume, 0);
  await s.emit('video', { width: 1440, height: 900 });
  await act(async () => { s.current.configure({ audio: true, volume: 30 }, 'mute'); });
  assert.deepEqual(s.configure.mock.calls.map(call => call.arguments[4]), [true, undefined, undefined]);
  await s.emit('ready');
  await s.emit('stats', { appMix: { volume: 5, viewVolume: 30 } });
  assert.equal(s.current.config.volume, 5);
  assert.equal(s.current.nativePreferences?.volume, 30);
});

test('a granted native decoder crop replaces the preview dimensions while stale telemetry stays hidden', async t => {
  const s = setup(t);
  const desktop = withNativeDesktop({ ...host, hostname: '192.168.1.9' }, 'terndock.remote', 45970);
  const preferred = { width: 1920, height: 1080 };
  const header = { width: 1280, height: 736 };
  const crop = { width: 1280, height: 720 };
  desktop.sunshineConfig = preferred;
  await s.render({ host: desktop });
  await s.emit('video', header);
  await s.emit('ready', crop);
  assert.deepEqual(s.current.videoSize, preferred);
  await s.emit('grant', { permissions: { input: true, sound: false, assistant: true, gamepad: false } });
  await s.emit('ready', crop);
  assert.deepEqual(s.current.videoSize, preferred);
  await s.emit('video', header);
  await s.emit('stats', header);
  assert.deepEqual(s.current.videoSize, header);
  await s.emit('ready', crop);
  assert.deepEqual(s.current.videoSize, crop);
  assert.equal(s.current.stats, undefined);
  await s.emit('stats', header);
  assert.equal(s.current.stats, undefined);
  await s.emit('ready', { width: 800 });
  await s.emit('stats', crop);
  assert.deepEqual(s.current.videoSize, crop);
  assert.equal(s.current.stats?.height, crop.height);
  await s.emit('video', header);
  await s.emit('ready');
  assert.deepEqual(s.current.videoSize, header);
});

test('Mac TD holds input and old statistics through host pause until a new frame is ready', async t => {
  const s = setup(t);
  const desktop = withNativeDesktop({ ...host, hostname: '192.168.1.9' }, 'terndock.remote', 45970);
  Object.assign(window, { netcatty: { sunshineWebInput: true } });
  await s.render({ host: desktop });
  await s.emit('grant', { permissions: { input: true, sound: true, assistant: false, gamepad: false } });
  await s.emit('video', { width: 1280, height: 720 });
  await s.emit('ready', { desktopGeneration: 1 });
  await s.emit('stats', { fps: 60 });
  assert.equal(s.current.playing, true);
  assert.equal(s.current.stats?.fps, 60);
  await s.emit('pause', { paused: true });
  await s.emit('ready', { desktopGeneration: 1 });
  await s.emit('stats', { fps: 50 });
  await s.emit('pause', { paused: false });
  await s.emit('ready', { desktopGeneration: 1 });
  await s.emit('stats', { fps: 49 });
  assert.equal(s.current.playing, false);
  assert.equal(s.current.stats, undefined);
  assert.equal(s.current.native?.video, true);
  assert.equal(s.current.reconfiguring, true);
  await s.emit('ready', { desktopGeneration: 2 });
  assert.equal(s.current.playing, true);
  await s.emit('pause', { paused: true, recovering: true });
  await s.emit('pause', { paused: false });
  await s.emit('ready', { desktopGeneration: 2 });
  assert.equal(s.current.playing, false, 'a recovered transport needs a new format first');
  await s.emit('video', { width: 1920, height: 1080 });
  await s.emit('ready', { desktopGeneration: 3 });
  assert.equal(s.current.playing, true);
  assert.equal(s.start.mock.callCount(), 1);
});

test('a reattached Mac app can receive its replacement format before sharing resumes', async t => {
  const s = setup(t);
  const desktop = withNativeDesktop({ ...host, hostname: '192.168.1.9' }, 'terndock.remote', 45970);
  Object.assign(window, { netcatty: { sunshineWebInput: true } });
  const nativeTarget = { nativeParentSessionId: 'parent', nativeSurfaceId: 'app:editor' };
  await s.render({ host: desktop, nativeTarget, resumeExisting: true });
  await s.emit('grant', { permissions: { input: true, sound: false, assistant: true, gamepad: false } });
  await s.emit('pause', { paused: true, recovering: true });
  await s.emit('video', { width: 1536, height: 960 });
  await s.emit('ready', { desktopGeneration: 1 });
  assert.equal(s.current.playing, false);
  await s.emit('pause', { paused: false });
  assert.equal(s.current.playing, false);
  await s.emit('ready', { desktopGeneration: 2 });
  assert.equal(s.current.playing, true);
  assert.deepEqual(s.current.videoSize, { width: 1536, height: 960 });
  assert.equal(s.start.mock.callCount(), 1);
});

test('the native macOS session reflects hardware AV1 support without changing stored preferences', async t => {
  const s = setup(t);
  const desktop = withNativeDesktop({ ...host, hostname: '192.168.1.9' }, 'terndock.remote', 45970);
  const bridge = { sunshineWebInput: true, nativeAv1: true };
  Object.assign(window, { netcatty: bridge });
  desktop.sunshineConfig = { hardware: true, codec: 'av1' };
  await s.render({ host: desktop });
  assert.equal(s.current.config.codec, 'av1');
  bridge.nativeAv1 = false;
  await s.render({ host: desktop });
  assert.equal(s.current.config.codec, 'auto');
  assert.equal(s.current.nativePreferences?.codec, 'av1');
  bridge.nativeAv1 = true;
  await s.render({ host: { ...desktop, sunshineConfig: { hardware: false, codec: 'av1' } } });
  assert.equal(s.current.config.codec, 'auto');
  assert.equal(s.current.nativePreferences?.codec, 'av1');
});

test('changing the saved clipboard direction can narrow a live grant but cannot reverse it', async t => {
  const s = setup(t);
  const desktop = withNativeDesktop({ ...host, hostname: '192.168.1.9' }, 'example.viewer', 45970);
  const toHost = extraGrant({ clipboard: { toHost: true } });
  const toViewer = extraGrant({ clipboard: { toViewer: true } });
  desktop.sunshineConfig = { clipboard: true, extra: toHost };
  await s.render({ host: desktop });
  await s.emit('grant', { permissions: { input: true, sound: false, assistant: false, gamepad: false, extra: toHost } });
  await s.emit('ready');
  assert.equal(s.current.config.clipboard, true);
  await act(async () => { s.current.configure({ extra: toViewer }); });
  assert.equal(s.current.config.clipboard, false);
  assert.equal(s.current.nativePreferences?.clipboard, true);
  assert.deepEqual(s.current.nativePreferences?.extra?.clipboard, toViewer.clipboard);
  assert.deepEqual(s.current.native?.permissions.extra?.clipboard, toHost.clipboard);
  await act(async () => { s.current.configure({ extra: toHost }); });
  assert.equal(s.current.config.clipboard, true);
});

test('an interrupted TD desktop keeps its player, with no stale screen catalog or input until the new first frame', async t => {
  const s = setup(t);
  const native = withNativeDesktop({ ...host, hostname: '192.168.1.9' }, 'example.viewer', 45970);
  native.sunshineConfig = { extra: extraGrant({ clipboard: { toViewer: true } }) };
  await s.render({ host: native });
  await s.emit('grant', { permissions: { input: true, sound: true, assistant: true, gamepad: true,
    extra: extraGrant({ clipboard: { toViewer: true } }) } });
  await s.emit('ready');
  assert.equal(s.current.config.clipboard, true);
  await s.emit('displays', { displays: [{ id: '1', name: 'Monitor' }], selected: '1' });
  assert.equal(s.current.displays.length, 1);
  await s.emit('pause', { paused: true, recovering: true, waitingDesktop: true });
  assert.equal(s.current.native?.waitingDesktop, true);
  assert.equal(s.current.config.viewOnly, true);
  assert.equal(s.current.config.audio, false);
  assert.equal(s.current.config.clipboard, false);
  assert.equal(s.current.displays.length, 0);
  assert.equal(s.status.at(-1), 'connecting');
  await act(async () => { s.current.reconnect(); });
  assert.equal(s.start.mock.callCount(), 1);
  await s.emit('pause', { paused: false });
  assert.equal(s.current.native?.waitingDesktop, false);
  assert.equal(s.current.config.viewOnly, false);
  assert.equal(s.current.config.clipboard, true);
  assert.deepEqual(s.current.native?.permissions.extra?.clipboard, { toHost: false, toViewer: true });
  assert.equal(s.status.at(-1), 'connected');
  await s.emit('pause', { paused: true });
  assert.equal(s.current.native?.recovering, false);
  assert.equal(s.current.config.viewOnly, true);
});

test('Sunshine starts only when visible, pairs on its own port and waits for video before reporting connected', async t => {
  const s = setup(t);
  await s.render({ isVisible: false });
  assert.equal(s.probe.mock.callCount(), 0);
  await s.render({});
  assert.equal(s.probe.mock.callCount(), 1);
  assert.deepEqual(s.probe.mock.calls[0].arguments, ['office', 'office.example', 51989]);
  assert.equal(s.current.phase, 'pairing');
  assert.equal(s.start.mock.callCount(), 0);
  s.paired();
  await act(async () => { s.current.reconnect(); });
  assert.equal(s.start.mock.callCount(), 1);
  assert.deepEqual(s.status, ['connecting']);
  await s.emit('ready');
  assert.deepEqual(s.status, ['connecting', 'connected']);
  await act(async () => { s.current.configure({ fps: 120 }); });
  assert.deepEqual(s.configure.mock.calls[0].arguments, ['desktop', 'office', { fps: 120 }, s.current.config]);
  assert.equal(s.current.config.fps, 120);
  await act(async () => { s.current.reconnect(); });
  assert.deepEqual(s.command.mock.calls[0].arguments, ['desktop', 'reconnect']);
  assert.equal(s.current.playing, false);
  await s.emit('ready');
  assert.equal(s.current.playing, true);
});

test('a lost stream hides device controls until a new frame, an ordinary status does not', async t => {
  const s = setup(t);
  s.paired();
  await s.render({ isVisible: true });
  await s.emit('ready');
  await s.emit('status');
  assert.equal(s.current.playing, true);
  await s.emit('reconnecting');
  assert.equal(s.current.playing, false);
  assert.equal(s.current.reconfiguring, true);
  await s.emit('ready');
  assert.equal(s.current.reconfiguring, false);
  assert.equal(s.current.playing, true);
  assert.equal(s.start.mock.callCount(), 1);
  assert.deepEqual(s.status, ['connecting', 'connected', 'connecting', 'connected']);
});

test('initial connection retries do not expose a settings panel without a stream', async t => {
  const s = setup(t);
  s.paired();
  await s.render({});
  await s.emit('reconnecting');
  assert.equal(s.current.reconfiguring, false);
  await s.emit('ready');
  await s.emit('reconnecting');
  await s.emit('error', { message: 'disconnected' });
  assert.equal(s.current.reconfiguring, false);
});

test('connection progress belongs to the pending stream and never covers a decoded frame', async t => {
  const s = setup(t);
  s.paired();
  await s.render({});
  await s.emit('status', { message: 'Opening desktop' });
  assert.equal(s.current.detail, 'Opening desktop');
  await s.emit('ready');
  assert.equal(s.current.notice, '');
  await s.emit('reconnecting');
  await s.emit('status', { message: 'Waiting for display' });
  await s.emit('reconnecting');
  assert.equal(s.current.detail, 'Waiting for display');
  assert.equal(s.current.notice, '');
  await s.emit('ready');
  assert.equal(s.current.detail, '');
  assert.equal(s.current.notice, '');
  await s.emit('status', { message: 'Screenshot saved' });
  assert.equal(s.current.notice, 'Screenshot saved');
  await s.emit('error', { message: 'Stream ended' });
  await s.emit('status', { message: 'Late progress' });
  await s.emit('ready');
  assert.equal(s.current.phase, 'failed');
  assert.equal(s.current.detail, 'Stream ended');
});

test('double clicking reconnect starts once and a delayed command failure cannot replace player progress', async t => {
  const s = setup(t);
  await s.render({ detached: true });
  await s.emit('ready');
  let reject!: (reason: Error) => void;
  s.command.mock.mockImplementationOnce(() => new Promise<void>((_, fail) => { reject = fail; }));
  await act(async () => { s.current.reconnect(); s.current.reconnect(); });
  assert.equal(s.command.mock.callCount(), 1);
  await s.emit('reconnecting');
  await s.emit('status', { message: 'Restoring capture' });
  await act(async () => { reject(new Error('stale command')); });
  assert.equal(s.current.detail, 'Restoring capture');
  assert.equal(s.current.phase, 'starting');
  await s.emit('ready');
  s.command.mock.mockImplementationOnce(async () => { throw new Error('offline'); });
  await act(async () => { s.current.reconnect(); });
  assert.equal(s.current.phase, 'failed');
  assert.equal(s.current.detail, 'offline');
});

test('an existing player becoming ready supersedes a late probe and a late start rejection', async t => {
  const s = setup(t);
  const peer = { name: host.label, paired: true, displays: [] };
  let finish!: (value: typeof peer) => void;
  s.probe.mock.mockImplementationOnce(() => new Promise<typeof peer>(resolve => { finish = resolve; }));
  await s.render({});
  await s.emit('ready');
  await act(async () => { finish(peer); });
  assert.equal(s.start.mock.callCount(), 0);
  assert.equal(s.current.playing, true);
  await s.emit('error');
  s.paired();
  let reject!: (reason: Error) => void;
  s.start.mock.mockImplementationOnce(() => new Promise<void>((_, fail) => { reject = fail; }));
  await act(async () => { s.current.reconnect(); s.current.reconnect(); });
  assert.equal(s.start.mock.callCount(), 1);
  await s.emit('ready');
  await act(async () => { reject(new Error('late start')); });
  assert.equal(s.current.playing, true);
});

test('the main window tracks a detached stream reconnecting without launching a second player', async t => {
  const s = setup(t);
  let emit!: (event: SunshineEvent) => void;
  t.mock.method(sunshine, 'subscribeAll', (handler: typeof emit) => { emit = handler; return () => {}; });
  const states: string[] = [];
  const runtime = {
    sessions: [{ id: 'desktop', hostId: host.id, protocol: 'sunshine', poppedOut: true }],
    updateSessionStatus: (id: string, status: string) => { assert.equal(id, 'desktop'); states.push(status); },
  } as unknown as Parameters<typeof useSunshineLifecycle>[1];
  const vault = { isInitialized: true, hosts: [host] } as Parameters<typeof useSunshineLifecycle>[0];
  function Shell() {
    useSunshineLifecycle(vault, runtime);
    return null;
  }
  let renderer!: ReactTestRenderer;
  await act(async () => { renderer = create(<Shell />); });
  try {
    await act(async () => {
      // An old player or an unrecognized event must not create another host.
      emit({ type: 'openPeer', sessionId: 'desktop', hostId: host.id, peerPort: 48989 } as unknown as SunshineEvent);
      assert.equal(vault.hosts.length, 1);
      for (const type of ['ready', 'reconnecting', 'status', 'ready', 'error'] as const) {
        emit({ type, sessionId: 'desktop', hostId: host.id });
      }
    });
    assert.deepEqual(states, ['connected', 'connecting', 'connected', 'disconnected']);
    assert.equal(s.start.mock.callCount(), 0);
    assert.equal(s.command.mock.callCount(), 0);
  } finally {
    await act(async () => { renderer.unmount(); });
  }
});

test('queued edits survive older player and host echoes without resending rejected options', async t => {
  const s = setup(t);
  s.paired();
  await s.render({});
  await s.emit('ready');
  let resolve!: () => void;
  s.configure.mock.mockImplementationOnce(() => new Promise<void>(done => { resolve = done; }));
  await act(async () => {
    s.current.configure({ fps: 120 });
    s.current.configure({ volume: 60 });
    s.current.configure({ volume: 30 });
  });
  assert.equal(s.configure.mock.callCount(), 1);
  await s.emit('config', { config: { fps: 120, volume: 100 }, save: true });
  await s.render({ host: { ...host, sunshineConfig: { ...host.sunshineConfig, fps: 120 } } });
  assert.equal(s.current.config.volume, 30);
  await act(async () => resolve());
  assert.equal(s.configure.mock.callCount(), 2);
  assert.deepEqual(s.configure.mock.calls[1].arguments[2], { volume: 30 });
  s.configure.mock.mockImplementationOnce(async () => { throw new Error('rejected'); });
  await act(async () => {
    s.current.configure({ fps: 240 });
    s.current.configure({ audio: false });
  });
  assert.equal(s.configure.mock.calls[3].arguments[3].fps, 120);
  assert.equal(s.current.config.audio, false);
  assert.equal(s.current.config.volume, 30);
  assert.match(s.current.notice, /rejected/);
});

test('a failed display can switch to a virtual secondary, saving only after verified video', async t => {
  const s = setup(t);
  s.paired();
  s.probe.mock.mockImplementation(async () => ({ name: host.label, paired: true, displays: [], vddState: 'ready' }));
  await s.render({});
  await s.emit('error', { startCode: 'DISPLAY_CONFIG_DEFERRED', message: 'resume 503' });
  assert.equal(s.current.offerVirtual, true);
  await act(async () => { s.current.retryVirtual(); s.current.retryVirtual(); });
  assert.equal(s.start.mock.callCount(), 2);
  assert.equal(s.start.mock.calls[1].arguments[1].sunshineConfig?.displayId, VIRTUAL_SECONDARY_ID);
  assert.equal(s.start.mock.calls[1].arguments[1].sunshineConfig?.fps, 90);
  assert.equal(s.configure.mock.callCount(), 0);
  await s.emit('error', { startCode: 'NO_FIRST_FRAME', message: 'stream failed (-1)' });
  assert.equal(s.current.config.displayId, '');
  assert.equal(s.current.offerVirtual, true);
  await act(async () => { s.current.reconnect(); });
  assert.equal(s.start.mock.calls[2].arguments[1].sunshineConfig?.displayId, '');
  await s.emit('error', { startCode: 'NO_ACTIVE_DISPLAY' });
  await act(async () => { s.current.retryVirtual(); });
  await s.emit('ready');
  await s.emit('ready');
  assert.equal(s.configure.mock.callCount(), 1);
  assert.deepEqual(s.configure.mock.calls[0].arguments[2], { displayId: VIRTUAL_SECONDARY_ID });
  assert.equal(s.current.config.displayId, VIRTUAL_SECONDARY_ID);
});

test('no virtual retry for pinned, missing or changed driver, ordinary failure or automatic fallback', async t => {
  const s = setup(t);
  s.paired();
  await s.render({});
  await s.emit('error', { startCode: 'NO_FIRST_FRAME' });
  assert.equal(s.current.offerVirtual, false);
  await s.emit('displays', { vddState: 'ready', captureOutputId: 'fixed' });
  assert.equal(s.current.offerVirtual, false);
  await s.emit('displays', { vddState: 'ready' });
  await s.emit('error', { message: 'not paired' });
  assert.equal(s.current.offerVirtual, false);
  await s.emit('error', { startCode: 'DISPLAY_UNAVAILABLE' });
  assert.equal(s.current.offerVirtual, true);
  await act(async () => { s.current.retryVirtual(); });
  assert.equal(s.current.phase, 'failed');
  assert.equal(s.current.offerVirtual, false);
  assert.equal(s.start.mock.callCount(), 1);
  await act(async () => { s.current.reconnect(); });
  await s.emit('displays', { vddState: 'ready', displays: [{ id: 'zako', name: 'Virtual', isVirtual: true }] });
  await s.emit('ready');
  assert.equal(s.configure.mock.callCount(), 0);
  assert.equal(s.current.config.displayId, '');
});

test('a restored disconnected Sunshine tab waits for explicit reconnection', async t => {
  const s = setup(t);
  s.paired();
  await s.render({ restoredDisconnected: true });
  assert.deepEqual(s.status, ['disconnected']);
  assert.equal(s.probe.mock.callCount(), 0);
  await act(async () => { s.current.reconnect(); });
  assert.equal(s.probe.mock.callCount(), 1);
  await s.emit('ready');
  assert.deepEqual(s.status, ['disconnected', 'connecting', 'connected']);
});

test('reattaching reuses the native player, avoids a second probe and retries a failed stream normally', async t => {
  const s = setup(t);
  await s.render({ resumeExisting: true });
  assert.equal(s.probe.mock.callCount(), 0);
  assert.equal(s.start.mock.callCount(), 1);
  await s.emit('ready');
  await s.render({ resumeExisting: true, host: { ...host, sunshineConfig: { ...host.sunshineConfig, fps: 30 } } });
  assert.equal(s.current.config.fps, 30);
  assert.equal(s.start.mock.callCount(), 1);
  assert.deepEqual(s.status, ['connected']);
  await s.emit('error');
  s.paired();
  await act(async () => { s.current.reconnect(); });
  assert.equal(s.probe.mock.callCount(), 1);
  assert.equal(s.start.mock.callCount(), 2);
  assert.equal(s.start.mock.calls[1].arguments[1].sunshineConfig?.fps, 30);
});

test('a detached player reconnects with the last confirmed settings rather than the original popup snapshot', async t => {
  const s = setup(t);
  await s.render({ detached: true });
  await s.emit('ready');
  await act(async () => { s.current.configure({ fps: 120 }); });
  await s.emit('config', { config: { fps: 120 }, save: true });
  await s.emit('config', { config: { volume: 45 }, save: false });
  assert.equal(s.start.mock.callCount(), 1);
  await s.emit('error');
  s.paired();
  await act(async () => { s.current.reconnect(); });
  const reconnected = s.start.mock.calls[1].arguments[1];
  assert.equal(reconnected.sunshineConfig?.fps, 120);
  assert.equal(reconnected.sunshineConfig?.volume, 45);
  assert.equal(reconnected.sunshineConfig?.port, 51989);
  assert.equal(host.sunshineConfig?.fps, 90);
});

test('a rejected setting in a detached window rolls back to the confirmed configuration only', async t => {
  const s = setup(t);
  await s.render({ detached: true });
  await s.emit('ready');
  await s.emit('config', { config: { fps: 120, volume: 45 } });
  s.configure.mock.mockImplementationOnce(async () => { throw new Error('setting rejected'); });
  await act(async () => { s.current.configure({ volume: 5 }); });
  assert.equal(s.current.config.volume, 45);
  assert.equal(s.current.config.fps, 120);
  assert.match(s.current.notice, /setting rejected/);
  assert.equal(s.start.mock.callCount(), 1);
  await act(async () => { s.current.configure({ audio: false }); });
  assert.equal(s.configure.mock.calls[1].arguments[3].volume, 45);
  assert.equal(s.configure.mock.calls[1].arguments[3].fps, 120);
});

test('changing the host drops prior settings and ignores delayed events and errors from the old host', async t => {
  const s = setup(t);
  await s.render({ detached: true });
  await s.emit('ready');
  await s.emit('config', { config: { fps: 120 } });
  let reject!: (reason: Error) => void;
  s.configure.mock.mockImplementationOnce(() => new Promise<void>((_, fail) => { reject = fail; }));
  await act(async () => { s.current.configure({ fps: 144 }); });
  const second: Host = { ...host, id: 'gaming', hostname: 'gaming.example', protocol: 'sunshine', port: 48989,
    sunshineConfig: { fps: 60 } };
  await s.render({ detached: true, host: second });
  await s.emit('config', { hostId: host.id, config: { fps: 80 } });
  await act(async () => { reject(new Error('old host')); });
  assert.equal(s.current.config.fps, 60);
  assert.equal(s.current.notice, '');
  assert.equal(s.start.mock.calls[1].arguments[1].id, second.id);
  assert.equal(s.start.mock.calls[1].arguments[1].sunshineConfig?.port, second.port);
  await act(async () => { s.current.configure({ volume: 50 }); });
  assert.equal(s.configure.mock.calls[1].arguments[3].fps, 60);
  assert.equal(s.configure.mock.calls[1].arguments[3].port, 48989);
});

test('rapid edits compose before rendering, and the next native request respects player rollback', async t => {
  const s = setup(t);
  await s.render({ detached: true });
  await s.emit('ready');
  s.configure.mock.restore();
  const requests: { preferences: Host['sunshineConfig']; patch: Host['sunshineConfig'] }[] = [];
  Object.assign(window, { __TAURI__: { core: { invoke: async (_cmd: string, args: { input: typeof requests[number] }) => {
    requests.push(args.input);
  } } } });
  await act(async () => {
    s.current.configure({ fps: 120 });
    s.current.configure({ volume: 35 });
  });
  assert.equal(requests[1].preferences?.fps, 120);
  assert.equal(requests[1].preferences?.volume, 35);
  assert.deepEqual(requests[1].patch, { volume: 35 });
  await s.emit('config', { config: requests[1].preferences });
  await s.emit('patch', { patch: { fps: 90 } });
  await act(async () => { s.current.configure({ audio: false }); });
  assert.equal(requests[2].preferences?.fps, 90);
  assert.equal(requests[2].preferences?.volume, 35);
  assert.equal(requests[2].preferences?.port, 51989);
});

test('a refused connection stops without sending a wake packet or entering startup retries', async t => {
  const s = setup(t);
  const wake = t.mock.method(nativeLan, 'wake', async () => {});
  const desktop = withNativeDesktop({ ...host, hostname: '192.168.1.9' }, 'example.viewer', 45970);
  await s.render({ host: { ...desktop, desktopAutoWake: true, desktopWakeMac: '02:01:02:03:04:05' } });
  await s.emit('error', { code: 'connection_refused' });
  assert.equal(wake.mock.callCount(), 0);
  assert.equal(s.current.booting, undefined);
  assert.equal(s.current.phase, 'failed');
  assert.equal(s.current.failedAt, 'connecting');
  assert.equal(s.current.failureCode, 'connection_refused');
});

test('a wake is sent once, the same-host login handoff cancels pending attempts, and denial ends retries', async t => {
  const s = setup(t);
  const wake = t.mock.method(nativeLan, 'wake', async () => {});
  const desktop = withNativeDesktop({ ...host, hostname: '192.168.1.9' }, 'example.viewer', 45970);
  await s.render({ host: { ...desktop, desktopAutoWake: true, desktopWakeMac: '02:01:02:03:04:05' } });
  await s.emit('error', { code: 'network_timeout' });
  assert.equal(wake.mock.callCount(), 1);
  assert.equal(s.current.booting, 'wake');
  const waiting = s.current.bootProgress;
  assert.equal(waiting?.state, 'waiting');
  await act(async () => { s.current.waitForLogin?.(() => false); });
  assert.equal(s.current.bootProgress, waiting);
  const open = t.mock.fn();
  await act(async () => { s.current.waitForLogin?.(open); });
  assert.equal(open.mock.callCount(), 1);
  assert.equal(s.current.booting, undefined);
  assert.equal(s.current.phase, 'idle');
  await act(async () => { s.current.afterLogin(); });
  assert.equal(s.current.booting, 'login');
  await s.emit('error', { code: 'denied' });
  assert.equal(s.current.booting, undefined);
  assert.equal(s.current.phase, 'failed');
  assert.equal(wake.mock.callCount(), 1);
});

test('cancel stops a pending wake and a late wake reply cannot start a connection', async t => {
  const s = setup(t);
  let finish!: () => void;
  const wake = t.mock.method(nativeLan, 'wake', () => new Promise<void>(resolve => { finish = resolve; }));
  const desktop = withNativeDesktop({ ...host, hostname: '192.168.1.9' }, 'example.viewer', 45970);
  await s.render({ host: { ...desktop, desktopWakeMac: '02:01:02:03:04:05' } });
  await s.emit('error', { code: 'network_timeout' });
  const click = s.current.wakeAndConnect;
  await act(async () => { click(); click(); });
  assert.equal(wake.mock.callCount(), 1);
  assert.equal(s.current.bootProgress?.state, 'waking');
  await s.emit('error', { code: 'network_timeout' });
  assert.equal(s.current.bootProgress?.state, 'waking');
  await act(async () => { s.current.cancelBoot(); finish(); });
  assert.equal(s.current.bootProgress, undefined);
  assert.equal(s.start.mock.callCount(), 1);
});

test('connect now consumes a single retry and never sends another wake or reopens a refused request', async t => {
  const s = setup(t);
  const wake = t.mock.method(nativeLan, 'wake', async () => {});
  const desktop = withNativeDesktop({ ...host, hostname: '192.168.1.9' }, 'example.viewer', 45970);
  await s.render({ host: { ...desktop, desktopAutoWake: true, desktopWakeMac: '02:01:02:03:04:05' } });
  await s.emit('error', { code: 'network_timeout' });
  const first = s.current.bootProgress;
  assert.equal(first?.state, 'waiting');
  await act(async () => { first.connectNow(); first.connectNow(); });
  const connecting = s.current.bootProgress;
  assert.equal(connecting?.state, 'connecting');
  assert.equal(s.start.mock.callCount(), 2);
  await s.emit('error', { code: 'network_unreachable' });
  const second = s.current.bootProgress;
  assert.equal(second?.state, 'waiting');
  assert.equal(second.attempt, 2);
  assert.equal(second.until, first.until);
  await act(async () => { first.connectNow(); });
  assert.equal(s.start.mock.callCount(), 2);
  await s.emit('error', { code: 'connection_refused' });
  await act(async () => { second.connectNow(); });
  assert.equal(s.current.failureCode, 'connection_refused');
  assert.equal(s.current.bootProgress, undefined);
  assert.equal(s.start.mock.callCount(), 2);
  assert.equal(wake.mock.callCount(), 1);
});

test('waiting for a host started outside TD never wakes it and stops on a real reply', async t => {
  const s = setup(t);
  const wake = t.mock.method(nativeLan, 'wake', async () => {});
  const desktop = withNativeDesktop({ ...host, hostname: '192.168.1.9' }, 'terndock.remote', 45970);
  await s.render({ host: desktop });
  await s.emit('error', { code: 'network_timeout' });
  const wait = s.current.waitForHost;
  assert.ok(wait);
  await act(async () => { wait(); wait(); });
  const first = s.current.bootProgress;
  assert.equal(first?.state, 'waiting');
  assert.equal(first.reason, 'ready');
  await act(async () => { first.connectNow(); });
  await s.emit('error', { code: 'network_unreachable' });
  const next = s.current.bootProgress;
  assert.equal(next?.state, 'waiting');
  assert.equal(next.until, first.until);
  await act(async () => { next.connectNow(); });
  await s.emit('error', { code: 'denied' });
  assert.equal(s.current.waitForHost, undefined);
  await act(async () => { wait(); next.connectNow(); });
  assert.equal(s.current.phase, 'failed');
  assert.equal(s.current.bootProgress, undefined);
  assert.equal(s.start.mock.callCount(), 3);
  assert.equal(wake.mock.callCount(), 0);
});

test('a timed out wait can be renewed and then cancelled without a late connection', async t => {
  const s = setup(t);
  const desktop = withNativeDesktop({ ...host, hostname: '192.168.1.9' }, 'terndock.remote', 45970);
  await s.render({ host: desktop });
  await s.emit('error', { code: 'network_timeout' });
  await act(async () => { s.current.waitForHost?.(); });
  const first = s.current.bootProgress;
  assert.equal(first?.state, 'waiting');
  t.mock.method(Date, 'now', () => first.until + 1);
  await act(async () => { first.connectNow(); });
  assert.equal(s.current.failureCode, 'boot_timeout');
  await act(async () => { s.current.waitForHost?.(); });
  const renewed = s.current.bootProgress;
  assert.equal(renewed?.state, 'waiting');
  assert.ok(renewed.until > first.until);
  await act(async () => { s.current.cancelBoot(); renewed.connectNow(); });
  assert.equal(s.current.phase, 'idle');
  assert.equal(s.start.mock.callCount(), 1);
});

test('a late wake timer cannot connect after the retry deadline', async t => {
  const s = setup(t);
  t.mock.method(nativeLan, 'wake', async () => {});
  const desktop = withNativeDesktop({ ...host, hostname: '192.168.1.9' }, 'example.viewer', 45970);
  await s.render({ host: { ...desktop, desktopAutoWake: true, desktopWakeMac: '02:01:02:03:04:05' } });
  await s.emit('error', { code: 'network_timeout' });
  const waiting = s.current.bootProgress;
  assert.equal(waiting?.state, 'waiting');
  t.mock.method(Date, 'now', () => waiting.until + 1);
  await act(async () => { waiting.connectNow(); });
  assert.equal(s.current.failureCode, 'boot_timeout');
  assert.equal(s.start.mock.callCount(), 1);
});

test('a restart waits for confirmation and can reconnect without a second wake', async t => {
  const s = setup(t);
  const wake = t.mock.method(nativeLan, 'wake', async () => {});
  const desktop = withNativeDesktop({ ...host, hostname: '192.168.1.9' }, 'example.viewer', 45970);
  await s.render({ host: desktop });
  const send = (state: PowerEvent['state']) => s.emit('power', {
    type: 'power', state, action: 'restart', requestId: 9, seconds: state === 'pending' ? 15 : 0,
    deadline: state === 'pending' ? Date.now() + 15000 : undefined,
  } as SunshineEvent & PowerEvent);
  const grant = { input: true, assistant: false, sound: false, gamepad: false,
    extra: extraGrant({ power: true }) };
  await s.emit('grant', { permissions: grant });
  await s.emit('ready');
  await send('pending');
  assert.equal(s.current.native?.power?.state, 'pending');
  await send('cancelled');
  await s.emit('error', { code: 'network_timeout' });
  assert.equal(s.current.phase, 'failed');
  assert.equal(s.current.booting, undefined);
  await act(async () => { s.current.reconnect(); });
  await s.emit('grant', { permissions: grant });
  await s.emit('ready');
  await send('pending');
  await send('confirming');
  await s.emit('error', { code: 'power_disconnected' });
  assert.equal(s.current.booting, 'restart');
  assert.equal(s.current.native?.permissions.input, false);
  const waiting = s.current.bootProgress;
  assert.equal(waiting?.state, 'waiting');
  await s.emit('error', { code: 'network_timeout' });
  assert.equal(s.current.bootProgress, waiting);
  await act(async () => { s.current.cancelBoot(); waiting.connectNow(); });
  assert.equal(s.current.booting, undefined);
  assert.equal(s.start.mock.callCount(), 2);
  assert.equal(wake.mock.callCount(), 0);
});

test('restart handoff cannot turn a denial, revocation, identity error or unknown close into a fresh connection', async t => {
  const s = setup(t);
  const desktop = withNativeDesktop({ ...host, hostname: '192.168.1.9' }, 'example.viewer', 45970);
  await s.render({ host: desktop });
  for (const code of ['denied', 'peerCancelled', 'unpaired', 'identity_changed', undefined]) {
    await act(async () => { s.current.reconnect(); });
    await s.emit('grant', { permissions: { input: true, assistant: false, sound: false, gamepad: false,
      extra: extraGrant({ power: true }) } });
    await s.emit('ready');
    await s.emit('power', { type: 'power', state: 'requested', action: 'restart', requestId: 1,
      seconds: 0 } as SunshineEvent & PowerEvent);
    await s.emit('error', { code, message: 'Connection closed' });
    assert.equal(s.current.phase, 'failed');
    assert.equal(s.current.failureCode, code);
    assert.equal(s.current.bootProgress, undefined);
  }
});

test('the viewer never wakes a computer back up after a user-requested shutdown', async t => {
  const s = setup(t);
  const wake = t.mock.method(nativeLan, 'wake', async () => {});
  const desktop = withNativeDesktop({ ...host, hostname: '192.168.1.9' }, 'example.viewer', 45970);
  await s.render({ host: { ...desktop, desktopAutoWake: true, desktopWakeMac: '02:01:02:03:04:05' } });
  await s.emit('grant', { permissions: { input: true, assistant: false, sound: false, gamepad: false,
    extra: extraGrant({ power: true }) } });
  await s.emit('ready');
  await s.emit('power', { type: 'power', action: 'shutdown', requestId: 7,
    state: 'requested', seconds: 0 } as SunshineEvent & PowerEvent);
  await s.emit('error', { code: 'power_disconnected' });
  assert.equal(s.current.failureCode, 'shutdown_sent');
  assert.equal(s.current.booting, undefined);
  assert.equal(wake.mock.callCount(), 0);
});
