import type { DropEntry, TransferRequest } from '../../domain/nativeWorkspace';
import { captureDropPayload } from '../../lib/sftpFileUtils';

const limit = 256 * 1024 * 1024;
const chunk = 192 * 1024;
const maxEntries = 256;
const maxDepth = 12;
const invalid = () => new Error('Unsupported dropped item');
type Row = DropEntry & { file?: File };
type Request = (command: TransferRequest) => Promise<void>;

/** Keep File references only in this WebView. An entry never contains a
 * native path, and opening a dropped directory cannot silently skip files. */
async function collect(transfer: DataTransfer, signal: AbortSignal) {
  if (transfer.files.length > maxEntries || transfer.items?.length > maxEntries) throw invalid();
  const { roots, filesFallback } = captureDropPayload(transfer, () => undefined);
  if (!roots.length || filesFallback.length > roots.length ||
    Array.from(transfer.items ?? []).filter(item => item.kind === 'file').length > roots.length) throw invalid();
  const encoder = new TextEncoder();
  const unique = new Set<string>();
  const rows: Row[] = [];
  let total = 0;
  function add(parts: string[], file?: File) {
    if (parts.length > maxDepth || parts.some(s => !s || /[\\/:"*?<>|\p{Cc}\p{Cs}\p{Bidi_Control}\u2028\u2029]/u.test(s)
      || /[. ]$/.test(s) || encoder.encode(s).length > 255)
      || encoder.encode(parts.join('/')).length > 960) throw invalid();
    const key = parts.join('/').normalize().toLowerCase();
    if (unique.has(key) || unique.size >= maxEntries) throw invalid();
    unique.add(key);
    const size = file?.size ?? 0;
    if (!Number.isSafeInteger(size) || size < 0 || (total += size) > limit) throw invalid();
    rows.push(file ? { parts, file, size } : { parts, size, directory: true });
  }
  async function visit(entry: FileSystemEntry, parts: string[]) {
    signal.throwIfAborted();
    if (entry.isFile) {
      const file = await new Promise<File>((resolve, reject) => (entry as FileSystemFileEntry).file(resolve, reject));
      add(parts, file);
      return;
    }
    if (!entry.isDirectory) throw invalid();
    add(parts);
    const reader = (entry as FileSystemDirectoryEntry).createReader();
    for (;;) {
      signal.throwIfAborted();
      const entries = await new Promise<FileSystemEntry[]>((resolve, reject) => reader.readEntries(resolve, reject));
      if (!entries.length) return;
      if (entries.length + rows.length > maxEntries) throw invalid();
      for (const item of entries) await visit(item, [...parts, item.name]);
    }
  }
  for (const root of roots) {
    if (root.file && !root.isDirectory) add([root.name], root.file);
    else if (root.fsEntry) await visit(root.fsEntry, [root.name]);
    else throw invalid();
  }
  return { rows, total };
}

function encode(buffer: ArrayBuffer) {
  const bytes = new Uint8Array(buffer);
  let binary = '';
  for (let i = 0; i < bytes.length; i += 16384) {
    binary += String.fromCharCode(...bytes.subarray(i, i + 16384));
  }
  return btoa(binary);
}

/** A native confirmation precedes reading any file content. Serialize IPC
 * so the staging budget is bounded by one chunk even for a directory. */
export async function stageNativeDrop(transfer: DataTransfer, request: Request, signal: AbortSignal,
  progress: (fraction: number) => void) {
  const { rows, total } = await collect(transfer, signal);
  signal.throwIfAborted();
  const dropId = crypto.randomUUID();
  let processed = 0;
  try {
    await request({ type: 'transfer', action: 'dropBegin', dropId,
      entries: rows.map(({ file: _file, ...entry }) => entry) });
    for (let index = 0; index < rows.length; index++) {
      const { file, size } = rows[index];
      if (!file) continue;
      for (let offset = 0; offset < size; offset += chunk) {
        signal.throwIfAborted();
        const buffer = await file.slice(offset, offset + chunk).arrayBuffer();
        if (buffer.byteLength !== Math.min(chunk, size - offset)) throw invalid();
        signal.throwIfAborted();
        await request({ type: 'transfer', action: 'dropChunk', dropId, index, offset, data: encode(buffer) });
        processed += buffer.byteLength;
        progress(processed / total);
      }
    }
    signal.throwIfAborted();
    await request({ type: 'transfer', action: 'dropCommit', dropId });
  } catch (cause) {
    await request({ type: 'transfer', action: 'dropCancel', dropId }).catch(() => {});
    throw cause;
  }
}
