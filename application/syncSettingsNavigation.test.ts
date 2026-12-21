import assert from 'node:assert/strict';
import test from 'node:test';
import { installDomEnvironment } from '../components/test-support/renderReactDom';
import { canStartCloudAuth, SYNC_CONSTANTS } from '../domain/sync';
import { listenForSyncSettings, requestSyncSettings, listenForPluginSettings, requestPluginSettings } from './syncSettingsNavigation';

test('only the missing OAuth client is unavailable, manual connections stay usable', () => {
  const config = { ...SYNC_CONSTANTS, GITHUB_CLIENT_ID: '', GOOGLE_CLIENT_ID: '', ONEDRIVE_CLIENT_ID: '' };
  for (const id of ['github', 'google', 'onedrive'] as const) {
    assert.equal(canStartCloudAuth(id, config), false);
  }
  assert.equal(canStartCloudAuth('webdav', config), true);
  assert.equal(canStartCloudAuth('s3', config), true);
  assert.equal(canStartCloudAuth('github', { ...config, GITHUB_CLIENT_ID: 'fixture-id' }), true);
  assert.equal(canStartCloudAuth('google', { ...config, GOOGLE_CLIENT_ID: 'fixture-id' }), true);
  assert.equal(canStartCloudAuth('onedrive', { ...config, ONEDRIVE_CLIENT_ID: 'fixture-id' }), true);
});

test('sync settings navigation works on first open and in an existing settings window without replay', () => {
  const dom = installDomEnvironment();
  const original = Object.getOwnPropertyDescriptor(globalThis, 'localStorage');
  const storage = dom.window.localStorage;
  Object.defineProperty(globalThis, 'localStorage', { configurable: true, value: storage });
  let hits = 0;
  try {
    let plugins = 0;
    requestPluginSettings();
    listenForPluginSettings(() => { plugins++; })();
    listenForPluginSettings(() => { plugins++; })();
    assert.equal(plugins, 1);
    requestSyncSettings();
    const key = storage.key(0)!;
    const stop = listenForSyncSettings(() => { hits++; });
    assert.equal(hits, 1);
    assert.equal(storage.getItem(key), null);
    requestSyncSettings();
    window.dispatchEvent(new dom.window.StorageEvent('storage', { key, newValue: storage.getItem(key) }));
    assert.equal(hits, 2);
    stop();
    listenForSyncSettings(() => { hits++; })();
    assert.equal(hits, 2);
    storage.setItem(key, String(Date.now() - 60_000));
    listenForSyncSettings(() => { hits++; })();
    assert.equal(hits, 2);
  } finally {
    if (original) Object.defineProperty(globalThis, 'localStorage', original);
    else Reflect.deleteProperty(globalThis, 'localStorage');
    dom.cleanup();
  }
});
