import assert from 'node:assert/strict';
import test from 'node:test';
import React, { act } from 'react';
import { createRoot } from 'react-dom/client';
import { JSDOM } from 'jsdom';
import { collectSessionIds } from '../../domain/workspace';
import { activeTabStore } from './activeTabStore';
import { useSessionState } from './useSessionState';

test('Office terminal keeps VNC live and uses only the matching SSH endpoint', async (t) => {
  const dom = new JSDOM('<div id="root"></div>', { url: 'http://localhost' });
  const globals = {
    window: dom.window,
    document: dom.window.document,
    localStorage: dom.window.localStorage,
    CustomEvent: dom.window.CustomEvent,
    Event: dom.window.Event,
    IS_REACT_ACT_ENVIRONMENT: true,
  };
  const previous = new Map<string, PropertyDescriptor | undefined>();
  for (const [key, value] of Object.entries(globals)) {
    previous.set(key, Object.getOwnPropertyDescriptor(globalThis, key));
    Object.defineProperty(globalThis, key, { configurable: true, value });
  }
  const root = createRoot(document.getElementById('root')!);
  t.after(async () => {
    await act(async () => root.unmount());
    activeTabStore.setActiveTabId('vault');
    dom.window.close();
    for (const [key, descriptor] of previous) {
      if (descriptor) Object.defineProperty(globalThis, key, descriptor);
      else Reflect.deleteProperty(globalThis, key);
    }
  });
  let state: ReturnType<typeof useSessionState>;
  function Probe() {
    state = useSessionState({ persistSessionRestore: false });
    return null;
  }
  await act(async () => root.render(React.createElement(React.StrictMode, null, React.createElement(Probe))));

  const host = { id: 'desk', label: 'Desk', os: 'macos', hostname: 'desk.test', username: 'work',
    protocol: 'ssh', port: 2222, tags: [], vncConfig: { enabled: true, defaultConnect: true, port: 5901 } } as const;
  const account = { ...host, tags: [] };
  let id = '';
  await act(async () => { id = state.connectToHost(account); });
  assert.equal(state!.sessions[0].protocol, 'vnc');
  assert.equal(state!.sessions[0].port, 5901);
  await act(async () => state.splitSession(id, 'horizontal', { officeHost: { ...account, hostname: 'wrong.test' } }));
  assert.equal(state!.sessions.length, 1);
  await act(async () => state.splitSession(id, 'horizontal', { officeHost: account }));
  const terminal = state!.sessions.find(s => s.protocol === 'ssh')!;
  assert.equal(terminal.port, 2222);
  assert.equal(terminal.username, 'work');
  assert.equal(terminal.vncConfig, undefined);
  assert.equal(state!.sessions[0].id, id);
  assert.equal(state!.workspaces.length, 1);
  assert.deepEqual(collectSessionIds(state!.workspaces[0].root), [id, terminal.id]);
  await act(async () => state.splitSession(id, 'horizontal', { officeHost: account }));
  assert.equal(state!.sessions.length, 2);
  assert.equal(state!.workspaces[0].focusedSessionId, terminal.id);
  const desktop = { ...account, id: 'screen', port: 5901, protocol: 'vnc' as const };
  await act(async () => { id = state.connectToHost(desktop); });
  await act(async () => state.splitSession(id, 'horizontal', { officeHost: { ...account, ephemeral: true } }));
  assert.equal(state!.sessions.length, 3);
  await act(async () => state.splitSession(id, 'horizontal', { officeHost: account }));
  const ws = state!.workspaces.find(w => collectSessionIds(w.root).includes(id))!;
  assert.equal(state!.sessions.length, 4);
  assert.equal(state!.sessions.find(s => s.id === ws.focusedSessionId)?.hostId, account.id);
});
