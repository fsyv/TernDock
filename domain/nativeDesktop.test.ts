import assert from 'node:assert/strict';
import test from 'node:test';
import type { Host } from './models';
import { getVaultHostRowSubtitle } from './localShellHost';
import { desktopPluginId, desktopPort, isLanAddress, withNativeDesktop } from './nativeDesktop';
import { sanitizePluginConnection, stripBuiltInConnectionFieldsForPluginHost } from './pluginConnection';
import { resolveTerminalSessionHost } from './terminalHostResolution';
import { createHostTerminalSession } from '../application/state/sessionFactories';

test('native desktop addresses cannot provide URLs, argument strings or Internet endpoints', () => {
  for (const address of ['10.0.0.1', '172.16.1.9', '172.31.254.8', ' 192.168.1.23 ', '127.0.0.1']) {
    assert.ok(isLanAddress(address), address);
  }
  for (const address of ['9.9.9.9', '172.32.0.1', '172.15.255.255', ' 169.254.12.34 ', '0.0.0.0', 'http://10.1.2.3', '10.00.2.3',
    '192.168.0.256', '10.1.1.1 --option', '10.2.3.4:23', 'example.invalid', '::1']) {
    assert.equal(isLanAddress(address), false, address);
  }
});

test('opening a companion desktop leaves credentials and the original protocol on the original host', () => {
  const rdp = { hostname: '192.168.1.2', protocol: 'rdp', port: 3389, password: 'test-only', rdpConfig: { enabled: true } } as Host;
  const native = withNativeDesktop(rdp, 'example.viewer', 12345);
  assert.equal(native.password, undefined);
  assert.equal(native.username, '');
  assert.equal(native.rdpConfig, undefined);
  const saved = stripBuiltInConnectionFieldsForPluginHost(native);
  assert.equal(desktopPluginId(saved), 'example.viewer');
  assert.equal(desktopPort(saved), 12345);
  assert.equal(saved.hostname, rdp.hostname);
  assert.equal(getVaultHostRowSubtitle({ ...saved, username: 'root' }), '192.168.1.2:12345');
  assert.equal(saved.password, undefined);
  assert.equal(saved.rdpConfig, undefined);
  assert.deepEqual(sanitizePluginConnection(saved.pluginConnection, saved.protocol), {
    providerId: 'example.viewer.nativeDesktop', configuration: { port: 12345 },
  });
  assert.equal(desktopPluginId({ ...saved, protocol: 'plugin:other.viewer.nativeDesktop' }), undefined);
  assert.equal(desktopPluginId({ ...saved, protocol: 'sunshine' }), undefined);
  assert.equal(desktopPluginId(rdp), undefined);
  assert.equal(rdp.password, 'test-only');
  assert.equal(rdp.port, 3389);
});

test('rehydrating a desktop adapter cannot inherit a saved endpoint, credentials or Sunshine options', () => {
  const source = {
    id: 'pc', hostname: '192.168.1.2', protocol: 'ssh', username: 'local', password: 'test-only',
    identityId: 'vault', port: 22, os: 'windows', label: 'PC', tags: [],
    sunshineConfig: { port: 47989, enabled: true, defaultConnect: true, fps: 30 },
    desktopPreferences: { 'example.viewer': { fps: 144, bitrate: 82 } },
  } satisfies Host;
  const session = createHostTerminalSession('native', withNativeDesktop(source, 'example.viewer', 45970));
  const resolve = (hosts: Host[]) => resolveTerminalSessionHost({
    session, hosts, groupConfigs: [], proxyProfiles: [], localOs: 'windows',
  });
  for (const host of [resolve([source]), resolve([])]) {
    assert.equal(desktopPluginId(host), 'example.viewer');
    assert.equal(desktopPort(host), 45970);
    assert.equal(host.port, 45970);
    assert.equal(host.password, undefined);
    assert.equal(host.identityId, undefined);
    assert.equal(host.sunshineConfig?.defaultConnect, false);
    assert.equal(host.sunshineConfig?.fps, 144);
    assert.equal(host.sunshineConfig?.bitrate, 82);
  }
  assert.equal(source.sunshineConfig.port, 47989);
  assert.equal(source.sunshineConfig.fps, 30);
});
