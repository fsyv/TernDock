import assert from 'node:assert/strict';
import test, { type TestContext } from 'node:test';
import { createHostTerminalSession } from '../../application/state/sessionFactories';
import { buildAITerminalSessionInfo } from '../../domain/buildAITerminalSessionInfo';
import { desktopProtocol, withNativeDesktop } from '../../domain/nativeDesktop';
import type { StreamControlProtocol } from '../../domain/remoteDesktopActionCodec';
import { sunshineInputSteps, type SunshineDesktopInput } from '../../domain/sunshineDesktopInput';
import { handleRemoteDesktopActionRequest as handle } from '../ai/remoteDesktopMcpActions';
import { handleRemoteDesktopScreenRead, setupVaultAgentBridge } from '../ai/vaultAgentBridgeClient';
import { localStorageAdapter } from '../persistence/localStorageAdapter';
import { listRemoteDesktopAuditEntries } from '../remoteDesktop/remoteDesktopAuditLog';
import { getRemoteDesktopControllerState } from '../remoteDesktop/remoteDesktopControlRegistry';
import { clearRemoteDesktopSessionState, setRemoteDesktopAiReadBlocked } from '../remoteDesktop/remoteDesktopSnapshotRegistry';
import { netcattyBridge } from '../services/netcattyBridge';
import { sunshine, type SunshineEvent } from './bridge';
import {
  forgetSunshinePrivacy, registerSunshineDesktop, restoreSunshinePrivacy, setSunshinePrivacy,
} from './desktopController';

const id = 'sunshine-fixture';
const actions = (...list: unknown[]) => ({
  sessionId: id, actions: JSON.stringify(list), expiresAt: Date.now() + 10000, runId: 'fixture',
});

function fixture(t: TestContext, onInput?: (event: SunshineDesktopInput) => Promise<boolean | { ok: false; manualInput?: true; inputRejection?: string; error?: string }>,
  protocol: StreamControlProtocol = 'sunshine') {
  let preempt!: () => void;
  const calls: (string | SunshineDesktopInput)[] = [];
  t.mock.method(sunshine, 'desktopRequest', async (sessionId: string, op: string, event?: SunshineDesktopInput) => {
    assert.equal(sessionId, id);
    calls.push(event ?? op);
    const outcome = event && onInput ? await onInput(event) : true;
    return typeof outcome === 'boolean' ? { ok: outcome, png: 'YWJj' } : outcome;
  });
  t.mock.method(sunshine, 'subscribe', (sessionId: string, handler: (event: SunshineEvent) => void) => {
    preempt = () => handler({ type: 'desktopPreempt', sessionId, hostId: 'fixture' });
    return () => {};
  });
  const state = { width: 2560, height: 1440, viewOnly: false };
  const dispose = registerSunshineDesktop(id, 'desktop', 'test.invalid', () => state, protocol);
  t.after(() => { dispose(); clearRemoteDesktopSessionState(id); });
  return { calls, preempt, dispose, state };
}

test('a Sunshine tab on an SSH host preserves its protocol and calls only the scoped desktop IPC', async t => {
  const info = buildAITerminalSessionInfo({
    id, protocol: 'sunshine', status: 'connected', hostId: 'pc', hostLabel: 'PC', username: '', hostname: 'test.invalid',
  }, {
    id: 'pc', label: 'PC', protocol: 'ssh', port: 22, tags: [], username: '', hostname: 'test.invalid', os: 'windows',
  }, 'windows');
  assert.equal(info.protocol, 'sunshine');
  assert.equal(info.connected, true);
  const previous = globalThis.window;
  const calls: unknown[] = [];
  const invoke = async (...args: unknown[]) => { calls.push(JSON.parse(JSON.stringify(args))); return { ok: true }; };
  t.mock.method(netcattyBridge, 'get', () => ({ sunshineAvailable: true }));
  t.after(() => { globalThis.window = previous; });
  globalThis.window = { __TAURI__: { core: { invoke } } } as unknown as Window & typeof globalThis;
  const event = { type: 'move' as const, x: 40, y: 980 };
  await sunshine.desktopRequest(info.sessionId, 'snapshot');
  await sunshine.desktopRequest(info.sessionId, 'input', event);
  await sunshine.desktopRequest(info.sessionId, 'release');
  assert.deepEqual(calls, [
    ['sunshine', { action: 'desktopRequest', input: { sessionId: id, op: 'snapshot' } }],
    ['sunshine', { action: 'desktopRequest', input: { sessionId: id, op: 'input', event } }],
    ['sunshine', { action: 'desktopRequest', input: { sessionId: id, op: 'release' } }],
  ]);
});

test('privacy follows the session through detach and reattach even if saving the lock fails', t => {
  const store = new Map<string, boolean>();
  let full = false;
  t.mock.method(localStorageAdapter, 'readBoolean', (key: string) => store.get(key) ?? null);
  t.mock.method(localStorageAdapter, 'writeBoolean', (key: string, value: boolean) => {
    if (!full) store.set(key, value);
    return !full;
  });
  t.mock.method(localStorageAdapter, 'remove', (key: string) => store.delete(key));
  t.after(() => { clearRemoteDesktopSessionState(id); });
  assert.equal(restoreSunshinePrivacy(id, false), false);
  setSunshinePrivacy(id, false);
  clearRemoteDesktopSessionState(id);
  assert.equal(restoreSunshinePrivacy(id, true), false);
  full = true;
  setSunshinePrivacy(id, true);
  clearRemoteDesktopSessionState(id);
  assert.equal(restoreSunshinePrivacy(id, true), true);
  full = false;
  setSunshinePrivacy(id, true);
  clearRemoteDesktopSessionState(id);
  assert.equal(restoreSunshinePrivacy(id, true), true);
  assert.equal(restoreSunshinePrivacy('other', false), false);
  forgetSunshinePrivacy(id);
  assert.equal(store.size, 0);
});

test('Sunshine virtual keys, modifiers and extended navigation agree with the player', () => {
  assert.deepEqual([...sunshineInputSteps({ type: 'key', key: 'Ctrl+Alt+Delete' })], [
    { type: 'key', vk: 0xa2, down: true, modifiers: 2 },
    { type: 'key', vk: 0xa4, down: true, modifiers: 6 },
    { type: 'key', vk: 0x2e, down: true, modifiers: 22 },
    { type: 'wait', ms: 20 },
    { type: 'key', vk: 0x2e, down: false, modifiers: 22 },
    { type: 'key', vk: 0xa4, down: false, modifiers: 2 },
    { type: 'key', vk: 0xa2, down: false, modifiers: 0 },
  ]);
  const steps = [...sunshineInputSteps({ type: 'key', key: 'Ctrl++' })];
  assert.deepEqual(steps[2], { type: 'key', vk: 0xbb, down: true, modifiers: 3 });
  assert.throws(() => [...sunshineInputSteps({ type: 'key', key: 'Ctrl+中' })], /Unsupported/);
});

test('external MCP targets the Sunshine session, enforces reviews and redacts text in audits', async t => {
  const { calls } = fixture(t);
  assert.equal(getRemoteDesktopControllerState(id)?.protocol, 'sunshine');
  const risky = actions({ type: 'key', key: 'Alt+F4' });
  assert.equal((await handle('remoteDesktop.prepareActions', risky)).highRisk, true);
  assert.equal((await handle('remoteDesktop.act', risky)).code, 'APPROVAL_REQUIRED');
  const result = await handle('remoteDesktop.act', actions(
    { type: 'type', text: '测试🔬\r\n' },
    { type: 'click', x: 100, y: 800, button: 'middle', modifiers: ['shift'] },
    { type: 'scroll', x: 400, y: 80, deltaY: 240, deltaX: -120 },
  ));
  assert.equal(result.completedActions, 3);
  assert.equal(result.protocol, 'sunshine');
  assert.deepEqual(calls, [
    { type: 'text', text: '测试🔬' },
    { type: 'key', vk: 13, down: true, modifiers: 0 },
    { type: 'key', vk: 13, down: false, modifiers: 0 },
    { type: 'move', x: 100, y: 800 },
    { type: 'key', vk: 0xa0, down: true, modifiers: 1 },
    { type: 'button', button: 2, down: true },
    { type: 'button', button: 2, down: false },
    { type: 'key', vk: 0xa0, down: false, modifiers: 0 },
    { type: 'move', x: 400, y: 80 },
    { type: 'scroll', vertical: -240, horizontal: -120 },
  ]);
  const audit = listRemoteDesktopAuditEntries(id);
  assert.equal(audit[0].protocol, 'sunshine');
  assert.doesNotMatch(JSON.stringify(audit), /测试/);
});

test('a companion desktop keeps its provider from session creation through MCP approval, input and audit', async t => {
  const provider = 'example.vendor.viewer';
  const protocol = desktopProtocol(provider);
  const host = withNativeDesktop({
    id: 'pc', label: 'PC', hostname: '192.168.0.22', os: 'windows', username: '', port: 22, tags: [], protocol: 'ssh',
  }, provider, 45970);
  const session = createHostTerminalSession(id, host);
  const info = buildAITerminalSessionInfo({ ...session, status: 'connected' }, host, 'windows');
  assert.equal(info.protocol, protocol);
  assert.ok(protocol.length > 32);
  assert.equal(info.connected, true);
  const { calls, dispose } = fixture(t, undefined, protocol);
  assert.equal(getRemoteDesktopControllerState(id)?.protocol, protocol);
  const risky = actions({ type: 'key', key: 'Alt+F4' });
  assert.equal((await handle('remoteDesktop.prepareActions', risky)).highRisk, true);
  assert.equal((await handle('remoteDesktop.act', risky)).code, 'APPROVAL_REQUIRED');
  const pointer = actions({ type: 'move', x: 123, y: 794 });
  const result = await handle('remoteDesktop.act', pointer);
  assert.equal(result.completedActions, 1);
  assert.equal(result.protocol, protocol);
  assert.equal(listRemoteDesktopAuditEntries(id)[0].protocol, protocol);
  setRemoteDesktopAiReadBlocked(id, true);
  assert.equal((await handleRemoteDesktopScreenRead({ sessionId: id })).code, 'PRIVACY_BLOCKED');
  assert.equal((await handle('remoteDesktop.act', pointer)).code, 'AI_READ_BLOCKED');
  assert.deepEqual(calls, [{ type: 'move', x: 123, y: 794 }]);
  dispose();
  assert.equal(getRemoteDesktopControllerState(id), null);
});

test('local input held before an MCP action reports takeover without replay or extra release', async t => {
  const session = fixture(t, async () => ({ ok: false, manualInput: true } as const),
    desktopProtocol('example.vendor.viewer'));
  const result = await handle('remoteDesktop.act', actions(
    { type: 'key', key: 'Enter' }, { type: 'type', text: 'never sent' },
  ));
  assert.equal(result.code, 'USER_PREEMPTED');
  assert.equal(result.completedActions, 0);
  assert.deepEqual(session.calls, [{ type: 'key', vk: 13, down: true, modifiers: 0 }]);
  assert.equal(listRemoteDesktopAuditEntries(id)[0].outcome, 'preempted');
});

for (const [status, code] of [
  ['background', 'TARGET_NOT_FOREGROUND'], ['outside', 'OUTSIDE_TARGET'],
  ['inactive', 'SCREEN_CHANGED'], ['unexpected status', 'ACTION_FAILED'],
]) {
  test('view input rejection stops the batch and redacts host text for ' + status, async t => {
    const session = fixture(t, async () => ({ ok: false, inputRejection: status, error: 'private title' } as const),
      desktopProtocol('example.vendor.viewer'));
    const result = await handle('remoteDesktop.act', actions(
      { type: 'key', key: 'Enter' }, { type: 'type', text: 'not sent' },
    ));
    assert.equal(result.code, code);
    assert.match(String(result.error), /Read the screen/);
    assert.equal(result.completedActions, 0);
    assert.deepEqual(session.calls, [{ type: 'key', vk: 13, down: true, modifiers: 0 }, 'release']);
    assert.doesNotMatch(JSON.stringify([result, listRemoteDesktopAuditEntries(id)]), /private title|unexpected status|not sent/);
  });
}

test('a dialog closing on Enter never authorizes a replay when key-up is refused', async t => {
  const session = fixture(t, async event => event.type !== 'key' || event.down,
    desktopProtocol('example.vendor.viewer'));
  const result = await handle('remoteDesktop.act', actions(
    { type: 'key', key: 'Enter' }, { type: 'type', text: 'must not reach the next window' },
  ));
  assert.equal(result.ok, false);
  assert.equal(result.completedActions, 0);
  assert.equal(result.code, 'ACTION_FAILED');
  assert.match(String(result.error), /may have taken effect.*Read the screen/);
  assert.deepEqual(session.calls, [
    { type: 'key', vk: 13, down: true, modifiers: 0 },
    { type: 'key', vk: 13, down: false, modifiers: 0 }, 'release',
  ]);
  const [audit] = listRemoteDesktopAuditEntries(id);
  assert.equal(audit.error, result.error);
  assert.doesNotMatch(JSON.stringify(audit), /must not reach/);
});

test('native input preempts a pending async drag and releases only automated inputs', async t => {
  let finish!: (accepted: boolean) => void;
  let down!: () => void;
  const started = new Promise<void>(resolve => { down = resolve; });
  const session = fixture(t, async event => {
    if (event.type !== 'button') return true;
    down();
    return new Promise(resolve => { finish = resolve; });
  });
  const result = handle('remoteDesktop.act', actions({ type: 'drag', fromX: 0, fromY: 10, toX: 1000, toY: 980 }));
  await started;
  session.preempt();
  finish(true);
  assert.equal((await result).code, 'USER_PREEMPTED');
  assert.deepEqual(session.calls, [
    { type: 'move', x: 0, y: 10 }, { type: 'button', button: 1, down: true }, 'release',
  ]);
});

test('privacy lock blocks input and snapshots, playback teardown removes the controller', async t => {
  const { calls, dispose } = fixture(t);
  setRemoteDesktopAiReadBlocked(id, true);
  assert.equal((await handleRemoteDesktopScreenRead({ sessionId: id })).code, 'PRIVACY_BLOCKED');
  assert.equal((await handle('remoteDesktop.act', actions({ type: 'type', text: 'never' }))).code, 'AI_READ_BLOCKED');
  assert.deepEqual(calls, []);
  dispose();
  assert.equal(getRemoteDesktopControllerState(id), null);
});

test('view-only blocks MCP preparation and dispatch, then resumes control on the same stream', async t => {
  const { calls, state } = fixture(t);
  const pointer = actions({ type: 'move', x: 80, y: 150 });
  state.viewOnly = true;
  assert.equal((await handle('remoteDesktop.prepareActions', pointer)).code, 'SESSION_VIEW_ONLY');
  assert.equal((await handle('remoteDesktop.act', pointer)).code, 'SESSION_VIEW_ONLY');
  assert.deepEqual(calls, []);
  state.viewOnly = false;
  assert.equal((await handle('remoteDesktop.act', pointer)).completedActions, 1);
  assert.deepEqual(calls, [{ type: 'move', x: 80, y: 150 }]);
});

async function checkCroppedSnapshot(t: TestContext, protocol: StreamControlProtocol) {
  const { calls, state } = fixture(t, undefined, protocol);
  state.viewOnly = protocol === 'sunshine';
  const draws: number[][] = [];
  let closed = 0;
  const previous = { document: globalThis.document, createImageBitmap: globalThis.createImageBitmap };
  t.after(() => { Object.assign(globalThis, previous); });
  Object.assign(globalThis, {
    createImageBitmap: async (data: Blob) => {
      assert.equal(data.type, 'image/png');
      return { width: 1920, height: 1080, close() { closed++; } };
    },
    document: { createElement: () => ({
      getContext: () => ({ drawImage(_source: unknown, ...dimensions: number[]) { draws.push(dimensions); } }),
      toDataURL: () => 'data:image/png;base64,QUJD',
    }) },
  });
  const frame = await handleRemoteDesktopScreenRead({
    sessionId: id, quality: 'high', cropX: 500, cropY: 500, cropWidth: 500, cropHeight: 500,
  });
  assert.equal(frame.ok, true, String(frame.error));
  assert.equal(frame.protocol, protocol);
  assert.equal(frame.naturalWidth, 1920);
  assert.equal(frame.width, 960);
  assert.deepEqual(draws[0], [960, 540, 960, 540, 0, 0, 960, 540]);
  assert.deepEqual(calls, ['snapshot']);
  assert.equal(closed, 1);
}

test('view-only still allows MCP to crop a decoded Sunshine frame when privacy is off',
  t => checkCroppedSnapshot(t, 'sunshine'));
test('MCP crops a native desktop frame without renaming its provider',
  t => checkCroppedSnapshot(t, desktopProtocol('example.vendor.viewer')));

test('detached Sunshine bridge only serves its own desktop operations', async t => {
  fixture(t);
  type Payload = { requestId: string; op: string; params: Record<string, unknown> };
  const responses: string[] = [];
  let receive!: (payload: Payload) => Promise<void>;
  t.mock.method(netcattyBridge, 'get', () => ({
    onVaultAgentRequest: (cb: typeof receive) => { receive = cb; return () => {}; },
    respondVaultAgent: async (requestId: string) => { responses.push(requestId); },
  }));
  t.after(setupVaultAgentBridge({ desktopSessionId: id }));
  const params = actions({ type: 'move', x: 10, y: 50 });
  await receive({ requestId: 'wrong', op: 'remoteDesktop.prepareActions', params: { ...params, sessionId: 'other' } });
  await receive({ requestId: 'terminal', op: 'terminal.readContext', params });
  await receive({ requestId: 'accepted', op: 'remoteDesktop.prepareActions', params });
  assert.deepEqual(responses, ['accepted']);
});
