import test from 'node:test';
import { JSDOM } from 'jsdom';
import assert from 'node:assert/strict';

import { SYNC_CONSTANTS, SYNC_STORAGE_KEYS } from '../../../domain/sync.ts';
import { handleStorageEventImpl } from './stateAndSecurityMethods.ts';

function installStorageWindow(t: test.TestContext): Pick<typeof globalThis, 'localStorage' | 'StorageEvent'> {
  const dom = new JSDOM('', { url: 'https://example.test/' });
  const previous = Object.getOwnPropertyDescriptor(globalThis, 'window');
  Object.defineProperty(globalThis, 'window', { configurable: true, value: dom.window });
  t.after(() => {
    if (previous) Object.defineProperty(globalThis, 'window', previous);
    else Reflect.deleteProperty(globalThis, 'window');
    dom.window.close();
  });
  return dom.window;
}

test('SYNC_PREFERENCES storage event stops auto-sync when another window disables it', (t) => {
  const { localStorage, StorageEvent } = installStorageWindow(t);
  let stopCount = 0;
  let startCount = 0;

  const manager = {
    state: {
      autoSyncEnabled: true,
      autoSyncInterval: 5,
      localVersion: 1,
      localUpdatedAt: 1,
      remoteVersion: 1,
      remoteUpdatedAt: 1,
      syncStrategy: 'smartMerge',
      securityState: 'UNLOCKED',
    },
    loadFromStorage: () => null,
    safeJsonParse: (value: string | null) => (value ? JSON.parse(value) : null),
    startAutoSync: () => {
      startCount += 1;
    },
    stopAutoSync: () => {
      stopCount += 1;
    },
    notifyStateChange: () => {},
  };

  handleStorageEventImpl.call(manager, new StorageEvent('storage', {
    storageArea: localStorage,
    key: SYNC_STORAGE_KEYS.SYNC_PREFERENCES,
    newValue: JSON.stringify({
      autoSync: false,
      interval: SYNC_CONSTANTS.DEFAULT_AUTO_SYNC_INTERVAL,
      syncStrategy: 'smartMerge',
    }),
  }));

  assert.equal(manager.state.autoSyncEnabled, false);
  assert.equal(stopCount, 1);
  assert.equal(startCount, 0);
});

test('version-only SYNC_CONFIG storage event does not rewrite preferences', (t) => {
  const { localStorage, StorageEvent } = installStorageWindow(t);
  let stopCount = 0;

  const manager = {
    state: {
      autoSyncEnabled: false,
      autoSyncInterval: 5,
      localVersion: 1,
      localUpdatedAt: 1,
      remoteVersion: 1,
      remoteUpdatedAt: 1,
      syncStrategy: 'smartMerge',
      securityState: 'UNLOCKED',
    },
    loadFromStorage: (key: string) => {
      if (key === SYNC_STORAGE_KEYS.SYNC_PREFERENCES) {
        return { autoSync: false, interval: 5, syncStrategy: 'smartMerge' };
      }
      return null;
    },
    safeJsonParse: (value: string | null) => (value ? JSON.parse(value) : null),
    startAutoSync: () => {},
    stopAutoSync: () => {
      stopCount += 1;
    },
    notifyStateChange: () => {},
  };

  handleStorageEventImpl.call(manager, new StorageEvent('storage', {
    storageArea: localStorage,
    key: SYNC_STORAGE_KEYS.SYNC_CONFIG,
    newValue: JSON.stringify({
      localVersion: 2,
      localUpdatedAt: 2,
      remoteVersion: 2,
      remoteUpdatedAt: 2,
    }),
  }));

  assert.equal(manager.state.autoSyncEnabled, false);
  assert.equal(manager.state.localVersion, 2);
  assert.equal(stopCount, 0);
});

test('peer sync metadata does not cancel a provider write, but credential changes do', async (t) => {
  const { localStorage, StorageEvent } = installStorageWindow(t);
  const previous = {
    provider: 'webdav',
    status: 'connected',
    config: { endpoint: 'https://example.test/dav', username: 'alice' },
    lastSync: 100,
    lastSyncVersion: 7,
  };
  let stored = previous;
  const manager = {
    state: { providers: { webdav: previous } },
    providerWriteSeq: { webdav: 3 },
    providerDecryptSeq: { webdav: 0 },
    providerDecrypted: { webdav: true },
    adapters: new Map(),
    loadProviderConnection: () => stored,
    notifyStateChange: () => {},
  };
  const sendEvent = (next: typeof previous) => {
    const oldValue = JSON.stringify(stored);
    stored = next;
    handleStorageEventImpl.call(manager, new StorageEvent('storage', {
      storageArea: localStorage,
      key: SYNC_STORAGE_KEYS.PROVIDER_WEBDAV,
      oldValue,
      newValue: JSON.stringify(next),
    }));
  };

  sendEvent({ ...previous, lastSync: 200, lastSyncVersion: 8 });
  assert.equal(manager.providerWriteSeq.webdav, 3);
  await Promise.resolve();
  sendEvent({
    ...stored,
    config: { ...stored.config, username: 'bob' },
  });
  assert.equal(manager.providerWriteSeq.webdav, 4);
});

test('legacy combined SYNC_CONFIG storage event still applies preferences when prefs key absent', (t) => {
  const { localStorage, StorageEvent } = installStorageWindow(t);
  let stopCount = 0;

  const manager = {
    state: {
      autoSyncEnabled: true,
      autoSyncInterval: 5,
      localVersion: 1,
      localUpdatedAt: 1,
      remoteVersion: 1,
      remoteUpdatedAt: 1,
      syncStrategy: 'smartMerge',
      securityState: 'UNLOCKED',
    },
    loadFromStorage: () => null,
    safeJsonParse: (value: string | null) => (value ? JSON.parse(value) : null),
    startAutoSync: () => {},
    stopAutoSync: () => {
      stopCount += 1;
    },
    notifyStateChange: () => {},
  };

  handleStorageEventImpl.call(manager, new StorageEvent('storage', {
    storageArea: localStorage,
    key: SYNC_STORAGE_KEYS.SYNC_CONFIG,
    newValue: JSON.stringify({
      autoSync: false,
      interval: SYNC_CONSTANTS.DEFAULT_AUTO_SYNC_INTERVAL,
      localVersion: 2,
      localUpdatedAt: 2,
      remoteVersion: 2,
      remoteUpdatedAt: 2,
      syncStrategy: 'smartMerge',
    }),
  }));

  assert.equal(manager.state.autoSyncEnabled, false);
  assert.equal(manager.state.localVersion, 2);
  assert.equal(stopCount, 1);
});
