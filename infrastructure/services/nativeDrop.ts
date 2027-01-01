import type { DropEntry, TransferRequest } from '../../domain/nativeWorkspace';
import { captureDropPayload } from '../../lib/sftpFileUtils';

const limit = 256 * 1024 * 1024;
const chunk = 192 * 1024;
const maxEntries = 256;
const maxDepth = 12;
export type DropPhase = 'collect' | 'confirm' | 'stage' | 'commit';
export class NativeDropError extends Error {
  constructor(readonly code: 'dropSize' | 'dropCount' | 'dropDepth' | 'dropDuplicate' | 'dropInvalid') {
    super('Unsupported dropped item');
  }
}
const invalid = () => new NativeDropError('dropInvalid');
// Match native_bridge/transfer/drops.rs and the receiving Windows file system.
const reservedName = /^(?:CON|NUL|PRN|AUX|CONIN\$|CONOUT\$|(?:COM|LPT)[0-9¹²³])$/i;
type Row = DropEntry & { file?: File };
type Request = (command: TransferRequest) => Promise<void>;

// A Finder item can be waiting for iCloud or a removable volume. WebKit
// has no cancellation method for directory readers or Blob.arrayBuffer().
// Stop waiting for that read without racing a native commit or confirmation.
function readLocal<T>(work: Promise<T>, signal: AbortSignal) {
  return new Promise<T>((resolve, reject) => {
    const cancel = () => reject(signal.reason);
    signal.addEventListener('abort', cancel, { once: true });
    work.then(resolve, reject).finally(() => signal.removeEventListener('abort', cancel));
    if (signal.aborted) cancel();
  });
}

/** Keep File references only in this WebView. An entry never contains a
 * native path, and opening a dropped directory cannot silently skip files. */
async function collect(transfer: DataTransfer, signal: AbortSignal) {
  signal.throwIfAborted();
  if (transfer.files.length > maxEntries || transfer.items?.length > maxEntries) throw new NativeDropError('dropCount');
  const { roots, filesFallback } = captureDropPayload(transfer, () => undefined);
  if (!roots.length || filesFallback.length > roots.length ||
    Array.from(transfer.items ?? []).filter(item => item.kind === 'file').length > roots.length) throw invalid();
  const encoder = new TextEncoder();
  const unique = new Set<string>();
  const rows: Row[] = [];
  let total = 0;
  function add(parts: string[], file?: File) {
    if (parts.length > maxDepth) throw new NativeDropError('dropDepth');
    if (parts.some(s => !s || /[\\/:"*?<>|\p{Cc}\p{Cs}\p{Bidi_Control}\u2028\u2029]/u.test(s)
      || reservedName.test(s.split('.', 1)[0].trimEnd()) || /[. ]$/.test(s) || encoder.encode(s).length > 255)
      || encoder.encode(parts.join('/')).length > 960) throw invalid();
    const key = parts.join('/').normalize().toLowerCase();
    if (unique.has(key)) throw new NativeDropError('dropDuplicate');
    if (unique.size >= maxEntries) throw new NativeDropError('dropCount');
    unique.add(key);
    const size = file?.size ?? 0;
    if (!Number.isSafeInteger(size) || size < 0) throw invalid();
    if ((total += size) > limit) throw new NativeDropError('dropSize');
    rows.push(file ? { parts, file, size } : { parts, size, directory: true });
  }
  async function visit(entry: FileSystemEntry, parts: string[]) {
    signal.throwIfAborted();
    if (entry.isFile) {
      const file = await readLocal(new Promise<File>((resolve, reject) =>
        (entry as FileSystemFileEntry).file(resolve, reject)), signal);
      add(parts, file);
      return;
    }
    if (!entry.isDirectory) throw invalid();
    add(parts);
    const reader = (entry as FileSystemDirectoryEntry).createReader();
    for (;;) {
      signal.throwIfAborted();
      const entries = await readLocal(new Promise<FileSystemEntry[]>((resolve, reject) =>
        reader.readEntries(resolve, reject)), signal);
      if (!entries.length) return;
      if (entries.length + rows.length > maxEntries) throw new NativeDropError('dropCount');
      for (const item of entries) await visit(item, [...parts, item.name]);
    }
  }
  // A flat WebKit FileList can carry the only copy of the directory tree.
  // Count inferred directories just like explicit entries for validation and
  // for the native confirmation. Never merge case-colliding folders.
  const inferred = new Set<string>();
  for (const root of roots) {
    if (root.file && !root.isDirectory) {
      const parts = root.relativePath?.split('/', maxDepth + 1) ?? [root.name];
      if (parts.length > maxDepth) throw new NativeDropError('dropDepth');
      if (root.relativePath && (parts.at(-1)?.normalize() !== root.name.normalize()
        || root.file.name.normalize() !== root.name.normalize())) throw invalid();
      for (let i = 1; i < parts.length; i++) {
        const parent = parts.slice(0, i);
        const path = parent.join('/');
        if (inferred.has(path)) continue;
        add(parent);
        inferred.add(path);
      }
      add(parts, root.file);
    } else if (root.fsEntry) await visit(root.fsEntry, [root.name]);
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
  progress: (fraction: number) => void, phase?: (value: DropPhase) => void) {
  const { rows, total } = await collect(transfer, signal);
  signal.throwIfAborted();
  const dropId = crypto.randomUUID();
  let processed = 0;
  try {
    phase?.('confirm');
    await request({ type: 'transfer', action: 'dropBegin', dropId,
      entries: rows.map(({ file: _file, ...entry }) => entry) });
    signal.throwIfAborted();
    phase?.('stage');
    for (let index = 0; index < rows.length; index++) {
      const { file, size } = rows[index];
      if (!file) continue;
      for (let offset = 0; offset < size; offset += chunk) {
        signal.throwIfAborted();
        const buffer = await readLocal(file.slice(offset, offset + chunk).arrayBuffer(), signal);
        if (buffer.byteLength !== Math.min(chunk, size - offset)) throw invalid();
        signal.throwIfAborted();
        await request({ type: 'transfer', action: 'dropChunk', dropId, index, offset, data: encode(buffer) });
        processed += buffer.byteLength;
        progress(processed / total);
      }
    }
    signal.throwIfAborted();
    phase?.('commit');
    await request({ type: 'transfer', action: 'dropCommit', dropId });
  } catch (cause) {
    await request({ type: 'transfer', action: 'dropCancel', dropId }).catch(() => {});
    throw cause;
  }
}
