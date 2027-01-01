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

test('a background chunk rejection cancels only that Finder drop and reports the focus error', async () => {
  const calls: TransferRequest[] = [];
  const lostFocus = new Error('请先激活当前连接窗口');
  await assert.rejects(stageNativeDrop(transferOf('test.bin', 192 * 1024 + 1), async command => {
    calls.push(command);
    if (command.action === 'dropChunk') throw lostFocus;
  }, new AbortController().signal, () => assert.fail('rejected bytes must not count as progress')), lostFocus);
  const [begin] = calls;
  assert.ok(begin.action === 'dropBegin');
  assert.deepEqual(calls.map(c => c.action), ['dropBegin', 'dropChunk', 'dropCancel']);
  assert.deepEqual(calls[2], { type: 'transfer', action: 'dropCancel', dropId: begin.dropId });
});

test('a Finder folder keeps empty directories, empty files and paged WebKit entries', async () => {
  function folder(name: string, children: unknown[][]) {
    return { name, isDirectory: true, createReader: () => ({
      readEntries(done: (batch: unknown[]) => void) { done(children.shift() ?? []); },
    }) };
  }
  function file(name: string, content: string) {
    return { name, isFile: true, file: (done: (file: File) => void) => done(new File([content], name)) };
  }
  const root = folder('项目', [[folder('空目录', [])], [file('empty', ''), file('中文.txt', '你好')]]);
  const drag = { files: [], items: [{ kind: 'file', webkitGetAsEntry: () => root }] } as unknown as DataTransfer;
  const calls: TransferRequest[] = [];
  const progress: number[] = [];
  await stageNativeDrop(drag, async command => { calls.push(command); }, new AbortController().signal, n => progress.push(n));
  const [begin, chunk, commit] = calls;
  assert.ok(begin.action === 'dropBegin' && chunk.action === 'dropChunk' && commit.action === 'dropCommit');
  assert.deepEqual(begin.entries, [
    { parts: ['项目'], directory: true, size: 0 },
    { parts: ['项目', '空目录'], directory: true, size: 0 },
    { parts: ['项目', 'empty'], size: 0 },
    { parts: ['项目', '中文.txt'], size: 6 },
  ]);
  assert.equal(chunk.index, 3);
  assert.deepEqual(progress, [1]);
});

test('cancel releases a staged Finder drop while its provider is still waiting', { timeout: 2000 }, async () => {
  const controller = new AbortController();
  let finish!: (data: ArrayBuffer) => void;
  const file = { name: 'test.bin', size: 1, slice: () => ({
    arrayBuffer: () => new Promise<ArrayBuffer>(resolve => {
      finish = resolve;
      queueMicrotask(() => controller.abort());
    }),
  }) };
  const calls: string[] = [];
  const drag = { files: [file], items: [] } as unknown as DataTransfer;
  await assert.rejects(stageNativeDrop(drag, async command => {
    calls.push(command.action);
  }, controller.signal, () => {}), { name: 'AbortError' });
  finish(new ArrayBuffer(1));
  await Promise.resolve();
  assert.deepEqual(calls, ['dropBegin', 'dropCancel']);
});

function relativeDrop(...paths: string[]) {
  const files = paths.map(webkitRelativePath =>
    Object.assign(new Blob(['x']), { name: webkitRelativePath.split('/').at(-1), webkitRelativePath }));
  return { files, items: [] } as unknown as DataTransfer;
}

test('WebKit file fallback preserves relative folders with duplicate leaf names and ordered chunks', async () => {
  const drag = relativeDrop('项目/a/x.ts', '项目/b/x.ts', '项目/a/y.ts');
  const calls: TransferRequest[] = [];
  await stageNativeDrop(drag, async cmd => { calls.push(cmd); }, new AbortController().signal, () => {});
  const [begin] = calls;
  assert.ok(begin.action === 'dropBegin');
  assert.deepEqual(begin.entries, [
    { parts: ['项目'], directory: true, size: 0 },
    { parts: ['项目', 'a'], directory: true, size: 0 },
    { parts: ['项目', 'a', 'x.ts'], size: 1 },
    { parts: ['项目', 'b'], directory: true, size: 0 },
    { parts: ['项目', 'b', 'x.ts'], size: 1 },
    { parts: ['项目', 'a', 'y.ts'], size: 1 },
  ]);
  assert.deepEqual(calls.flatMap(cmd => cmd.action === 'dropChunk' ? [cmd.index] : []), [2, 4, 5]);
  assert.equal(calls.at(-1)?.action, 'dropCommit');
});

test('invalid relative paths and Windows device names are rejected before native confirmation', async () => {
  async function reject(drag: DataTransfer, code = 'dropInvalid') {
    await assert.rejects(stageNativeDrop(drag, async () => assert.fail('must not reach IPC'),
      new AbortController().signal, () => {}), { code });
  }
  for (const path of ['/private/f', 'a//b', '../x', 'a/./b', 'a/../b', 'C:/foo', 'a\\b/f',
    'NUL.txt', 'a/conIN$.txt', 'com0', 'AUX .log', 'b/Lpt²/file', 'PrN/sub/file']) {
    await reject(relativeDrop(path));
  }
  const mismatched = relativeDrop('a/other.txt');
  Object.assign(mismatched.files[0], { name: 'actual.txt' });
  await reject(mismatched);
  await reject(relativeDrop('a', 'a/x'), 'dropDuplicate');
  await reject(relativeDrop('abc/x', 'ABC/y'), 'dropDuplicate');
  await reject(relativeDrop('a/'.repeat(12) + 'x'), 'dropDepth');
  await reject(relativeDrop(...Array.from({ length: 256 }, (_, i) => 'project/' + i)), 'dropCount');
});

test('a null WebKit entry uses the relative path and accepts names similar to device names', async () => {
  const { files } = relativeDrop('console/COM10.txt', 'console/auxiliary.ts');
  const items = Array.from(files, file => ({ kind: 'file', webkitGetAsEntry: () => null, getAsFile: () => file }));
  const calls: TransferRequest[] = [];
  await stageNativeDrop({ files, items } as unknown as DataTransfer, async cmd => { calls.push(cmd); },
    new AbortController().signal, () => {});
  const [begin] = calls;
  assert.ok(begin.action === 'dropBegin');
  assert.deepEqual(begin.entries.map(item => item.parts), [
    ['console'], ['console', 'COM10.txt'], ['console', 'auxiliary.ts'],
  ]);
});
