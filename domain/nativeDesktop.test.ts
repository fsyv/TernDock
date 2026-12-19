import assert from 'node:assert/strict';
import test from 'node:test';
import type { Host } from './models';
import { getVaultHostRowSubtitle } from './localShellHost';
import { desktopPluginId, desktopPort, isLanAddress, withNativeDesktop } from './nativeDesktop';
import { sanitizePluginConnection, stripBuiltInConnectionFieldsForPluginHost } from './pluginConnection';

test('native desktop addresses cannot provide URLs, argument strings or Internet endpoints', () => {
  for (const address of ['10.0.0.1', '172.16.1.9', '172.31.254.8', '192.168.1.23', '127.0.0.1', ' 169.254.1.1 ']) {
    assert.ok(isLanAddress(address), address);
  }
  for (const address of ['9.9.9.9', '172.32.0.1', '0.0.0.0', 'http://10.1.2.3', '10.00.2.3',
    '192.168.0.256', '10.1.1.1 --option', '10.2.3.4:23', 'example.invalid', '::1']) {
    assert.equal(isLanAddress(address), false, address);
  }
});

test('opening a companion desktop leaves credentials and the original protocol on the original host', () => {
  const rdp = { hostname: '192.168.1.2', protocol: 'rdp', port: 3389, password: 'test-only', rdpConfig: { enabled: true } } as Host;
  const native = withNativeDesktop(rdp, 'example.viewer', 12345);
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
