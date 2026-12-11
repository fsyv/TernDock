import assert from 'node:assert/strict';
import test from 'node:test';
import { buildRdpFileContentsRequest, buildRdpFileContentsResponse } from './rdpFileContents';

test('FileContents requests use IronRDP field names and only include a negotiated lock ID', () => {
  assert.deepEqual(buildRdpFileContentsRequest({ streamId: 7, fileIndex: 1, flags: 1, position: 0, size: 8 }),
    { stream_id: 7, file_index: 1, flags: 1, position: 0, size: 8 });
  assert.deepEqual(buildRdpFileContentsRequest({
    streamId: 8, fileIndex: 1, flags: 2, position: 0x100000000, size: 65536, clipDataId: 31,
  }), { stream_id: 8, file_index: 1, flags: 2, position: 0x100000000, size: 65536, clip_data_id: 31 });
});

for (const { name, streamId, isError, data } of [
  { name: 'size', streamId: 1, isError: false, data: new Uint8Array([0, 16, 0, 0, 0, 0, 0, 0]) },
  { name: 'data', streamId: 0xffffffff, isError: false, data: new Uint8Array([1, 2, 3]) },
  { name: 'error', streamId: 42, isError: true, data: new Uint8Array(0) },
]) {
  test(`FileContents ${name} reply uses IronRDP extension field names`, () => {
    const payload = buildRdpFileContentsResponse(streamId, isError, data);

    assert.deepEqual(payload, { stream_id: streamId, is_error: isError, data });
    assert.equal(payload.data, data);
  });
}
