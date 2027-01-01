import assert from 'node:assert/strict';
import test from 'node:test';
import React from 'react';
import { act, create, type ReactTestRenderer } from 'react-test-renderer';
import { RELEASES_PAGE_URL } from '../../infrastructure/config/projectLinks';
import { netcattyBridge } from '../../infrastructure/services/netcattyBridge';
import { localStorageAdapter } from '../../infrastructure/persistence/localStorageAdapter';

test('manual macOS checks only query Releases on demand and never invoke a Windows updater', async t => {
  const environment = globalThis as typeof globalThis & { IS_REACT_ACT_ENVIRONMENT?: boolean };
  const previous = environment.IS_REACT_ACT_ENVIRONMENT;
  environment.IS_REACT_ACT_ENVIRONMENT = true;
  t.after(() => { environment.IS_REACT_ACT_ENVIRONMENT = previous; });
  t.mock.method(localStorageAdapter, 'readString', () => null);
  const { useUpdateCheck } = await import('./useUpdateCheck');
  const urls: string[] = [];
  const unexpected = () => assert.fail('must not use the Windows updater');
  let arch = 'aarch64';
  t.mock.method(netcattyBridge, 'get', () => ({
    getAppInfo: async () => ({ version: '1.2.3.11', platform: 'darwin', arch }),
    updateSource: 'manual', checkForUpdate: unexpected, downloadUpdate: unexpected,
    installUpdate: unexpected, getUpdateStatus: unexpected,
    openExternal: async (url: string) => { urls.push(url); },
  }));
  let version = '1.2.3.12';
  let asset = 'arm64.dmg';
  let status = 200;
  const request = t.mock.method(globalThis, 'fetch', async (url: string, options: RequestInit) => {
    assert.equal(url, 'https://api.github.com/repos/fsyv/TernDock/releases/latest');
    assert.ok(options.signal);
    return Response.json({
      tag_name: 'v' + version,
      assets: [{ name: 'TernDock_' + version + '_' + asset }],
    }, { status });
  });
  let controls!: ReturnType<typeof useUpdateCheck>;
  function Probe({ enabled }: { enabled: boolean }) {
    controls = useUpdateCheck({ autoUpdateEnabled: true, enabled });
    return null;
  }
  let root!: ReactTestRenderer;
  await act(async () => { root = create(React.createElement(Probe, { enabled: false })); });
  t.after(async () => { await act(async () => root.unmount()); });
  assert.equal(await controls.checkNow(), null);
  await act(async () => root.update(React.createElement(Probe, { enabled: true })));
  assert.equal(request.mock.callCount(), 0);
  const check = async () => {
    await act(async () => { await controls.checkNow(); });
    return controls.updateState.manualCheckStatus;
  };
  await act(async () => {
    const first = controls.checkNow();
    assert.equal(await controls.checkNow(), null);
    assert.equal((await first)?.latestRelease?.version, version);
  });
  assert.equal(request.mock.callCount(), 1);
  assert.equal(controls.updateState.manualCheckStatus, 'available');
  await controls.startDownload();
  controls.installUpdate();
  assert.deepEqual(urls, [RELEASES_PAGE_URL + '/tag/v1.2.3.12']);
  status = 403;
  assert.equal(await check(), 'error');
  assert.equal(controls.updateState.latestRelease, null);
  await controls.openReleasePage();
  assert.equal(urls.at(-1), RELEASES_PAGE_URL);
  assert.equal(controls.updateState.manualFailure, 'network');
  status = 429;
  assert.equal(await check(), 'error');
  assert.equal(controls.updateState.manualFailure, 'rateLimit');
  status = 200;
  asset = 'x64-setup.exe';
  assert.equal(await check(), 'error');
  asset = 'x64.dmg';
  assert.equal(await check(), 'error');
  assert.equal(controls.updateState.manualFailure, 'noInstaller');
  arch = 'unknown';
  assert.equal(await check(), 'error');
  assert.equal(controls.updateState.manualFailure, 'build');
  arch = 'x86_64';
  assert.equal(await check(), 'available');
  assert.equal(controls.updateState.manualFailure, undefined);
  arch = 'arm64';
  asset = 'universal.dmg';
  assert.equal(await check(), 'available');
  version = '1.2.3.11';
  assert.equal(await check(), 'up-to-date');
  version = '1.2.3.9';
  assert.equal(await check(), 'up-to-date');
  version = 'bad';
  assert.equal(await check(), 'error');
  assert.equal(controls.updateState.manualFailure, 'invalidRelease');
});
