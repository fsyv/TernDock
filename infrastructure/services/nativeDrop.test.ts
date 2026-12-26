import assert from 'node:assert/strict';
import test from 'node:test';
import { stageNativeDrop } from './nativeDrop';
import type { TransferRequest } from '../../domain/nativeWorkspace';

function transferOf(name: string, size: number) {
  const file = Object.assign(new Blob([new Uint8Array(size)]), { name, path: 'must never leave the WebView' });
  return { files: [file], items: [] } as unknown as DataTransfer;
}

test('drag and drop sends relative metadata and bounded ordered chunks after approval', async () => {
  const calls: TransferRequest[] = [];
  const transfer = transferOf('photo.png', 192 * 1024 + 1);
  const signal = new AbortController().signal;
  const phases: string[] = [];
  await stageNativeDrop(transfer, async command => { calls.push(command); }, signal, () => {}, phase => phases.push(phase));
  assert.deepEqual(phases, ['confirm', 'stage', 'commit']);
  assert.deepEqual(calls.map(c => c.action), ['dropBegin', 'dropChunk', 'dropChunk', 'dropCommit']);
  const [begin, first, second] = calls;
  assert.ok(begin.action === 'dropBegin' && first.action === 'dropChunk' && second.action === 'dropChunk');
  assert.deepEqual(begin.entries, [{ parts: ['photo.png'], size: 192 * 1024 + 1 }]);
  assert.equal(first.offset, 0);
  assert.equal(second.offset, 192 * 1024);
  assert.equal(first.data.length, 256 * 1024);
  assert.equal(second.data, 'AA==');
  assert.ok(calls.every(c => 'dropId' in c && begin.dropId === c.dropId));
});

test('a cancelled confirmation cannot commit an empty file or read the next item', async () => {
  const controller = new AbortController();
  const calls: string[] = [];
  await assert.rejects(stageNativeDrop(transferOf('empty.txt', 0), async command => {
    calls.push(command.action);
    if (command.action === 'dropBegin') controller.abort();
  }, controller.signal, () => {}));
  assert.deepEqual(calls, ['dropBegin', 'dropCancel']);
});

test('drag and drop rejects path components, cancels a revoked stream and never commits partial data', async () => {
  const controller = new AbortController();
  const actions: string[] = [];
  const deny = async (command: TransferRequest) => {
    actions.push(command.action);
    if (command.action === 'dropChunk') controller.abort();
  };
  await assert.rejects(stageNativeDrop(transferOf('../x', 1), deny, controller.signal, () => {}));
  assert.deepEqual(actions, []);
  await assert.rejects(stageNativeDrop(transferOf('x', 1), deny, controller.signal, () => {}));
  assert.deepEqual(actions, ['dropBegin', 'dropChunk', 'dropCancel']);
});
