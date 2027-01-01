import { strict as assert } from 'node:assert';
import test from 'node:test';
import { netcattyBridge } from '../services/netcattyBridge';
import { scheduleRemoteInput, waitForRemoteInput } from './remoteInputTiming';

test('cancelling a native delay drops its late reply, including after controller takeover', async t => {
  const replies: Array<() => void> = [];
  const calls: number[] = [];
  const delayInput = (ms: number) => new Promise<void>(resolve => {
    calls.push(ms);
    replies.push(resolve);
  });
  t.mock.method(netcattyBridge, 'get', () => ({ remoteDesktop: { delayInput } }));
  const sent: string[] = [];
  const cancel = scheduleRemoteInput(() => sent.push('old'), 4.1);
  const abort = new AbortController();
  const waiting = waitForRemoteInput(20, abort.signal);
  abort.abort();
  await waiting;
  await waitForRemoteInput(20, abort.signal);
  cancel();
  scheduleRemoteInput(() => sent.push('current'), 5);
  assert.deepEqual(calls, [5, 20, 5]);
  for (const reply of replies.reverse()) reply();
  await Promise.resolve();
  assert.deepEqual(sent, ['current']);
});

test('a rejected native delay still yields and allows cancellation before the retry timer', async t => {
  const delayInput = async () => { throw new Error('app closing'); };
  t.mock.method(netcattyBridge, 'get', () => ({ remoteDesktop: { delayInput } }));
  const sent: number[] = [];
  const cancel = scheduleRemoteInput(() => sent.push(1), 1);
  await Promise.resolve();
  cancel();
  await waitForRemoteInput(5);
  assert.deepEqual(sent, []);
});
