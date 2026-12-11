// IronRDP's file-contents extensions use snake_case fields and its callbacks use camelCase.
export function buildRdpFileContentsRequest({ streamId, fileIndex, flags, position, size, clipDataId }: {
  streamId: number;
  fileIndex: number;
  flags: number;
  position: number;
  size: number;
  clipDataId?: number;
}) {
  return {
    stream_id: streamId,
    file_index: fileIndex,
    flags,
    position,
    size,
    ...(clipDataId === undefined ? {} : { clip_data_id: clipDataId }),
  };
}

export function buildRdpFileContentsResponse(
  streamId: number,
  isError: boolean,
  data: Uint8Array,
) {
  return { stream_id: streamId, is_error: isError, data };
}
