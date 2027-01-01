import assert from 'node:assert/strict';
import test from 'node:test';
import React, { act } from 'react';
import { createRoot } from 'react-dom/client';
import { JSDOM } from 'jsdom';
import { createLocalShellHost } from '../../domain/localShellHost';
import { activeTabStore } from './activeTabStore';
import { useSessionState } from './useSessionState';
import { useSunshineLifecycle } from './useSunshineLifecycle';
import { sunshine, type SunshineEvent } from '../../infrastructure/sunshine/bridge';
import { withNativeDesktop } from '../../domain/nativeDesktop';
import { viewOnly } from '../../domain/nativeHost';
import { extraGrant } from '../../domain/nativeGrants';
import { findReusableHostSession } from '../../domain/hostOpenSession';

async function mountSessionState(t: test.TestContext, vault?: Parameters<typeof useSunshineLifecycle>[0]) {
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
  let latestState!: ReturnType<typeof useSessionState>;

  function Lifecycle({ state }: { state: ReturnType<typeof useSessionState> }) {
    useSunshineLifecycle(vault!, state);
    return null;
  }

  function Probe() {
    latestState = useSessionState({ persistSessionRestore: false });
    return vault ? React.createElement(Lifecycle, { state: latestState }) : null;
  }

  activeTabStore.setActiveTabId('vault', { recordPrevious: false });
  await act(async () => {
    root.render(React.createElement(React.StrictMode, null, React.createElement(Probe)));
  });

  t.after(async () => {
    await act(async () => root.unmount());
    // Reset activeTabStore while DOM globals are still live and flush any
    // queued notification before closing JSDOM so notifyRafId is cleared.
    activeTabStore.setActiveTabId('vault', { recordPrevious: false });
    await new Promise<void>((resolve) => {
      if (typeof requestAnimationFrame === 'function') {
        requestAnimationFrame(() => resolve());
      } else {
        dom.window.setTimeout(resolve, 0);
      }
    });
    dom.window.close();
    for (const [key, descriptor] of previous) {
      if (descriptor) Object.defineProperty(globalThis, key, descriptor);
      else Reflect.deleteProperty(globalThis, key);
    }
  });

  return () => latestState;
}

async function mountRemoteShell(t: test.TestContext) {
  const host = withNativeDesktop({
    id: 'remote', label: 'Remote', hostname: '192.168.1.10', os: 'windows', username: '', tags: [],
  }, 'terndock.remote', 45970);
  const vault = { isInitialized: true, hosts: [host] } as Parameters<typeof useSunshineLifecycle>[0];
  let emit!: (event: SunshineEvent) => void;
  const stopped: string[] = [];
  t.mock.method(sunshine, 'subscribeAll', (handler: typeof emit) => { emit = handler; return () => {}; });
  t.mock.method(sunshine, 'command', async (id: string, action: string) => {
    if (action === 'stop') stopped.push(id);
  });
  const get = await mountSessionState(t, vault);
  return { get, host, emit, stopped };
}

test('reopening an app uses the same visible catalog until explicitly closed', async t => {
  const { get, host, emit, stopped } = await mountRemoteShell(t);
  let catalog = '';
  await act(async () => { catalog = get().connectToHost(host, { catalog: true }); });
  assert.ok(get().sessions[0].nativeCatalog);
  assert.equal(findReusableHostSession(get().sessions, host.id), undefined);
  await act(async () => {
    get().openNativeSurface(catalog, { kind: 'app', id: 'app:editor', title: 'Editor' });
  });
  const app = get().sessions[1];
  assert.equal(app.nativeCatalog, undefined);
  assert.equal(app.desktopView?.nativeParentSessionId, catalog);
  await act(async () => { emit({ type: 'detached', sessionId: app.id, hostId: host.id }); });
  assert.deepEqual(stopped, []);
  assert.equal(activeTabStore.getActiveTabId(), catalog);
  assert.equal(get().sessions[1].poppedOut, true);
  assert.equal(get().getClosedTabHistoryCount(), 0);
  await act(async () => { emit({ type: 'reconnecting', sessionId: app.id, hostId: host.id }); });
  await act(async () => { emit({ type: 'ready', sessionId: app.id, hostId: host.id }); });
  assert.equal(get().sessions[1].status, 'connected');
  await act(async () => { emit({ type: 'closed', sessionId: app.id, hostId: host.id }); });
  assert.deepEqual(stopped, [app.id]);
  await act(async () => { assert.equal(get().connectToHost(host, { catalog: true }), catalog); });
  await act(async () => { get().openNativeSurface(catalog, { kind: 'app', id: 'app:editor', title: 'Editor' }); });
  const second = get().sessions[1];
  assert.notEqual(second.id, app.id);
  assert.equal(second.desktopView?.nativeParentSessionId, catalog);
  await act(async () => { get().closeSession(second.id); });
  await act(async () => { get().closeSession(catalog); });
  assert.deepEqual(stopped, [app.id, second.id, catalog]);
  assert.equal(get().sessions.length, 0);
});

test('a desktop request from the open application catalog uses the same connection', async t => {
  const { get, host, emit, stopped } = await mountRemoteShell(t);
  const open = t.mock.method(sunshine, 'openNativeSurface', async () => {});
  let catalog = '';
  await act(async () => { catalog = get().connectToHost(host, { catalog: true }); });
  const peerId = '3'.repeat(64);
  const screen = { kind: 'display' as const, id: 'display:1', title: 'Main', width: 1920, height: 1080 };
  await act(async () => {
    emit({ type: 'grant', sessionId: catalog, hostId: host.id, peerId,
      permissions: { ...viewOnly, extra: extraGrant({ applications: true }) } });
    emit({ type: 'surfaces', sessionId: catalog, hostId: host.id, surfaces: [screen] });
  });
  assert.equal(open.mock.calls.length, 0, 'browsing must not capture a desktop');
  await act(async () => { get().connectToHost(host); });
  assert.deepEqual(open.mock.calls.map(c => c.arguments), [[catalog, screen.id, { catalogPeer: peerId, newInstance: false }]]);
  assert.deepEqual(get().sessions.map(s => s.id), [catalog]);
  assert.deepEqual(stopped, []);
});

test('returning to the catalog while the app detaches keeps the picker open', async t => {
  const { get, host, emit, stopped } = await mountRemoteShell(t);
  let catalog = '';
  await act(async () => { catalog = get().connectToHost(host, { catalog: true }); });
  await act(async () => { get().openNativeSurface(catalog, { kind: 'app', id: 'app:editor', title: 'Editor' }); });
  const app = get().sessions[1];
  await act(async () => { activeTabStore.setActiveTabId(catalog); });
  await act(async () => { emit({ type: 'detached', sessionId: app.id, hostId: host.id }); });
  assert.deepEqual(stopped, []);
  assert.equal(activeTabStore.getActiveTabId(), catalog);
  assert.ok(get().sessions.find(s => s.id === catalog)?.nativeCatalog);
  assert.ok(get().sessions.find(s => s.id === app.id)?.poppedOut);
});

test('switching to the vault while an app detaches keeps the catalog without stealing focus', async t => {
  const { get, host, emit, stopped } = await mountRemoteShell(t);
  let catalog = '';
  await act(async () => { catalog = get().connectToHost(host, { catalog: true }); });
  await act(async () => { get().openNativeSurface(catalog, { kind: 'app', id: 'app:editor', title: 'Editor' }); });
  const app = get().sessions[1];
  await act(async () => { activeTabStore.setActiveTabId('vault'); });
  await act(async () => { emit({ type: 'detached', sessionId: app.id, hostId: host.id }); });
  assert.deepEqual(stopped, []);
  assert.deepEqual(get().sessions.map(s => s.id), [catalog, app.id]);
  assert.equal(get().sessions[1].poppedOut, true);
  assert.equal(activeTabStore.getActiveTabId(), 'vault');
});

test('after explicitly closing the catalog, opening the desktop alongside an app reuses the authorized session and never guesses between screens', async t => {
  const { get, host, emit, stopped } = await mountRemoteShell(t);
  const open = t.mock.method(sunshine, 'openNativeSurface', async () => {});
  let catalog = '';
  await act(async () => { catalog = get().connectToHost(host, { catalog: true }); });
  await act(async () => { get().openNativeSurface(catalog, { kind: 'app', id: 'app:editor', title: 'Editor' }); });
  const sessionId = get().sessions[1].id;
  const send = (event: Omit<SunshineEvent, 'sessionId' | 'hostId'>) => emit({ sessionId, hostId: host.id, ...event });
  const peerId = '1'.repeat(64);
  const screen = { kind: 'display' as const, id: 'display:1', title: 'Main', width: 1920, height: 1080 };
  await act(async () => { send({ type: 'detached' }); });
  await act(async () => { get().closeSession(catalog); });
  await act(async () => {
    send({ type: 'grant', peerId, permissions: { ...viewOnly, extra: extraGrant({ applications: true }) } });
    send({ type: 'surfaces', surfaces: [screen] });
    send({ type: 'ready' });
  });
  await act(async () => { get().connectToHost(host); });
  assert.deepEqual(open.mock.calls.map(c => c.arguments), [[sessionId, screen.id, { catalogPeer: peerId, newInstance: false }]]);
  assert.deepEqual(stopped, [catalog]);
  assert.equal(get().sessions.length, 1);
  await act(async () => { send({ type: 'openNativeSurface', peerId, id: screen.id, surface: screen }); });
  const desktop = get().sessions.find(s => s.desktopView?.kind === 'display')!;
  assert.equal(desktop.desktopView?.nativeParentSessionId, sessionId);
  await act(async () => { emit({ type: 'detached', sessionId: desktop.id, hostId: host.id }); });
  assert.equal(activeTabStore.getActiveTabId(), 'vault');
  await act(async () => { emit({ type: 'closed', sessionId: desktop.id, hostId: host.id }); });
  assert.deepEqual(get().sessions.map(s => [s.id, s.status, s.poppedOut]), [[sessionId, 'connected', true]]);
  await act(async () => {
    send({ type: 'surfaces', surfaces: [screen, { ...screen, id: 'display:2', title: 'Other' }] });
    get().connectToHost(host);
  });
  assert.equal(open.mock.callCount(), 1);
  await act(async () => {
    send({ type: 'pause', paused: true });
    send({ type: 'surfaces', surfaces: [screen] });
    get().connectToHost(host);
  });
  assert.equal(open.mock.callCount(), 1);
});

test('a launched game stays open and does not take over the launcher session', async t => {
  const { get, host, stopped } = await mountRemoteShell(t);
  const peerId = 'b'.repeat(64);
  const app = { id: 'app:library', kind: 'app', title: 'Library' } as const;
  const game = { id: 'window:g-' + 'a'.repeat(32), kind: 'window', parentId: app.id, title: 'Game' } as const;
  let catalog = '';
  await act(async () => { catalog = get().connectToHost(host, { catalog: true }); });
  await act(async () => { get().openNativeSurface(catalog, game, undefined, { peerId }); });
  const gameView = get().sessions[1].desktopView;
  assert.equal(gameView?.nativeExpectedPeer, peerId);
  await act(async () => { get().openNativeSurface(catalog, app, undefined, { peerId }); });
  await act(async () => { get().openNativeSurface(catalog, game, undefined, { peerId }); });
  assert.deepEqual(get().sessions.slice(1).map(s => s.desktopView?.nativeSurfaceId), [game.id, app.id]);
  assert.deepEqual(stopped, []);
});

test('closing the selected game returns to its launcher, without changing an unrelated active tab', async t => {
  const { get, host, emit } = await mountRemoteShell(t);
  let catalog = '';
  await act(async () => { catalog = get().connectToHost(host, { catalog: true }); });
  await act(async () => { get().openNativeSurface(catalog, { kind: 'app', id: 'app:library', title: 'Library' }); });
  const launcher = activeTabStore.getActiveTabId();
  for (const foreground of [true, false]) {
    const game = { id: 'window:g-' + 'a'.repeat(32), kind: 'window', parentId: 'app:library', title: 'Game' } as const;
    await act(async () => { get().openNativeSurface(launcher, game); });
    const sessionId = activeTabStore.getActiveTabId();
    assert.notEqual(sessionId, launcher);
    await act(async () => { activeTabStore.setActiveTabId(catalog); });
    if (foreground) await act(async () => { activeTabStore.setActiveTabId(sessionId); });
    await act(async () => { emit({ type: 'closed', sessionId, hostId: host.id }); });
    assert.equal(activeTabStore.getActiveTabId(), foreground ? launcher : catalog);
  }
});

test('detaching a game from a popped-out launcher returns to its own catalog without stealing a later tab choice', async t => {
  const { get, host, emit, stopped } = await mountRemoteShell(t);
  const other = { ...host, id: 'other', hostname: '192.168.1.11' };
  let first = '', catalog = '';
  await act(async () => { first = get().connectToHost(other, { catalog: true }); });
  await act(async () => { catalog = get().connectToHost(host, { catalog: true }); });
  await act(async () => { get().openNativeSurface(catalog, { kind: 'app', id: 'app:library', title: 'Library' }); });
  const launcher = activeTabStore.getActiveTabId();
  await act(async () => { emit({ type: 'detached', sessionId: launcher, hostId: host.id }); });
  assert.equal(activeTabStore.getActiveTabId(), catalog);
  for (const [index, scenario] of ['normal', 'switched', 'launcher-closed'].entries()) {
    const game = { id: 'window:g-' + String(index).repeat(32), kind: 'window', parentId: 'app:library', title: 'Game' } as const;
    await act(async () => { emit({ type: 'openNativeSurface', sessionId: launcher, hostId: host.id, id: game.id, surface: game }); });
    const child = activeTabStore.getActiveTabId();
    assert.equal(get().sessions.find(s => s.id === child)?.desktopView?.nativeParentSessionId, launcher);
    await act(async () => { emit({ type: 'detached', sessionId: child, hostId: other.id }); });
    assert.equal(activeTabStore.getActiveTabId(), child);
    if (scenario === 'switched') await act(async () => { activeTabStore.setActiveTabId(first); });
    if (scenario === 'launcher-closed') await act(async () => { get().closeSession(launcher); });
    await act(async () => { emit({ type: 'detached', sessionId: child, hostId: host.id }); });
    assert.equal(activeTabStore.getActiveTabId(), scenario === 'switched' ? first : catalog);
    assert.ok(get().sessions.find(s => s.id === child)?.poppedOut);
  }
  assert.deepEqual(stopped, [launcher]);
  assert.deepEqual(get().sessions.filter(s => !s.hiddenFromTabs).map(s => s.id), [first, catalog]);
});

test('detaching a window never activates a hidden catalog or another group', async t => {
  const { get, host, emit } = await mountRemoteShell(t);
  let catalog = '';
  await act(async () => { get().connectToHost({ ...host, id: 'other' }, { catalog: true }); });
  await act(async () => { catalog = get().connectToHost(host, { catalog: true, hidden: true }); });
  await act(async () => { get().openNativeSurface(catalog, { kind: 'app', id: 'app:library', title: 'Library' }); });
  const child = activeTabStore.getActiveTabId();
  await act(async () => { emit({ type: 'detached', sessionId: child, hostId: host.id }); });
  assert.equal(activeTabStore.getActiveTabId(), 'vault');
});

test('two same-title app windows keep independent owners when the desktop closes', async t => {
  const { get, host, emit, stopped } = await mountRemoteShell(t);
  let desktop = '';
  await act(async () => { desktop = get().connectToHost(host); });
  await act(async () => { get().updateSessionStatus(desktop, 'connected'); });
  const openWindow = async (parent: string, id: string) => {
    const surface = { id, kind: 'window' as const, parentId: 'app:editor', title: 'Untitled' };
    await act(async () => {
      emit({ type: 'openNativeSurface', sessionId: parent, hostId: host.id, id, surface });
    });
    const child = get().sessions.find(s => s.desktopView?.nativeSurfaceId === id)!;
    assert.equal(child.desktopView?.groupId, desktop);
    await act(async () => { emit({ type: 'detached', sessionId: child.id, hostId: host.id }); });
    await act(async () => { emit({ type: 'ready', sessionId: child.id, hostId: host.id }); });
    return child.id;
  };
  const first = await openWindow(desktop, 'window:1');
  const second = await openWindow(first, 'window:2');
  assert.notEqual(first, second);
  assert.deepEqual(stopped, []);
  assert.equal(get().sessions.length, 3);
  await act(async () => { get().closeSession(desktop); });
  assert.deepEqual(stopped, [desktop]);
  assert.deepEqual(get().sessions.map(s => s.poppedOut), [true, true]);
  await act(async () => { emit({ type: 'closed', sessionId: first, hostId: host.id }); });
  assert.deepEqual(get().sessions.map(s => s.id), [second]);
  assert.deepEqual(stopped, [desktop, first]);
  assert.equal(get().sessions[0].status, 'connected');
});

test('converting a standalone tab keeps the live session, tab position and focus', async (t) => {
  const getState = await mountSessionState(t);
  let first = '';
  let target = '';
  let last = '';
  await act(async () => {
    first = getState().createLocalTerminal();
    target = getState().createLocalTerminal({ shellName: 'Build shell' });
    last = getState().createLocalTerminal();
  });
  await act(async () => { getState().updateSessionStatus(target, 'connected'); });
  const before = getState().sessions;
  await act(async () => {
    getState().convertSessionToWorkspace(target);
    getState().convertSessionToWorkspace(target);
  });
  assert.equal(getState().workspaces.length, 1);
  const [workspace] = getState().workspaces;
  assert.equal(workspace.root.type, 'pane');
  assert.equal(workspace.root.sessionId, target);
  assert.equal(workspace.focusedSessionId, target);
  assert.deepEqual(getState().sessions, before.map(session =>
    session.id === target ? { ...session, workspaceId: workspace.id } : session));
  assert.deepEqual(getState().orderedTabs, [first, workspace.id, last]);
  assert.equal(activeTabStore.getActiveTabId(), workspace.id);

  // A reordered editor tab must keep its place alongside terminal tabs.
  const editor = 'editor:test';
  await act(async () => { getState().reorderTabs(editor, last, 'before', [editor]); });
  await act(async () => { getState().convertSessionToWorkspace(last); });
  const secondWorkspace = getState().workspaces[1];
  assert.deepEqual(getState().getOrderedWorkTabs([editor]), [first, workspace.id, editor, secondWorkspace.id]);
});

test('useSessionState issue #4249 scenario 1: repeated close focuses C -> B -> A -> vault', async (t) => {
  const getState = await mountSessionState(t);

  let a = '';
  let b = '';
  let c = '';
  await act(async () => { a = getState().createLocalTerminal(); });
  await act(async () => { b = getState().createLocalTerminal(); });
  await act(async () => { c = getState().createLocalTerminal(); });
  assert.equal(activeTabStore.getActiveTabId(), c);

  await act(async () => { getState().closeSession(c); });
  assert.equal(activeTabStore.getActiveTabId(), b);

  await act(async () => { getState().closeSession(b); });
  assert.equal(activeTabStore.getActiveTabId(), a);

  await act(async () => { getState().closeSession(a); });
  assert.equal(activeTabStore.getActiveTabId(), 'vault');
});

for (const rootView of ['vault', 'sftp'] as const) {
  test(`useSessionState issue #4249 scenario 2 (${rootView}): clicking ${rootView} then closing C -> B -> A stays on terminals until last tab`, async (t) => {
    const getState = await mountSessionState(t);

    let a = '';
    let b = '';
    let c = '';
    await act(async () => { a = getState().createLocalTerminal(); });
    await act(async () => { b = getState().createLocalTerminal(); });
    await act(async () => { c = getState().createLocalTerminal(); });

    // User clicks Vaults/SFTP once, then clicks back to rightmost terminal C.
    await act(async () => { getState().setActiveTabId(rootView); });
    await act(async () => { getState().setActiveTabId(c); });
    assert.equal(activeTabStore.getActiveTabId(), c);
    assert.equal(activeTabStore.getPreviousActiveTabId(), rootView);

    // Repeated Cmd/Ctrl+W closes C -> B -> A predictably before falling back.
    await act(async () => { getState().closeSession(c); });
    assert.equal(activeTabStore.getActiveTabId(), b);

    await act(async () => { getState().closeSession(b); });
    assert.equal(activeTabStore.getActiveTabId(), a);

    await act(async () => { getState().closeSession(a); });
    assert.equal(activeTabStore.getActiveTabId(), rootView);
  });
}

test('useSessionState closing a workspace tab moves to adjacent terminal tab instead of jumping to vault/sftp', async (t) => {
  const getState = await mountSessionState(t);

  let a = '';
  let c = '';
  await act(async () => { a = getState().createLocalTerminal(); });
  await act(async () => {
    getState().createWorkspaceWithHosts('WS', [createLocalShellHost({ id: 'ws-local-1' })]);
  });
  const wsId = getState().workspaces[0].id;
  await act(async () => { c = getState().createLocalTerminal(); });

  // Place workspace visually between A and C: [a, wsId, c].
  await act(async () => { getState().reorderTabs(wsId, a, 'after'); });
  assert.deepEqual(getState().orderedTabs, [a, wsId, c]);

  // Visit SFTP, return to C, then close C -> WS -> A.
  await act(async () => { getState().setActiveTabId('sftp'); });
  await act(async () => { getState().setActiveTabId(c); });

  await act(async () => { getState().closeSession(c); });
  assert.equal(activeTabStore.getActiveTabId(), wsId);

  await act(async () => { getState().closeWorkspace(wsId); });
  assert.equal(activeTabStore.getActiveTabId(), a);

  await act(async () => { getState().closeSession(a); });
  assert.equal(activeTabStore.getActiveTabId(), 'sftp');
});
