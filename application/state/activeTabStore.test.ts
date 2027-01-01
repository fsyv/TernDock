import assert from 'node:assert/strict';
import test from 'node:test';

import { activeTabStore, fromEditorTabId, isEditorTabId, toEditorTabId } from './activeTabStore';
import { terminalLayoutSuppressStore } from './terminalLayoutSuppressStore';

test('active tab store remembers the previous tab for restore-on-close', () => {
  const previousWindow = (globalThis as { window?: unknown }).window;
  (globalThis as { window?: unknown }).window ??= globalThis;

  const marker = `prev-tab-${Date.now()}`;
  const first = `${marker}-a`;
  const second = `${marker}-b`;
  const third = `${marker}-c`;
  const before = activeTabStore.getActiveTabId();

  try {
    activeTabStore.setActiveTabId(first);
    activeTabStore.setActiveTabId(second);
    assert.equal(activeTabStore.getPreviousActiveTabId(), first);

    activeTabStore.setActiveTabId(third);
    assert.equal(activeTabStore.getPreviousActiveTabId(), second);

    activeTabStore.setActiveTabId(first, { recordPrevious: false });
    assert.equal(activeTabStore.getActiveTabId(), first);
    assert.equal(activeTabStore.getPreviousActiveTabId(), second);
  } finally {
    activeTabStore.setActiveTabId(before, { recordPrevious: false });
    if (previousWindow === undefined) {
      delete (globalThis as { window?: unknown }).window;
    } else {
      (globalThis as { window?: unknown }).window = previousWindow;
    }
  }
});

test('editor tab helpers round trip ids', () => {
  assert.equal(toEditorTabId('file-1'), 'editor:file-1');
  assert.equal(fromEditorTabId('editor:file-1'), 'file-1');
});

test('editor tab helper detects editor top-tab ids', () => {
  assert.equal(isEditorTabId('editor:file-1'), true);
  assert.equal(isEditorTabId('session-1'), false);
});

test('active tab changes do not start terminal layout suppression', async () => {
  const previousWindow = (globalThis as { window?: unknown }).window;
  (globalThis as { window?: unknown }).window ??= globalThis;

  while (terminalLayoutSuppressStore.getActive()) {
    terminalLayoutSuppressStore.end();
  }
  await new Promise((resolve) => setTimeout(resolve, 0));

  let activeNotifyCount = 0;
  let suppressNotifyCount = 0;
  const unsubscribeActiveTab = activeTabStore.subscribe(() => {
    activeNotifyCount += 1;
  });
  const unsubscribeSuppress = terminalLayoutSuppressStore.subscribe(() => {
    suppressNotifyCount += 1;
  });

  try {
    activeTabStore.setActiveTabId(`no-suppress-test-${Date.now()}`);
    await new Promise((resolve) => setTimeout(resolve, 20));

    assert.equal(activeNotifyCount, 1);
    assert.equal(suppressNotifyCount, 0);
    assert.equal(terminalLayoutSuppressStore.getActive(), false);
  } finally {
    unsubscribeActiveTab();
    unsubscribeSuppress();
    if (previousWindow === undefined) {
      delete (globalThis as { window?: unknown }).window;
    } else {
      (globalThis as { window?: unknown }).window = previousWindow;
    }
    while (terminalLayoutSuppressStore.getActive()) {
      terminalLayoutSuppressStore.end();
    }
  }
});

test('a suspended WebView frame cannot strand a tab switch or flush the next switch', (t) => {
  t.mock.timers.enable({ apis: ['setTimeout'] });
  const originals = new Map(['requestAnimationFrame', 'cancelAnimationFrame']
    .map(name => [name, Object.getOwnPropertyDescriptor(globalThis, name)] as const));
  const frames: FrameRequestCallback[] = [];
  const cancelled: number[] = [];
  Object.defineProperty(globalThis, 'requestAnimationFrame', {
    configurable: true, value: (callback: FrameRequestCallback) => frames.push(callback),
  });
  Object.defineProperty(globalThis, 'cancelAnimationFrame', {
    configurable: true, value: (id: number) => cancelled.push(id),
  });
  const before = activeTabStore.getActiveTabId();
  const switchTo = (id: string) => activeTabStore.setActiveTabId(id, { recordPrevious: false });
  const snapshots: string[] = [];
  const synchronous: string[] = [];
  const unsubscribe = activeTabStore.subscribe(() => snapshots.push(activeTabStore.getActiveTabId()));
  const unsubscribeSync = activeTabStore.subscribeSync(id => synchronous.push(id));
  try {
    switchTo('remote-desktop');
    switchTo('remote-app');
    assert.deepEqual(synchronous, ['remote-desktop', 'remote-app']);
    assert.equal(frames.length, 1);
    assert.deepEqual(snapshots, []);
    t.mock.timers.tick(100);
    assert.deepEqual(snapshots, ['remote-app']);
    assert.deepEqual(cancelled, [1]);

    switchTo('vault');
    frames[0](101); // A queued callback may still run after cancellation.
    assert.deepEqual(snapshots, ['remote-app']);
    frames[1](116);
    assert.deepEqual(snapshots, ['remote-app', 'vault']);
    t.mock.timers.tick(200);
    assert.deepEqual(snapshots, ['remote-app', 'vault']);
  } finally {
    unsubscribe();
    unsubscribeSync();
    switchTo(before);
    t.mock.timers.runAll();
    for (const [name, descriptor] of originals) {
      if (descriptor) Object.defineProperty(globalThis, name, descriptor);
      else Reflect.deleteProperty(globalThis, name);
    }
  }
});
