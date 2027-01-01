import assert from 'node:assert/strict';
import test from 'node:test';
import type { Host } from './models';
import { applyGroupDefaults } from './groupConfig';
import { preserveConcurrentHostLineTimestampUpdate, sanitizeHost } from './host';
import { applyHostDefaultConnectProtocol, buildHostForProtocolOverride, getHostEnabledProtocols, resolveHostDefaultConnectProtocol, shouldPromptHostProtocolOnConnect } from './remoteDesktop';
import { NATIVE_MAX_PIXELS, normalizeStreamPreferences, normalizeSunshineConfig, getSunshinePort, sunshineConnection } from './sunshine';
import { canServeAsSshJumpHost, resolveEffectiveTerminalProtocol } from './terminalProtocol';
import { importVaultHostsFromText } from './vaultImport';
import { exportHostsToCsvWithStats } from './vaultImport/csvExport';

const desktop: Host = {
  id: 'home', label: 'Home', hostname: 'home.local', username: '', protocol: 'sunshine',
  tags: [], os: 'windows', port: 48989,
};
const work: Host = {
  id: 'work', label: 'Work', hostname: 'work.local', username: 'dev', protocol: 'ssh',
  port: 2222, tags: [], os: 'linux', sunshineConfig: { enabled: true, port: 45989, fps: 144 },
};

test('adapter limits apply to saved settings without lowering the Sunshine ceiling', () => {
  const legacy = { width: 8192, height: 8192, fps: 480, followRefresh: true };
  const remote = normalizeStreamPreferences(legacy, true);
  assert.equal(remote.width, remote.height);
  assert.equal(remote.width % 2, 0);
  assert.ok(remote.width * remote.height <= NATIVE_MAX_PIXELS);
  assert.ok((remote.width + 2) ** 2 > NATIVE_MAX_PIXELS);
  assert.equal(remote.fps, 240);
  assert.equal(remote.followRefresh, true);
  assert.equal(normalizeStreamPreferences(legacy).fps, 480);
  assert.equal(normalizeStreamPreferences(legacy).width, 8192);
  assert.equal(normalizeStreamPreferences({ width: 7680, height: 4320 }, true).width, 7680);
});

test('a native lock controls latency without silently changing forwarded system keys', () => {
  const old = normalizeStreamPreferences({ gameMode: true }, true);
  assert.ok(old.lockMouse && old.remoteKeys);
  const unlocked = normalizeStreamPreferences({ ...old, lockMouse: false }, true);
  assert.ok(!unlocked.gameMode && !unlocked.lockMouse && unlocked.remoteKeys);
  const locked = normalizeStreamPreferences({ lockMouse: true }, true);
  assert.ok(locked.gameMode && locked.lockMouse && !locked.remoteKeys);
  assert.equal(normalizeStreamPreferences({ gameMode: true, lockMouse: false }).gameMode, true);
});

test('Sunshine sanitizes only documented preferences, preserving independent desktop and SSH ports', () => {
  const clean = sanitizeHost(desktop);
  assert.deepEqual(getHostEnabledProtocols(clean), ['sunshine']);
  assert.equal(clean.sunshineConfig?.port, 48989);
  assert.equal(getSunshinePort(work), 45989);
  assert.equal(normalizeSunshineConfig({ width: 1919, height: 199, fps: 481, port: -1 }).port, 47989);
  const unsafe = { width: 1919, height: 199, fps: 481, pin: '1234', certificate: 'secret', gameMode: true };
  const saved = normalizeSunshineConfig(unsafe);
  assert.equal(saved.width, 1920);
  assert.equal(saved.height, 1080);
  assert.equal(saved.fps, 60);
  assert.equal(saved.lockMouse, true);
  assert.equal(saved.remoteKeys, true);
  assert.ok(!('pin' in saved) && !('certificate' in saved));
  assert.equal(canServeAsSshJumpHost(clean), false);
  assert.equal(applyGroupDefaults(clean, { port: 22, username: 'admin' }).username, '');
});

test('fullscreen toolbar is auto-hidden by default and pinned independently per Sunshine host', () => {
  const office = sanitizeHost({ ...desktop, sunshineConfig: { toolbarPinned: true } });
  assert.equal(normalizeSunshineConfig(office.sunshineConfig).toolbarPinned, true);
  assert.equal(normalizeSunshineConfig(office.sunshineConfig).windowToolbarPinned, false);
  const player = sanitizeHost({ ...work, sunshineConfig: { ...work.sunshineConfig, windowToolbarPinned: true } });
  assert.equal(normalizeSunshineConfig(player.sunshineConfig).windowToolbarPinned, true);
  assert.equal(normalizeSunshineConfig(player.sunshineConfig).toolbarPinned, false);
  assert.equal(normalizeSunshineConfig(desktop.sunshineConfig).toolbarPinned, false);
});

test('view-only belongs to one host and preserves its suspended input preferences', () => {
  const watched = sanitizeHost({ ...desktop, sunshineConfig: {
    viewOnly: true, gameMode: true, clipboard: true, microphone: true,
  } });
  const prefs = normalizeSunshineConfig(sunshineConnection(watched).sunshineConfig);
  assert.equal(prefs.viewOnly, true);
  assert.equal(normalizeSunshineConfig(work.sunshineConfig).viewOnly, false);
  assert.equal(normalizeSunshineConfig().viewOnly, false);
  const resumed = normalizeSunshineConfig({ ...prefs, viewOnly: false });
  assert.ok(resumed.gameMode && resumed.lockMouse && resumed.gamepad && resumed.clipboard && resumed.microphone);
});

test('double-click and explicit protocol overrides preserve the original SSH connection', () => {
  const selected = applyHostDefaultConnectProtocol(work, 'sunshine');
  assert.equal(resolveHostDefaultConnectProtocol(selected), 'sunshine');
  assert.equal(resolveEffectiveTerminalProtocol(selected), 'sunshine');
  assert.equal(selected.port, 2222);
  assert.equal(shouldPromptHostProtocolOnConnect(selected), false);
  const choice = { ...selected, connectProtocolBehavior: 'ask' as const };
  assert.equal(shouldPromptHostProtocolOnConnect(choice), true);
  const stream = sunshineConnection(choice);
  assert.equal(shouldPromptHostProtocolOnConnect(stream), false);
  assert.equal(stream.protocol, 'sunshine');
  assert.equal(stream.port, 45989);
  assert.equal(stream.id, work.id);
  const ssh = buildHostForProtocolOverride(selected, 'ssh', 2222);
  assert.equal(resolveEffectiveTerminalProtocol(ssh.host), 'ssh');
  assert.equal(resolveHostDefaultConnectProtocol(ssh.host), 'ssh');
  assert.equal(ssh.host.port, 2222);
  assert.equal(selected.sunshineConfig?.defaultConnect, true);
});

test('host editor preserves settings changed in an active stream while editing', () => {
  const merged = preserveConcurrentHostLineTimestampUpdate({
    openedHost: work,
    latestHost: { ...work, sunshineConfig: { ...work.sunshineConfig, volume: 10 } },
    draft: { ...work, sunshineConfig: { ...work.sunshineConfig, fps: 120 } },
  });
  assert.equal(merged.sunshineConfig?.volume, 10);
  assert.equal(merged.sunshineConfig?.fps, 120);
  assert.equal(merged.port, 2222);
  assert.equal(work.sunshineConfig?.fps, 144);
});

test('CSV round trip keeps per-host preferences, no local pairing or extra data', () => {
  const home = { ...desktop, sunshineConfig: { fps: 90, pin: 'forbidden' } };
  const { csv } = exportHostsToCsvWithStats([home, work]);
  assert.doesNotMatch(csv, /forbidden/);
  const { hosts } = importVaultHostsFromText('csv', csv);
  assert.equal(hosts.length, 2);
  assert.equal(hosts[0].protocol, 'sunshine');
  assert.equal(hosts[0].username, '');
  assert.equal(hosts[0].port, 48989);
  assert.equal(hosts[0].sunshineConfig?.fps, 90);
  assert.equal(hosts[1].protocol, 'ssh');
  assert.equal(hosts[1].port, 2222);
  assert.equal(hosts[1].sunshineConfig?.fps, 144);
  assert.equal(hosts[1].sunshineConfig?.port, 45989);
  assert.notEqual(hosts[0].id, desktop.id);
});

