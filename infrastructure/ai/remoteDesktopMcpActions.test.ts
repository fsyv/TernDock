import assert from 'node:assert/strict';
import { beforeEach, describe, it } from 'node:test';
import type { RemoteDesktopAction } from '../../domain/remoteDesktopActionCodec';
import {
  clearRemoteDesktopAuditEntries,
  listRemoteDesktopAuditEntries,
} from '../remoteDesktop/remoteDesktopAuditLog';
import {
  executeRemoteDesktopActions,
  getRemoteDesktopAiControlState,
  preemptRemoteDesktopControl,
  registerRemoteDesktopController,
  resetRemoteDesktopControlRegistryForTests,
  subscribeRemoteDesktopActionEvents,
  type RemoteDesktopControllerState,
} from '../remoteDesktop/remoteDesktopControlRegistry';
import {
  clearCapturedRemoteDesktopFramesForSession,
  registerRemoteDesktopSnapshotProvider,
  resetRemoteDesktopSnapshotRegistryForTests,
  setRemoteDesktopAiReadBlocked,
} from '../remoteDesktop/remoteDesktopSnapshotRegistry';
import { netcattyBridge } from '../services/netcattyBridge';
import { handleRemoteDesktopActionRequest as handle } from './remoteDesktopMcpActions';
import {
  dispatchVaultAgentBridgeRequest,
  handleRemoteDesktopScreenRead,
  shouldBypassVaultAgentSerialization,
} from './vaultAgentBridgeClient';

const sessionId = 'desktop-A';
const prepare = 'remoteDesktop.prepareActions';
const act = 'remoteDesktop.act';
const cancel = 'remoteDesktop.cancelActions';
const click = { type: 'click', x: 500, y: 800 };
const wait = { type: 'wait', ms: 5000 };
const frame = {
  width: 100, height: 100, naturalWidth: 100, naturalHeight: 100,
  base64Data: 'YWJj', mediaType: 'image/jpeg' as const,
};
const request = (...actions: unknown[]) => ({
  sessionId, actions: JSON.stringify(actions), runId: 'run-A', expiresAt: Date.now() + 75_000,
});

describe('external MCP remote desktop renderer', () => {
  let state: RemoteDesktopControllerState;
  let performed: RemoteDesktopAction[];
  let released: number;
  let detach: () => void;

  beforeEach(() => {
    resetRemoteDesktopControlRegistryForTests();
    resetRemoteDesktopSnapshotRegistryForTests();
    clearRemoteDesktopAuditEntries();
    state = { connected: true, viewOnly: false, desktopWidth: 1920, desktopHeight: 1080, protocol: 'rdp' };
    performed = [];
    released = 0;
    detach = registerRemoteDesktopController(sessionId, {
      getState: () => state,
      performAction: action => { performed.push(action); },
      releaseAllInputs: () => { released++; },
    });
  });

  it('routes both phases directly through the owning renderer, without the vault mutation queue', async t => {
    const responses: Record<string, unknown>[] = [];
    t.mock.method(netcattyBridge, 'get', () => ({
      respondVaultAgent: async (_id: string, result: Record<string, unknown>) => { responses.push(result); },
    }));
    for (const op of [prepare, act, cancel]) {
      assert.equal(shouldBypassVaultAgentSerialization(op, {}), true);
      await dispatchVaultAgentBridgeRequest({ requestId: op, op, params: request(click) });
    }
    assert.deepEqual(responses[0], { ok: true, highRisk: false, summary: 'Click (500, 800)' });
    assert.equal(responses[1].completedActions, 1);
    assert.equal(responses[1].sessionId, sessionId);
    assert.equal(responses[2].cancelled, false);
    assert.equal(performed.length, 1);
  });

  it('normalizes system chords and requires fresh explicit approval before any action', async () => {
    const params = request(click, { type: 'key', key: 'option+f4' });
    const checked = await handle(prepare, params);
    assert.equal(checked.highRisk, true);
    assert.match(String(checked.summary), /Alt\+F4/);
    assert.equal((await handle(act, { ...params, highRiskApproved: 'true' })).code, 'APPROVAL_REQUIRED');
    assert.equal(performed.length, 0);
    const result = await handle(act, { ...params, highRiskApproved: true });
    assert.equal(result.completedActions, 2);
    assert.deepEqual(performed[1], { type: 'key', key: 'Alt+F4' });
    assert.equal((await handle(act, params)).code, 'APPROVAL_REQUIRED');
  });

  it('keeps individual printable keys out of the audit even across batches', async () => {
    const params = request({ type: 'key', key: 'Digit8' }, { type: 'key', key: 'Shift+w' });
    const checked = await handle(prepare, params);
    await handle(act, params);
    await handle(act, request({ type: 'key', key: 'Ctrl+a' }));
    assert.deepEqual(performed, [
      { type: 'key', key: '8' }, { type: 'key', key: 'Shift+W' }, { type: 'key', key: 'Ctrl+A' },
    ]);
    const log = listRemoteDesktopAuditEntries(sessionId);
    assert.doesNotMatch(String(checked.summary), /Press 8|Shift\+W/);
    assert.doesNotMatch(JSON.stringify(log), /Press 8|"key":"8"|Shift\+W/);
    assert.match(JSON.stringify(log), /Ctrl\+A/);
  });

  it('sends text only to the controller, removing it from summaries, responses, errors and audit records', async () => {
    state.protocol = 'vnc';
    const text = 'private words 输入';
    const params = request({ type: 'type', text });
    const checked = await handle(prepare, params);
    const result = await handle(act, params);
    assert.equal(result.protocol, 'vnc');
    assert.deepEqual(performed, [{ type: 'type', text }]);
    const invalid = await handle(prepare, { sessionId, actions: text });
    registerRemoteDesktopController(sessionId, {
      getState: () => state,
      performAction: () => { throw new Error(text); },
      releaseAllInputs: () => {},
    });
    const failed = await handle(act, params);
    assert.equal(failed.code, 'ACTION_FAILED');
    const log = listRemoteDesktopAuditEntries(sessionId);
    assert.equal(log.length, 2);
    assert.equal(log[0].chatSessionId, '__external_mcp__');
    assert.equal(JSON.stringify([checked, result, invalid, failed, log]).includes(text), false);
  });

  it('rejects oversized paced RDP input before the first action, without exposing text', async () => {
    const block = { type: 'type', text: 'sample1234'.repeat(200) };
    const oversized = request(click, block, block, { type: 'key', key: 'Enter' });
    for (const op of [prepare, act] as const) {
      const result = await handle(op, oversized);
      assert.equal(result.code, 'INVALID_ACTIONS');
      assert.equal(result.completedActions, 0);
      assert.ok(!JSON.stringify(result).includes('sample1234'));
      assert.equal((await handle(op, request(...Array(10).fill(wait), block))).code, 'INVALID_ACTIONS');
    }
    assert.equal((await handle(prepare, request(block))).ok, true);
    assert.equal((await handle(act, { ...request(block), expiresAt: Date.now() + 1_000 })).code, 'INVALID_ACTIONS');
    // Count Unicode scalars and CRLF pairs once, even at the per-action UTF-16 limit.
    for (const text of ['🚀'.repeat(1000), '\r\n'.repeat(1000)]) {
      const fits = request(...Array(3).fill({ type: 'type', text }));
      assert.equal((await handle(prepare, fits)).ok, true);
    }
    assert.deepEqual(performed, []);
    state.protocol = 'vnc';
    assert.equal((await handle(prepare, oversized)).ok, true);
  });

  it('rejects invalid batches, expired IPC, unknown targets and changed session state after approval', async () => {
    const params = request(click);
    assert.equal((await handle(prepare, params)).ok, true);
    const expired = await handle(act, { ...params, expiresAt: Date.now() - 500 });
    assert.equal(expired.code, 'ABORTED');
    assert.equal(expired.sessionId, sessionId);
    assert.equal(expired.completedActions, 0);
    assert.equal((await handle(act, { ...params, runId: '' })).code, 'ABORTED');
    assert.equal((await handle(act, { ...params, sessionId: 'other' })).code, 'UNAVAILABLE');
    for (const op of [prepare, act] as const) {
      assert.equal((await handle(op, request(click, { ...click, y: 1001 }))).code, 'INVALID_ACTIONS');
      assert.equal((await handle(op, request(...Array(13).fill(click)))).code, 'INVALID_ACTIONS');
      state.localInputHeld = true;
      assert.equal((await handle(op, params)).code, 'USER_PREEMPTED');
      state.localInputHeld = false;
      state.viewOnly = true;
      assert.equal((await handle(op, params)).code, 'SESSION_VIEW_ONLY');
      state.viewOnly = false;
      state.connected = false;
      assert.equal((await handle(op, params)).code, 'SESSION_DISCONNECTED');
      state.connected = true;
      setRemoteDesktopAiReadBlocked(sessionId, true);
      assert.equal((await handle(op, params)).code, 'AI_READ_BLOCKED');
      setRemoteDesktopAiReadBlocked(sessionId, false);
    }
    assert.equal(performed.length, 0);
    assert.equal(released, 0);
  });

  it('limits cancellation to the owning external run and leaves Catty control untouched', async () => {
    const params = request(wait, click);
    const pending = handle(act, params);
    assert.equal(getRemoteDesktopAiControlState(sessionId).chatSessionId, '__external_mcp__');
    assert.equal((await handle(act, request(click))).code, 'SESSION_BUSY');
    assert.equal((await handle(cancel, { ...params, runId: 'other' })).cancelled, false);
    assert.equal((await handle(cancel, { ...params, sessionId: 'other' })).cancelled, false);
    assert.equal((await handle(cancel, params)).cancelled, true);
    assert.equal((await pending).code, 'ABORTED');
    assert.equal(performed.length, 0);
    assert.equal(released, 1);
    const catty = executeRemoteDesktopActions(sessionId, [{ type: 'wait', ms: 50 }], { chatSessionId: 'catty' });
    assert.equal((await handle(cancel, params)).cancelled, false);
    assert.equal((await handle(act, params)).code, 'SESSION_BUSY');
    assert.equal((await catty).ok, true);
  });

  it('wakes waits immediately on lock or detach and cannot resume after unlocking', async () => {
    const locked = handle(act, request(wait, click));
    setRemoteDesktopAiReadBlocked(sessionId, true);
    setRemoteDesktopAiReadBlocked(sessionId, false);
    assert.equal((await locked).code, 'AI_READ_BLOCKED');
    assert.equal(released, 1);
    const removed = handle(act, request(wait, click));
    detach();
    assert.equal((await removed).code, 'SESSION_DISCONNECTED');
    assert.equal(released, 2);
    assert.equal(performed.length, 0);
  });

  it('never resets a new user gesture after preemption or a stale async controller error', async () => {
    registerRemoteDesktopController(sessionId, {
      getState: () => state,
      performAction: async () => {
        preemptRemoteDesktopControl(sessionId, 'pointer');
        await Promise.resolve();
        throw new Error('stale');
      },
      releaseAllInputs: () => { released++; },
    });
    const result = await handle(act, request(click, click));
    assert.equal(result.code, 'USER_PREEMPTED');
    assert.equal(result.completedActions, 0);
    assert.equal(released, 1);
  });

  it('leaves local buttons and keys down if the user started input between actions', async () => {
    subscribeRemoteDesktopActionEvents(sessionId, event => {
      if (event.phase === 'end') state.localInputHeld = true;
    });
    const result = await handle(act, request(click, click));
    assert.equal(result.code, 'USER_PREEMPTED');
    assert.equal(result.completedActions, 1);
    assert.equal(released, 0);
    assert.equal(performed.length, 1);
  });

  it('binds the approved batch to the exact captured session and visible display', async () => {
    const other = 'desktop-B';
    registerRemoteDesktopSnapshotProvider(sessionId, () => frame);
    registerRemoteDesktopSnapshotProvider(other, () => frame);
    const a = await handleRemoteDesktopScreenRead({ sessionId });
    const b = await handleRemoteDesktopScreenRead({ sessionId: other });
    assert.ok(a.captureId && b.captureId);
    const args = { ...request(click), observedCaptureId: a.captureId };
    assert.equal((await handle(prepare, args)).ok, true);
    assert.equal((await handle(act, { ...args, observedCaptureId: b.captureId })).code, 'SCREEN_CHANGED');
    registerRemoteDesktopSnapshotProvider(sessionId, () => frame);
    assert.equal((await handle(act, args)).code, 'SCREEN_CHANGED');
    const next = await handleRemoteDesktopScreenRead({ sessionId });
    setRemoteDesktopAiReadBlocked(sessionId, true);
    setRemoteDesktopAiReadBlocked(sessionId, false);
    assert.equal((await handle(act, { ...args, observedCaptureId: next.captureId })).code, 'SCREEN_CHANGED');
    assert.equal(performed.length, 0);
    const fresh = await handleRemoteDesktopScreenRead({ sessionId });
    assert.equal((await handle(act, { ...args, observedCaptureId: fresh.captureId })).ok, true);
    assert.equal(performed.length, 1);
  });

  it('stops a pending sequence when the viewport changes, even with the same dimensions', async () => {
    const remove = registerRemoteDesktopSnapshotProvider(sessionId, () => frame);
    const observed = await handleRemoteDesktopScreenRead({ sessionId });
    const pending = handle(act, { ...request(wait, click), observedCaptureId: observed.captureId });
    registerRemoteDesktopSnapshotProvider(sessionId, () => frame);
    remove();
    const result = await pending;
    assert.equal(result.code, 'SCREEN_CHANGED');
    assert.equal(result.completedActions, 0);
    assert.equal(performed.length, 0);
    assert.equal(released, 1);
  });

  it('forwards grid and discards a frame when privacy changes or the provider disappears', async () => {
    let received: boolean;
    const remove = registerRemoteDesktopSnapshotProvider(sessionId, options => {
      received = options?.grid;
      return frame;
    });
    for (const grid of ['true', true]) {
      const read = await handleRemoteDesktopScreenRead({ sessionId, grid });
      assert.equal(read.grid, true);
      assert.equal(received, true);
    }
    clearCapturedRemoteDesktopFramesForSession(sessionId);
    const locked = handleRemoteDesktopScreenRead({ sessionId });
    setRemoteDesktopAiReadBlocked(sessionId, true);
    setRemoteDesktopAiReadBlocked(sessionId, false);
    assert.equal((await locked).code, 'PRIVACY_BLOCKED');
    const removed = handleRemoteDesktopScreenRead({ sessionId });
    remove();
    assert.equal((await removed).code, 'UNAVAILABLE');
    assert.equal(clearCapturedRemoteDesktopFramesForSession(sessionId), 0);
  });
});
