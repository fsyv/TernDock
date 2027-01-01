import type { NativeDesktopGrant } from '@netcatty/plugin-contract';

type TransferState = 'preparing' | 'offered' | 'sending' | 'receiving' | 'paused' | 'resuming' | 'complete' | 'failed' | 'cancelled';
const transferResults = ['sent', 'received', 'declined', 'peerDeclined', 'withdrawn', 'peerWithdrew',
  'cancelled', 'peerCancelled', 'interrupted', 'expired', 'failed', 'tooMany', 'tooLarge',
  'readDenied', 'changed', 'unsafe', 'unreadable', 'nameConflict', 'diskFull'] as const;
export type TransferResult = typeof transferResults[number];
export function validTransferResult(raw: unknown): raw is TransferResult {
  return transferResults.includes(raw as TransferResult);
}
export type TransferAction = 'send' | 'sendFolder' | 'sendImage' | 'sendClipboardFiles' | 'accept' | 'acceptCopy' | 'acceptKeepBoth' | 'pause' | 'resume' | 'acceptImage' | 'reject' | 'retry' | 'cancel';
export type DropEntry = { parts: string[]; size: number; directory?: boolean };
export type TransferRequest = { type: 'transfer'; action: TransferAction; id?: number; pasteStamp?: string }
  | { type: 'transfer'; action: 'dropBegin'; dropId: string; entries: DropEntry[] }
  | { type: 'transfer'; action: 'dropChunk'; dropId: string; index: number; offset: number; data: string }
  | { type: 'transfer'; action: 'dropCommit' | 'dropCancel'; dropId: string };
export type Transfer = {
  result?: TransferResult;
  reviewId?: string;
  canKeepBoth?: boolean;
  remaining?: number;
  copied?: boolean;
  type: 'transfer'; id: number; kind: 'file' | 'image'; state: TransferState;
  name: string; size: number; done: number; incoming: boolean; error?: string;
  folder?: boolean; entries?: number; localHold?: boolean; peerHold?: boolean;
};
export type Microphone = { type: 'microphone'; enabled: boolean; error?: string };
export type MicrophoneOutput = { type: 'micOutput'; endpoint: string; outputs: string[]; error?: string };
export type HostApplications = {
  type: 'applications';
  // Discovery hint only. It never grants access to a specific application.
  supportsSteamGames?: boolean;
  // Only the Host can identify a verified Steam library. Absence means unsupported.
  items: { id: string; title: string; steamGames?: boolean }[];
  candidatesExpireAt?: number;
  candidates?: { id: string; title: string; path: string; running: boolean }[];
  error?: string;
};
export type HostApplicationsRequest =
  | { type: 'applications'; action: 'read' | 'add' | 'browse' }
  | { type: 'applications'; action: 'remove'; id: string }
  | { type: 'applications'; action: 'allow' | 'removeMany'; ids: string[] }
  | { type: 'applications'; action: 'steamGames'; id: string; enabled: boolean };
export type WindowAction = 'activate' | 'resize' | 'minimize' | 'maximize' | 'restore' | 'close';
export type NativeShortcut = 'startMenu' | 'showDesktop' | 'switchWindow' | 'taskManager' | 'explorer'
  | 'copy' | 'paste' | 'selectAll' | 'escape' | 'release';
export type Screen = {
  id: string; width: number; height: number; x: number; y: number;
  rotation: 0 | 90 | 180 | 270; dpi: number; fps: number; private: boolean;
  virtual: boolean; primary: boolean;
};
export type ScreenRequest = Omit<Screen, 'virtual' | 'primary'>;
export type DisplayLayout = { type: 'displayLayout'; revision: number; screens: Screen[]; available: number; curtain: boolean; error?: string };
export type LayoutRequest = { action: 'curtain'; enabled: boolean } | { action: 'read' | 'restore' } | { action: 'apply'; revision: number; screens: ScreenRequest[] };
export type WorkspaceEvent = Transfer | Microphone | MicrophoneOutput | HostApplications | DisplayLayout;

const text = (value: unknown, limit = 512) => typeof value === 'string' && value.length <= limit
  && !/[\p{Cc}\p{Cs}\p{Bidi_Control}\u2028\u2029]/u.test(value);
const integer = (n: number, min: number, max: number) => Number.isSafeInteger(n) && n >= min && n <= max;
const busy = new Set<TransferState>(['preparing', 'offered', 'sending', 'receiving', 'paused', 'resuming']);
const done = new Set<TransferState>(['complete', 'failed', 'cancelled']);

export function validScreen(raw: Screen): boolean {
  return !!raw && typeof raw.id === 'string' && /^(?:display|new):[a-zA-Z0-9._-]{1,96}$/.test(raw.id)
    && integer(raw.width, 1, 65535) && integer(raw.height, 1, 65535)
    && integer(raw.x, -65535, 65535) && integer(raw.y, -65535, 65535)
    && integer(raw.fps, 1, 1000) && integer(raw.dpi, 100, 500) && [0, 90, 180, 270].includes(raw.rotation)
    && typeof raw.primary === 'boolean' && typeof raw.private === 'boolean' && typeof raw.virtual === 'boolean'
    && (!raw.private || raw.virtual);
}

export function validWorkspaceEvent(raw: unknown): raw is WorkspaceEvent {
  if (!raw || typeof raw !== 'object') return false;
  const e = raw as WorkspaceEvent;
  if (e.error != null && !text(e.error, 2048)) return false;
  switch (e.type) {
    case 'applications':
      return (e.supportsSteamGames === undefined || typeof e.supportsSteamGames === 'boolean') &&
        (e.candidatesExpireAt === undefined || integer(e.candidatesExpireAt, 0, Number.MAX_SAFE_INTEGER)) &&
        (e.candidates === undefined || (Array.isArray(e.candidates) && e.candidates.length <= 192
        && e.candidates.every(row => row && text(row.title) && text(row.path) && text(row.id, 128) && typeof row.running === 'boolean'))) &&
        Array.isArray(e.items) && e.items.length <= 2048 &&
        e.items.every(item => !!item && text(item.title) && item.title.trim() && text(item.id, 128) && item.id.trim()
          && (item.steamGames === undefined || typeof item.steamGames === 'boolean')) &&
        new Set(e.items.map(item => item.id)).size === e.items.length;
    case 'displayLayout':
      return typeof e.curtain === 'boolean' && integer(e.available, 0, maxLayoutScreens)
        && integer(e.revision, 1, 0xffff_ffff) && Array.isArray(e.screens)
        && e.screens.length <= maxLayoutScreens && e.screens.every(validScreen)
        && new Set(e.screens.map(s => s.id)).size === e.screens.length;
    case 'microphone':
      return typeof e.enabled === 'boolean';
    case 'micOutput':
      return text(e.endpoint) && Array.isArray(e.outputs) && e.outputs.length <= 256
        && e.outputs.every(name => text(name) && name.trim());
    case 'transfer':
      return (e.result === undefined || done.has(e.state) && validTransferResult(e.result))
        && (e.canKeepBoth === undefined || typeof e.canKeepBoth === 'boolean')
        && (e.remaining === undefined || !e.incoming && e.kind === 'file' && e.state !== 'complete' && integer(e.remaining, 1, 2048))
        && (e.copied === undefined || e.copied === true && e.incoming && e.kind === 'file'
          && e.state === 'complete' && e.result === 'received' && e.error === undefined)
        && (e.reviewId === undefined || text(e.reviewId, 64)) && (busy.has(e.state) || done.has(e.state)) && typeof e.incoming === 'boolean'
        && (e.state !== 'paused' || (typeof e.localHold === 'boolean' && typeof e.peerHold === 'boolean'))
        && (e.folder === undefined || (typeof e.folder === 'boolean' && (!e.folder || e.kind === 'file')))
        && (e.entries === undefined || integer(e.entries, 0, 0xffff_ffff))
        && (e.kind === 'file' || e.kind === 'image') && integer(e.id, 1, 0xffff_ffff)
        && integer(e.size, 0, Number.MAX_SAFE_INTEGER) && integer(e.done, 0, e.size) && text(e.name, 1024);
    default: return false;
  }
}

export function mergeTransfers(previous: readonly Transfer[] = [], event: Transfer): Transfer[] {
  // The native bridge holds one live offer in each direction. Superseded
  // offers, including retry handles, are no longer actionable.
  const actionable = (entry: Transfer) => busy.has(entry.state) || entry.state === 'failed';
  // A replayed receipt for an earlier item cannot evict a new, live offer.
  const entries = [event, ...previous.filter(old => old.incoming !== event.incoming ||
    (old.id !== event.id && (!actionable(old) || !actionable(event))))];
  return [...entries.filter(actionable), ...entries.filter(e => !actionable(e)).slice(0, 8)];
}

export function canTransfer(grant: NativeDesktopGrant, host: boolean, incoming: boolean, kind: Transfer['kind']) {
  const direction = host === incoming ? 'toHost' : 'toViewer';
  return grant.extra?.[kind === 'image' ? 'images' : 'files'][direction] === true;
}

/** The host decides which devices are primary or virtual. */
export function screenRequest({ id, width, height, x, y, rotation, dpi, fps, private: privacy }: Screen): ScreenRequest {
  return { id, width, height, x, y, rotation, dpi, fps, private: privacy };
}

export const maxLayoutScreens = 16;

/** A saved virtual screen is a lease. Only a requested preset load can
 * replace an expired lease with a new screen, subject to fresh approval. */
export function loadLayoutPreset(saved: readonly Screen[], current: DisplayLayout): Screen[] {
  const ids = new Set(saved.map(screen => screen.id));
  let sequence = 1;
  return saved.map(screen => {
    if (!screen.virtual || screen.primary || screen.id.startsWith('new:') ||
      current.screens.some(candidate => candidate.id === screen.id)) return screen;
    while (ids.has('new:' + sequence)) sequence++;
    return { ...screen, id: 'new:' + sequence++ };
  });
}

export function compatibleLayout(saved: readonly Screen[], current: DisplayLayout, privacy: boolean, physical = true) {
  if (!saved.length || saved.length > maxLayoutScreens || !saved.every(validScreen)
    || saved.filter(s => s.id.startsWith('new:')).length > current.available
    || saved.filter(s => s.primary).length !== 1
    || new Set(saved.map(s => s.id)).size !== saved.length) return false;
  if (current.screens.some(old => !old.virtual && !saved.some(screen => screen.id === old.id))) return false;
  return saved.every((screen, index) => {
    const { width, height, x, y } = screen;
    if (!integer(width, 64, 16384) || !integer(height, 64, 16384) || !integer(x, -32768, 32767)
      || !integer(y, -32768, 32767) || screen.primary !== (x === 0 && y === 0)) return false;
    if (saved.slice(0, index).some(other => x < other.x + other.width && other.x < x + width
      && y < other.y + other.height && other.y < y + height)) return false;
    if (screen.private && !privacy) return false;
    if (screen.id.startsWith('new:')) return screen.virtual && /^new:[1-9]\d{0,9}$/.test(screen.id)
      && (!screen.primary || current.screens.every(row => row.virtual)) && width <= 8192 && height <= 8192 && screen.fps <= 240;
    const prior = current.screens.find(old => old.id === screen.id);
    return !!prior && prior.primary === screen.primary && prior.virtual === screen.virtual
      && (physical || screen.virtual || JSON.stringify(screenRequest(prior)) === JSON.stringify(screenRequest(screen)));
  });
}
