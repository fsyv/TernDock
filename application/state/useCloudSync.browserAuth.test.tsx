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

test('closing GitHub login cancels only that attempt, even when an older poll settles after retry', async t => {
  const env = installDomEnvironment();
  const original = Object.getOwnPropertyDescriptor(globalThis, 'localStorage');
  Object.defineProperty(globalThis, 'localStorage', { configurable: true, value: env.window.localStorage });
  const { getCloudSyncManager } = await import('../../infrastructure/services/CloudSyncManager');
  const { useCloudSync } = await import('./useCloudSync');
  const manager = getCloudSyncManager();
  const renderer = await createDomRenderer(env.document);
  t.after(async () => {
    await renderer.unmount();
    manager.destroy();
    if (original) Object.defineProperty(globalThis, 'localStorage', original);
    else Reflect.deleteProperty(globalThis, 'localStorage');
    env.cleanup();
  });
  let current!: ReturnType<typeof useCloudSync>;
  const Probe = () => { current = useCloudSync(); return null; };
  let attempt = 0;
  const pending = new Map<number, () => void>();
  const stopped: number[] = [];
  t.mock.method(manager, 'startProviderAuth', async () => ({
    type: 'device_code', data: { authAttemptId: ++attempt },
  }));
  t.mock.method(manager, 'completeGitHubAuth', async (...args: unknown[]) => {
    const id = args[5] as number;
    const signal = args[4] as AbortSignal;
    await new Promise<void>(resolve => pending.set(id, resolve));
    assert.ok(signal.aborted);
  });
  t.mock.method(manager, 'cancelProviderAuthAttempt', (provider: string, id: number) => {
    assert.equal(provider, 'github');
    stopped.push(id);
  });
  await renderer.render(<Probe />);
  const early = new AbortController();
  const waiting = current.connectGitHub(early.signal);
  early.abort();
  await assert.rejects(waiting, { name: 'AbortError' });
  const first = new AbortController();
  const start = async (controller: AbortController) => {
    const { authAttemptId } = await current.connectGitHub(controller.signal);
    return { job: current.completeGitHubAuth('', 0, 0, undefined, controller.signal, authAttemptId) };
  };
  const old = await start(first);
  first.abort();
  const retry = await start(new AbortController());
  pending.get(2)!();
  await old.job;
  current.cancelOAuthConnect();
  pending.get(3)!();
  await retry.job;
  assert.deepEqual(stopped, [1, 2, 3]);
});
