import assert from 'node:assert/strict';
import test from 'node:test';
import React from 'react';
import { createDomRenderer, flushEffects, installDomEnvironment, runWithAct } from '../../components/test-support/renderReactDom';

test('a browser timeout is visible, retry starts a fresh PKCE session and cancellation is quiet', async () => {
  const env = installDomEnvironment();
  const original = Object.getOwnPropertyDescriptor(globalThis, 'localStorage');
  Object.defineProperty(globalThis, 'localStorage', { configurable: true, value: env.window.localStorage });
  const sessions: string[] = [];
  let rejectCallback!: (error: Error) => void;
  Object.defineProperty(env.window, 'netcatty', { configurable: true, value: {
    prepareOAuthCallback: async () => ({
      sessionId: String(sessions.length + 1),
      redirectUri: 'http://127.0.0.1:45678/oauth/callback',
    }),
    awaitOAuthCallback: (_state: string, id: string) => new Promise((_resolve, reject) => {
      sessions.push(id);
      rejectCallback = reject;
    }),
    openExternal: async () => {},
    cancelOAuthCallback: async () => rejectCallback(new Error('OAuth flow cancelled')),
  } });
  const { getCloudSyncManager } = await import('../../infrastructure/services/CloudSyncManager');
  const { useCloudSync } = await import('./useCloudSync');
  const manager = getCloudSyncManager();
  let current!: ReturnType<typeof useCloudSync>;
  const Probe = () => { current = useCloudSync(); return null; };
  const renderer = await createDomRenderer(env.document);
  try {
    await renderer.render(<Probe />);
    await runWithAct(async () => { await current.connectGoogle(); });
    assert.equal(current.pendingBrowserAuthProvider, 'google');
    await runWithAct(async () => { rejectCallback(new Error('OAuth timeout - user did not complete authorization in time')); });
    await flushEffects();
    assert.equal(current.pendingBrowserAuthProvider, null);
    assert.match(current.providers.google.error ?? '', /^OAuth timeout/);
    assert.equal(manager.getAdapter('google'), undefined);
    await runWithAct(async () => { await current.connectGoogle(); });
    assert.deepEqual(sessions, ['1', '2']);
    assert.equal(current.providers.google.error, undefined);
    await runWithAct(async () => { current.cancelOAuthConnect(); });
    await flushEffects();
    assert.equal(current.pendingBrowserAuthProvider, null);
    assert.equal(current.providers.google.status, 'disconnected');
    assert.equal(current.providers.google.error, undefined);
  } finally {
    await renderer.unmount();
    manager.destroy();
    if (original) Object.defineProperty(globalThis, 'localStorage', original);
    else Reflect.deleteProperty(globalThis, 'localStorage');
    env.cleanup();
  }
});
