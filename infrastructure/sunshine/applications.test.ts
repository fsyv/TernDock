import assert from 'node:assert/strict';
import test from 'node:test';
import { JSDOM } from 'jsdom';
import type { Host } from '../../domain/models';
import { applicationKey } from '../../domain/remoteApplications';
import { appPrefs, clearApplicationCache, patchPrefs } from './applications';

test('removing a Sunshine host clears only its own application preferences', async () => {
  const dom = new JSDOM('', { url: 'https://terndock.test' });
  const original = Object.getOwnPropertyDescriptor(globalThis, 'localStorage');
  Object.defineProperty(globalThis, 'localStorage', { configurable: true, value: dom.window.localStorage });
  try {
    const key = (id: string, name: string) =>
      applicationKey({ id, hostname: 'remote' } as Host, { id: 1, name });
    const editor = key('host', 'Editor');
    const other = key('host-2', 'Editor');
    const player = key('host', 'Player');
    patchPrefs(editor, { favorite: true });
    patchPrefs(editor, { scaling: 'fit' });
    patchPrefs(other, { scaling: 'original' });
    patchPrefs(player, { toolbarPinned: true });
    assert.deepEqual(appPrefs(editor), { favorite: true, scaling: 'fit' });
    await clearApplicationCache('host');
    assert.deepEqual(appPrefs(editor), {});
    assert.deepEqual(appPrefs(player), {});
    assert.deepEqual(appPrefs(other), { scaling: 'original' });
  } finally {
    if (original) Object.defineProperty(globalThis, 'localStorage', original);
    else Reflect.deleteProperty(globalThis, 'localStorage');
    dom.window.close();
  }
});
