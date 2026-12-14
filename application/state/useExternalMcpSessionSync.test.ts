import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import test from 'node:test';

import { createLatestPayloadSync } from './useExternalMcpSessionSync.ts';

const hookSource = readFileSync(new URL('./useExternalMcpSessionSync.ts', import.meta.url), 'utf8');
const appSource = readFileSync(new URL('../app/AppSideEffects.tsx', import.meta.url), 'utf8');
const bridgeSource = readFileSync(new URL('../../rust/app/src/bridge.js', import.meta.url), 'utf8');
const handlerSource = readFileSync(new URL('../../rust/app/src/ai_capabilities.rs', import.meta.url), 'utf8');
const commands = readFileSync(new URL('../../rust/app/src/main.rs', import.meta.url), 'utf8');

test('app live session sync stays mounted and is independent of External MCP enablement', () => {
  assert.match(appSource, /useExternalMcpSessionSync\(\{/);
  assert.match(hookSource, /bridge\.aiMcpUpdateLiveSessions\?\.\(nextPayload\)/);
  assert.match(hookSource, /liveSyncRef\.current\.push\(payload, serialized\)/);
  assert.match(hookSource, /bridge\.aiMcpUpdateSessions\?\.\(/);
  assert.match(hookSource, /externalSyncRef\.current\.push\(current, serialized\)/);
  assert.doesNotMatch(
    hookSource,
    /if \(!enabled\)[\s\S]{0,300}aiMcpUpdateLiveSessions/,
  );
});

test('live session sync reaches the registered Rust command through the desktop bridge', () => {
  assert.match(bridgeSource, /aiMcpUpdateLiveSessions: .*invoke\("update_ai_live_sessions", \{ sessions \}\)/);
  assert.match(commands, /ai_capabilities::update_ai_live_sessions,/);
  assert.match(handlerSource, /fn update_ai_live_sessions\([\s\S]*?parse_sessions\(sessions\)\?/);
});

test('latest payload sync converges to A-B-A while B is in flight', async () => {
  let releaseB: (() => void) | undefined;
  const sent: string[] = [];
  const sync = createLatestPayloadSync(async (payload: string) => {
    sent.push(payload);
    if (payload === 'B') {
      await new Promise<void>((resolve) => {
        releaseB = resolve;
      });
    }
    return { ok: true };
  });

  await sync.push('A');
  const sendingB = sync.push('B');
  void sync.push('A');
  releaseB?.();
  await sendingB;

  assert.deepEqual(sent, ['A', 'B', 'A']);
});

test('closing a desktop immediately after a duplicate publication removes it from MCP', async () => {
  const sent: string[] = [];
  const sync = createLatestPayloadSync(async (payload: string) => {
    sent.push(payload);
    return { ok: true };
  });
  await sync.push('desktop');
  const duplicate = sync.push('desktop');
  const closed = sync.push('empty');
  await Promise.all([duplicate, closed]);
  assert.deepEqual(sent, ['desktop', 'empty']);
});

test('a disconnect arriving as the bridge acknowledges a connection is never lost', async () => {
  const sent: string[] = [];
  const sync = createLatestPayloadSync(async (payload: string) => {
    sent.push(payload);
    return { ok: true };
  });
  const connected = sync.push('connected');
  // The bridge promise has settled, but any chained finalizer is still queued.
  await Promise.resolve();
  await Promise.all([connected, sync.push('disconnected')]);
  assert.deepEqual(sent, ['connected', 'disconnected']);
});

test('a rejected session list is retried only when published again', async () => {
  let attempts = 0;
  const sync = createLatestPayloadSync<string>(() => {
    attempts++;
    if (attempts === 1) throw new Error('transport closed');
    return Promise.resolve({ ok: attempts > 2 });
  });
  for (const expected of [1, 2, 3, 3]) {
    await sync.push('desktop');
    assert.equal(attempts, expected);
  }
});

test('cancelling a payload sync drops a queued update', async () => {
  let releaseA: (() => void) | undefined;
  const sent: string[] = [];
  const sync = createLatestPayloadSync(async (payload: string) => {
    sent.push(payload);
    if (payload === 'A') {
      await new Promise<void>((resolve) => {
        releaseA = resolve;
      });
    }
    return { ok: true };
  });

  const sendingA = sync.push('A');
  void sync.push('B');
  sync.cancel();
  releaseA?.();
  await sendingA;

  assert.deepEqual(sent, ['A']);
});
