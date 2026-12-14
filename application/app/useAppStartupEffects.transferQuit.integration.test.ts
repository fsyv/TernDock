/* eslint-disable @typescript-eslint/no-explicit-any -- partial renderer test props */
import test from 'node:test';
import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { createRequire } from 'node:module';
import { useAppStartupEffects } from './useAppStartupEffects.ts';
import { sftpTransferCenterStore } from '../state/sftpTransferCenterStore.ts';
import { netcattyBridge } from '../../infrastructure/services/netcattyBridge.ts';
const require = createRequire(import.meta.url);
const React = require('react');
const { act, create } = require('react-test-renderer');
const { createTauriWindow } = require('./__fixtures__/tauriWindow.cjs');

// Rust exercises request ownership and timeouts in editor_window.rs. Here the
// real renderer must only authorize closing after a timely confirmation.
for (const slowPause of [true, false]) test(`${slowPause ? 'slow pause refuses close at the production deadline' : 'control: fast pause preserves Cancel'}`, { timeout: 8000 }, async t => {
  const oldWindow = Object.getOwnPropertyDescriptor(globalThis, 'window');
  const oldAct = Object.getOwnPropertyDescriptor(globalThis, 'IS_REACT_ACT_ENVIRONMENT');
  let confirmations = 0, reports = 0, resumeCalls = 0;
  Object.defineProperty(globalThis, 'window', { configurable: true, value: { confirm() { confirmations++; return false; } } });
  Object.defineProperty(globalThis, 'IS_REACT_ACT_ENVIRONMENT', { configurable: true, value: true });
  let renderer: any, releasePause: any;
  const queryPromises: Promise<void>[] = [];
  const pause = new Promise<void>(resolve => { releasePause = resolve; });
  if (!slowPause) releasePause();
  const replies: Array<{ requestId: string; hasDirty: boolean; pending?: boolean; reason?: string }> = [];
  t.after(async () => {
    releasePause(); await Promise.allSettled(queryPromises);
    await act(async () => renderer?.unmount());
    if (oldWindow) Object.defineProperty(globalThis, 'window', oldWindow); else Reflect.deleteProperty(globalThis, 'window');
    if (oldAct) Object.defineProperty(globalThis, 'IS_REACT_ACT_ENVIRONMENT', oldAct); else Reflect.deleteProperty(globalThis, 'IS_REACT_ACT_ENVIRONMENT');
  });
  t.mock.method(sftpTransferCenterStore, 'getSnapshot', () => ({ tasks: [{ id: 'slow-upload', status: 'transferring' }] }) as any);
  t.mock.method(sftpTransferCenterStore, 'pause', () => pause);
  t.mock.method(sftpTransferCenterStore, 'resume', async () => { resumeCalls++; });
  const { api, emit } = createTauriWindow((command: string, args: any) => {
    assert.equal(command, 'editor_window_reply');
    assert.equal(args.kind, 'dirty');
    reports++;
    replies.push(args.payload);
  });
  t.mock.method(netcattyBridge, 'get', () => ({
    onCheckDirtyEditors(callback: any) {
      return api.onCheckDirtyEditors((request: any) => { queryPromises.push(callback(request)); });
    },
    reportDirtyEditorsResult: api.reportDirtyEditorsResult,
  }));
  function Probe() {
    useAppStartupEffects({ enabled: false, updateState: {}, sessions: [], hosts: [], keys: [], identities: [], knownHosts: [], proxyProfiles: [], groupConfigs: [], workspaces: [], portForwardingRules: [], t: (key: string) => key } as any);
    return null;
  }
  await act(async () => { renderer = create(React.createElement(Probe)); });
  const requestId = randomUUID();
  const now = Date.now();
  emit('netcatty:query-dirty-editors', { requestId, deadline: now + 5000 });
  assert.deepEqual(replies, [{ requestId, hasDirty: true, reason: 'transfers', pending: true }]);
  if (slowPause) {
    t.mock.method(Date, 'now', () => now + 5001);
    releasePause();
  }
  await Promise.all(queryPromises);
  assert.equal(confirmations, slowPause ? 0 : 1);
  assert.equal(reports, 2);
  assert.deepEqual(replies[1], { requestId, hasDirty: true, reason: 'transfers' });
  assert.equal(resumeCalls, 1);
});
