import assert from 'node:assert/strict';
import test from 'node:test';
import React from 'react';
import { act, create, type ReactTestRenderer } from 'react-test-renderer';
import { RELEASES_PAGE_URL } from '../../infrastructure/config/projectLinks';
import { netcattyBridge } from '../../infrastructure/services/netcattyBridge';
import { localStorageAdapter } from '../../infrastructure/persistence/localStorageAdapter';

test('manual update mode opens Releases without checking, downloading or installing a Windows build', async t => {
  t.mock.method(localStorageAdapter, 'readString', () => null);
  const { useUpdateCheck } = await import('./useUpdateCheck');
  const urls: string[] = [];
  const unexpected = () => assert.fail('must not use the Windows updater');
  t.mock.method(netcattyBridge, 'get', () => ({
    updateSource: 'manual', checkForUpdate: unexpected, downloadUpdate: unexpected,
    installUpdate: unexpected, getUpdateStatus: unexpected,
    openExternal: async (url: string) => { urls.push(url); },
  }));
  let controls!: ReturnType<typeof useUpdateCheck>;
  function Probe() {
    controls = useUpdateCheck({ autoUpdateEnabled: true });
    return null;
  }
  let root!: ReactTestRenderer;
  await act(async () => { root = create(React.createElement(Probe)); });
  try {
    assert.equal(await controls.checkNow(), null);
    await controls.startDownload();
    controls.installUpdate();
    assert.deepEqual(urls, []);
    await controls.openReleasePage();
    assert.deepEqual(urls, [RELEASES_PAGE_URL]);
  } finally {
    await act(async () => root.unmount());
  }
});
