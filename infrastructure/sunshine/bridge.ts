import type { Host } from '../../domain/models';
import type { SunshineWebInput } from '../../domain/sunshineWebInput';
import type { SunshineDesktopInput } from '../../domain/sunshineDesktopInput';
import { isSunshineAvailable } from './availability';
import { getSunshinePort, normalizeSunshineConfig, type SunshineConfig } from '../../domain/sunshine';

export type SunshineDisplay = {
  id: string; name: string; active?: boolean; primary?: boolean; isVirtual?: boolean;
  width?: number; height?: number;
};
export interface SunshineDisplays {
  displays: SunshineDisplay[];
  vddState?: string | null;
  captureOutputId?: string | null;
  peerPort?: number | null;
  currentId?: string;
  currentName?: string;
  currentVirtual?: boolean;
  scales?: number[];
  scale?: number;
}
type Bounds = { x: number; y: number; width: number; height: number };
type Layout = Bounds & { visible: boolean; focused: boolean; cutouts?: Bounds[] };
type Command = 'reconnect' | 'screenshot' | 'release' | 'paste' | 'ctrlAltDel' | 'stop';

export interface SunshineEvent {
  sessionId: string;
  hostId: string;
  type: 'ready' | 'error' | 'status' | 'stats' | 'focus' | 'menu' | 'fullscreen' | 'reveal'
    | 'config' | 'patch' | 'displays' | 'release' | 'closed' | 'detached' | 'attached'
    | 'openPeer' | 'folderProgress' | 'reconnecting' | 'desktopPreempt';
  transferId?: string;
  files?: number;
  bytes?: number;
  peerPort?: number | null;
  message?: string;
  startCode?: 'DISPLAY_CONFIG_DEFERRED' | 'NO_ACTIVE_DISPLAY' | 'NO_FIRST_FRAME'
    | 'DISPLAY_UNAVAILABLE' | 'NO_APP_TO_RESUME' | 'START_FAILED';
  vddState?: string | null;
  captureOutputId?: string | null;
  fps?: number;
  receivedFps?: number;
  latency?: number;
  bitrate?: number;
  decodeMs?: number;
  loss?: number;
  codec?: string;
  width?: number;
  height?: number;
  hardware?: boolean;
  displays?: SunshineDisplay[];
  config?: SunshineConfig;
  patch?: SunshineConfig;
  save?: boolean;
}

interface Native {
  core: { invoke<T>(cmd: string, args: object): Promise<T> };
  webviewWindow: {
    getCurrentWebviewWindow(): {
      listen(name: string, handler: (event: { payload: SunshineEvent }) => void): Promise<() => void>;
    };
  };
}

function native(): Native | undefined {
  if (!isSunshineAvailable()) return;
  return (window as Window & { __TAURI__?: Native }).__TAURI__;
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

function options(value: SunshineConfig) {
  const preferences = normalizeSunshineConfig(value);
  const { width, height, fps, quality, bitrate, chroma444 } = preferences;
  const pixels = width * height;
  const qualityFactor = { smooth: 0.65, balanced: 1, high: 1.5 }[quality];
  const frameFactor = fps <= 60 ? fps / 60 : Math.sqrt(fps / 60);
  const estimate = 20 * pixels / (1920 * 1080) * frameFactor * qualityFactor * (chroma444 ? 2 : 1);
  return {
    preferences,
    config: {
      ...preferences,
      bitrate: bitrate || Math.min(500, Math.max(2, Math.round(estimate))),
      autoBitrate: !bitrate,
    },
  };
}

export const sunshine = {
  manualInput: (sessionId: string, event: SunshineWebInput) => request('manualInput', { sessionId, event }),
  desktopRequest: (sessionId: string, op: 'snapshot' | 'input' | 'release', event?: SunshineDesktopInput) =>
    request<{ ok: boolean; error?: string; png?: string }>('desktopRequest', { sessionId, op, event }),
  discover: () => request<{ name: string; address: string; port: number }[]>('discover'),
  probe: (hostId: string, address: string, port: number) =>
    request<SunshineDisplays & { name: string; paired: boolean }>('probe', { hostId, address, port }),
  displays: (sessionId: string) => request<SunshineDisplays>('displays', { sessionId }),
  openPeer: (sessionId: string, port: number) => request('openPeer', { sessionId, port }),
  displayScale: (sessionId: string, displayId: string, scale: number) =>
    request<{ effective: boolean; restartRequired: boolean }>('displayScale', { sessionId, displayId, scale }),
  pin: () => request<string>('pin'),
  pair: (hostId: string, address: string, port: number, pin: string, attemptId: string) =>
    request('pair', { hostId, address, port, pin, attemptId }),
  cancelPair: (hostId: string, attemptId: string) => request('cancelPair', { hostId, attemptId }),
  forget: (hostId: string) => request('forget', { hostId }),
  hasPairing: (hostId: string) => request<boolean>('hasPairing', { hostId }),
  openPairPage: (address: string, port: number) => request('openPairPage', { address, port }),
  async start(sessionId: string, host: Host) {
    await ensureListening();
    const port = getSunshinePort(host);
    const settings = options({ ...host.sunshineConfig, port });
    await request('start', { sessionId, hostId: host.id, label: host.label || host.hostname, address: host.hostname, port, ...settings });
  },
  layout: (sessionId: string, layout: Layout) => request('layout', { sessionId, layout }),
  command: (sessionId: string, action: Command) => request(action, { sessionId }),
  configure: (sessionId: string, hostId: string, patch: SunshineConfig, preferences: Required<SunshineConfig>) =>
    request('configure', { sessionId, hostId, ...options(preferences), patch }),
  sync: (sessionId: string, host: Host) =>
    request('sync', { sessionId, hostId: host.id, ...options({ ...host.sunshineConfig, port: getSunshinePort(host) }) }),
  fullscreen: (sessionId: string, enabled: boolean) => request('fullscreen', { sessionId, enabled }),
  detach: (sessionId: string) => request('detach', { sessionId }),
  reattach: (sessionId: string) => request('reattach', { sessionId }),
  activate: (sessionId: string) => request('activate', { sessionId }),
  popup: () => request<{ sessionId: string; hostId: string; label: string; address: string; port: number; preferences: SunshineConfig }>('popup'),
  subscribeAll,
  subscribe: (sessionId: string, handler: Handler) => subscribeAll(event => {
    if (event.sessionId === sessionId) handler(event);
  }),
};
