import type { Host } from '../../domain/models';
import type { NativeDesktopGrant } from '@netcatty/plugin-contract';
import type { LayoutRequest, NativeShortcut, TransferRequest, WindowAction } from '../../domain/nativeWorkspace';
import { desktopPluginId, desktopPort } from '../../domain/nativeDesktop';
import { validSurfaceTarget, type NativeSurfaceTarget, type DesktopSurface, type RemoteWindowState } from '../../domain/desktopSurfaces';
import type { SunshineWebInput } from '../../domain/sunshineWebInput';
import type { SunshineDesktopInput } from '../../domain/sunshineDesktopInput';
import { isSunshineAvailable, usesSunshineWebInput } from './availability';
import { netcattyBridge } from '../services/netcattyBridge';
import { estimateSunshineBitrate, getSunshinePort, normalizeStreamPreferences, type SunshineConfig } from '../../domain/sunshine';

export type SunshineDisplay = {
  id: string; name: string; active?: boolean; primary?: boolean; isVirtual?: boolean;
  number?: number; selectable?: boolean;
  width?: number; height?: number;
};
export interface SunshineDisplays {
  displays: SunshineDisplay[];
  vddState?: string | null;
  captureOutputId?: string | null;
  currentId?: string;
  currentName?: string;
  currentVirtual?: boolean;
  scales?: number[];
  scale?: number;
}
type Bounds = { x: number; y: number; width: number; height: number };
type Layout = Bounds & { visible: boolean; focused: boolean; cutouts?: (Bounds & { radius?: number })[] };
type Command = 'rebuildDesktop' | 'reconnect' | 'screenshot' | 'release' | 'paste' | 'ctrlAltDel' | 'stop';

export type NativePermissions = NativeDesktopGrant;
export interface NativeApproval {
  unattendedAvailable?: boolean;
  hostDecides?: boolean;
  passwordRequired?: boolean;
  waitingForHost?: boolean;
  identityChanged?: boolean;
  needsRepair?: boolean;
  code: string;
  peerId: string;
  known: boolean;
  label?: string;
  address: string;
  permissions: NativePermissions;
}
export interface NativeDecision {
  password?: string;
  type: 'approve' | 'deny';
  peerId: string;
  code: string;
  mode: 'once' | 'remember' | 'unattended';
  label?: string;
  permissions: NativePermissions;
}

export interface SunshineEvent {
  sessionId: string;
  hostId: string;
  type: 'ready' | 'error' | 'status' | 'stats' | 'focus'
    | 'captureResult' | 'config' | 'patch' | 'displays' | 'release' | 'closed' | 'detached' | 'attached'
    | 'folderProgress' | 'reconnecting' | 'desktopPreempt' | 'pasteOffer' | 'windowActivated'
    | 'approval' | 'grant' | 'video' | 'pause' | 'rumble' | 'surfaces' | 'openNativeSurface' | 'windowState'
    | 'microphone' | 'transfer' | 'displayLayout' | 'power';
  locked?: boolean;
  pasteKind?: 'file' | 'image';
  pasteStamp?: string | null;
  surfaces?: DesktopSurface[];
  boundWindow?: string;
  followWindow?: boolean;
  capabilities?: string[];
  id?: string | number;
  surface?: DesktopSurface;
  windowState?: RemoteWindowState;
  newInstance?: boolean;
  viewOnly?: boolean;
  slot?: number;
  low?: number;
  high?: number;
  code?: string;
  peerId?: string;
  hostPlatform?: 'macos';
  hostDecides?: boolean;
  passwordRequired?: boolean;
  waitingForHost?: boolean;
  identityChanged?: boolean;
  needsRepair?: boolean;
  known?: boolean;
  unattendedAvailable?: boolean;
  label?: string;
  address?: string;
  permissions?: NativePermissions;
  /** Transient microphone state from this live connection. */
  enabled?: boolean;
  error?: string;
  paused?: boolean;
  recovering?: boolean;
  waitingDesktop?: boolean;
  transferId?: string;
  files?: number;
  bytes?: number;
  message?: string;
  startCode?: 'DISPLAY_CONFIG_DEFERRED' | 'NO_ACTIVE_DISPLAY' | 'NO_FIRST_FRAME'
    | 'DISPLAY_UNAVAILABLE' | 'NO_APP_TO_RESUME' | 'START_FAILED' | 'START_UNCONFIRMED';
  vddState?: string | null;
  captureOutputId?: string | null;
  fps?: number;
  requestedFps?: number;
  receivedFps?: number;
  decodedFps?: number;
  submittedFps?: number;
  renderedFps?: number | null;
  rendererDrops?: number | null;
  blackDesktop?: boolean;
  latency?: number;
  bitrate?: number | null;
  targetBitrate?: number;
  /** Gaps among received video sequence numbers, independent of renderer skips. */
  videoGapPct?: number;
  requestedBitrate?: number;
  hostMaxBitrate?: number | null;
  decodeMs?: number;
  captureMs?: number;
  encodeMs?: number;
  uploadMs?: number;
  hostPipelineMs?: number;
  hostSampleCount?: number;
  hostQueueDrops?: number;
  loss?: number;
  codec?: string;
  hdr?: boolean;
  chroma444?: boolean;
  decoderFallback?: boolean;
  desktopGeneration?: number;
  /** Live shared gain for application windows, separate from each view's mute. */
  appMix?: { volume: number; viewVolume: number };
  width?: number;
  height?: number;
  hardware?: boolean;
  audioOutput?: {
    device?: string | null;
    state: 'waiting' | 'playing' | 'silent' | 'unavailable' | 'decodeError';
  };
  displays?: SunshineDisplay[];
  selected?: string;
  config?: SunshineConfig;
  patch?: SunshineConfig;
  save?: boolean;
}

interface Native {
  core: { invoke<T>(cmd: string, args: object): Promise<T> };
  webviewWindow: {
    getCurrentWebviewWindow(): {
      label?: string;
      listen(name: string, handler: (event: { payload: SunshineEvent }) => void): Promise<() => void>;
    };
  };
}

function native(): Native | undefined {
  if (!isSunshineAvailable()) return;
  return (window as Window & { __TAURI__?: Native }).__TAURI__;
}

// An unpackaged Mac build cannot receive Finder document open events.
function applicationLinkApi() {
  if (typeof window === 'undefined' || (!window.navigator.userAgent.includes('Windows')
    && netcattyBridge.get()?.finderAppLinks !== true)) return;
  return native();
}

async function request<T = void>(action: string, input: object = {}): Promise<T> {
  const api = native();
  if (!api) throw new Error('请使用支持 Sunshine 的 TernDock 桌面版本');
  try {
    return await api.core.invoke<T>('sunshine', { action, input });
  } catch (cause) {
    throw new Error(String(cause));
  }
}

export { request as sunshineRequest };

type Handler = (event: SunshineEvent) => void;
const listeners = new Set<Handler>();
let listening: Promise<() => void> | undefined;

function ensureListening() {
  const api = native();
  if (!api) return;
  // Tauri's global listener also sees messages addressed to the other window
  // during a transfer. Bind to this WebView so each update is applied once.
  listening ??= api.webviewWindow.getCurrentWebviewWindow().listen('terndock:sunshine', ({ payload }) => {
    for (const listener of listeners) listener(payload);
  }).catch(error => {
    listening = undefined;
    throw error;
  });
  return listening;
}

function subscribeAll(handler: Handler) {
  listeners.add(handler);
  void ensureListening()?.catch(console.error);
  return () => { listeners.delete(handler); };
}

function options(value: SunshineConfig, adapter = false) {
  const preferences = normalizeStreamPreferences(value, adapter);
  const { bitrate } = preferences;
  return {
    preferences,
    config: {
      ...preferences,
      // Apply Mac output limits only to the player, never to synced preferences.
      ...(usesSunshineWebInput() && { hdr: false, chroma444: false, channels: 2 }),
      bitrate: bitrate || estimateSunshineBitrate(preferences),
      autoBitrate: !bitrate,
    },
  };
}

export const sunshine = {
  manualInput: (sessionId: string, event: SunshineWebInput) => request('manualInput', { sessionId, event }),
  desktopRequest: (sessionId: string, op: 'snapshot' | 'input' | 'release', event?: SunshineDesktopInput) =>
    request<{ ok: boolean; error?: string; png?: string; manualInput?: boolean; inputRejection?: string }>('desktopRequest', { sessionId, op, event }),
  discover: () => request<{ name: string; address: string; port: number }[]>('discover'),
  probe: (hostId: string, address: string, port: number) =>
    request<SunshineDisplays & { name: string; paired: boolean; pairingRejected?: boolean }>('probe', { hostId, address, port }),
  displays: (sessionId: string) => request<SunshineDisplays>('displays', { sessionId }),
  displayScale: (sessionId: string, displayId: string, scale: number) =>
    request<{ effective: boolean; restartRequired: boolean }>('displayScale', { sessionId, displayId, scale }),
  pin: () => request<string>('pin'),
  pair: (hostId: string, address: string, port: number, pin: string, attemptId: string) =>
    request('pair', { hostId, address, port, pin, attemptId }),
  cancelPair: (hostId: string, attemptId: string) => request('cancelPair', { hostId, attemptId }),
  forget: (hostId: string) => request('forget', { hostId }),
  hasPairing: (hostId: string) => request<boolean>('hasPairing', { hostId }),
  openPairPage: (address: string, port: number) => request('openPairPage', { address, port }),
  async start(sessionId: string, host: Host, target?: NativeSurfaceTarget, catalog = false) {
    await ensureListening();
    const nativePluginId = desktopPluginId(host);
    if (catalog && (target || nativePluginId !== 'terndock.remote')) throw new Error('Invalid application catalog');
    if (target && (!nativePluginId || !validSurfaceTarget(target) || target.nativeParentSessionId === sessionId)) {
      throw new Error('Invalid remote view');
    }
    const port = nativePluginId ? desktopPort(host) : getSunshinePort(host);
    const settings = options({ ...host.sunshineConfig, port }, !!nativePluginId);
    await request('start', {
      sessionId, hostId: host.id, label: host.label || host.hostname, address: host.hostname, port, ...settings,
      ...(catalog && { nativeCatalog: true }),
      ...(nativePluginId ? { nativePluginId } : host.sunshineApp && { appId: host.sunshineApp.id, appName: host.sunshineApp.name }),
      ...(target && { nativeParentSessionId: target.nativeParentSessionId, nativeSurfaceId: target.nativeSurfaceId }),
      ...(target?.nativeNewInstance && { nativeNewInstance: true }),
      ...(target?.nativeExpectedPeer && { nativeExpectedPeer: target.nativeExpectedPeer }),
      ...(target?.nativeExpectedTitle && { nativeExpectedTitle: target.nativeExpectedTitle }),
    });
  },
  supportsAppLinks: () => !!applicationLinkApi(),
  createAppLink: (sessionId: string, id: string, title: string, peer: string, key: string) =>
    request<{ created: boolean }>('createAppLink', { sessionId, id, title, peer, key }),
  async receiveAppLaunch(handler: (key: string) => Promise<void>, disposed = () => false) {
    const api = applicationLinkApi();
    if (!api || api.webviewWindow.getCurrentWebviewWindow().label !== 'main') return;
    // One authorization may still be in flight when the second shortcut arrives.
    // Do not race two consumers for the same catalog or miss a wake-up at the end.
    let draining = false;
    let notified = false;
    const take = async () => {
      notified = true;
      if (draining) return;
      draining = true;
      try {
        while (!disposed()) {
          notified = false;
          const key = await request<string | null>('takeAppLaunch');
          if (!key && !notified) return;
          if (key && /^[0-9a-f]{32}$/.test(key) && !disposed()) await handler(key);
        }
      } finally {
        draining = false;
      }
    };
    const stop = await api.webviewWindow.getCurrentWebviewWindow().listen('terndock:app-launch', () => void take().catch(console.error));
    void take().catch(console.error);
    return stop;
  },
  nativeDecision: (sessionId: string, decision: NativeDecision) => request('nativeDecision', { sessionId, decision }),
  nativeDisplay: (sessionId: string, id: string) => request('nativeDisplay', { sessionId, id }),
  nativeDiscover: (sessionId: string, catalogPeer?: string) => request('nativeDiscover', { sessionId, catalogPeer }),
  openNativeSurface: (sessionId: string, id: string, options?: { newInstance?: boolean; catalogPeer?: string; expectedPeer?: string; expectedTitle?: string }) =>
    request('openNativeSurface', { sessionId, id, ...options }),
  nativeTransfer: (sessionId: string, { type: _type, ...command }: TransferRequest) =>
    request('nativeTransfer', { ...command, sessionId }),
  nativePower: (sessionId: string, command: import('../../domain/nativePower').PowerRequest) =>
    request('nativePower', { sessionId, ...command }),
  nativeMicrophone: (sessionId: string, enabled: boolean) => request('nativeMicrophone', { sessionId, enabled }),
  nativeShortcut: (sessionId: string, chord: NativeShortcut) => request('nativeShortcut', { sessionId, chord }),
  nativeDisplayLayout: (sessionId: string, operation: LayoutRequest) => request('nativeDisplayLayout', { sessionId, ...operation }),
  nativeWindow: (sessionId: string, operation: { action: Exclude<WindowAction, 'resize'> } | { action: 'resize'; width: number; height: number }
    | { action: 'place'; display: string; x: number; y: number; width: number; height: number }) =>
    request('nativeWindow', { sessionId, ...operation }),
  layout: (sessionId: string, layout: Layout) => request('layout', { sessionId, layout }),
  command: (sessionId: string, action: Command) => request(action, { sessionId }),
  configure: (sessionId: string, hostId: string, patch: SunshineConfig, preferences: Required<SunshineConfig>, adjustMix?: boolean) =>
    request('configure', { sessionId, hostId, ...options(preferences), patch, ...(adjustMix && { adjustMix }) }),
  sync: (sessionId: string, host: Host) =>
    request('sync', { sessionId, hostId: host.id, ...options({ ...host.sunshineConfig, port: desktopPluginId(host) ? desktopPort(host) : getSunshinePort(host) }, !!desktopPluginId(host)) }),
  fullscreen: (sessionId: string, enabled: boolean) => request('fullscreen', { sessionId, enabled }),
  detach: (sessionId: string) => request('detach', { sessionId }),
  reattach: (sessionId: string) => request('reattach', { sessionId }),
  activate: (sessionId: string) => request('activate', { sessionId }),
  popup: () => request<Partial<NativeSurfaceTarget> & { nativePluginId?: string; appId?: number; appName?: string; sessionId: string; hostId: string; label: string; address: string; port: number; preferences: SunshineConfig }>('popup'),
  subscribeAll,
  subscribe: (sessionId: string, handler: Handler) => subscribeAll(event => {
    if (event.sessionId === sessionId) handler(event);
  }),
};
