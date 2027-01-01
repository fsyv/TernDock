import type { Host } from './models/connection';
import { extraGrant, type ExtendedGrant } from './nativeGrants';

export const DEFAULT_SUNSHINE_PORT = 47989;

export interface SunshineConfig {
  /** Directional transfers and optional native desktop access. */
  extra?: ExtendedGrant | null;
  channels?: 2 | 6 | 8;
  enabled?: boolean;
  defaultConnect?: boolean;
  port?: number;
  width?: number;
  height?: number;
  resolution?: 'fixed' | 'local' | 'remote';
  fps?: number;
  followRefresh?: boolean;
  openMode?: 'tab' | 'window' | 'fullscreen';
  rememberWindow?: boolean;
  toolbarPinned?: boolean;
  windowToolbarPinned?: boolean;
  scaling?: 'fit' | 'original' | 'stretch';
  displayId?: string;
  quality?: 'smooth' | 'balanced' | 'high';
  bitrate?: number;
  codec?: 'auto' | 'h264' | 'hevc' | 'av1';
  hardware?: boolean;
  hdr?: boolean;
  chroma444?: boolean;
  viewOnly?: boolean;
  gameMode?: boolean;
  lockMouse?: boolean;
  remoteKeys?: boolean;
  gamepad?: boolean;
  rumble?: boolean;
  clipboard?: boolean;
  audio?: boolean;
  volume?: number;
  microphone?: boolean;
  hostAudio?: boolean;
  autoReconnect?: boolean;
  statistics?: boolean;
}

function numberInRange(value: unknown, min: number, max: number, fallback: number): number {
  return typeof value === 'number' && Number.isInteger(value) && value >= min && value <= max
    ? value : fallback;
}

function flag(value: unknown, fallback = false): boolean {
  return typeof value === 'boolean' ? value : fallback;
}

function dimension(value: unknown, minimum: number, fallback: number): number {
  const pixels = numberInRange(value, minimum, 8192, fallback);
  return pixels % 2 === 0 ? pixels : fallback;
}

function option<T extends string>(value: T | undefined, choices: readonly T[]): T {
  return value && choices.includes(value) ? value : choices[0];
}

export function estimateSunshineBitrate({ width, height, fps, quality, chroma444 }: Required<SunshineConfig>): number {
  const qualityFactor = { smooth: 0.65, balanced: 1, high: 1.5 }[quality];
  const frameFactor = fps <= 60 ? fps / 60 : Math.sqrt(fps / 60);
  const estimate = 20 * width * height / (1920 * 1080) * frameFactor * qualityFactor * (chroma444 ? 2 : 1);
  return Math.min(500, Math.max(2, Math.round(estimate)));
}

export function normalizeSunshineConfig(value?: SunshineConfig | null): Required<SunshineConfig> {
  const config = value ?? {};
  const gameMode = flag(config.gameMode);
  return {
    extra: config.extra ? extraGrant(config.extra) : null,
    channels: config.channels === 6 || config.channels === 8 ? config.channels : 2,
    enabled: flag(config.enabled),
    defaultConnect: flag(config.defaultConnect),
    port: numberInRange(config.port, 1, 65535, DEFAULT_SUNSHINE_PORT),
    width: dimension(config.width, 320, 1920),
    height: dimension(config.height, 200, 1080),
    resolution: option(config.resolution, ['fixed', 'local', 'remote']),
    fps: numberInRange(config.fps, 1, 480, 60),
    followRefresh: flag(config.followRefresh),
    openMode: option(config.openMode, ['tab', 'window', 'fullscreen']),
    rememberWindow: flag(config.rememberWindow, true),
    toolbarPinned: flag(config.toolbarPinned),
    windowToolbarPinned: flag(config.windowToolbarPinned),
    scaling: option(config.scaling, ['fit', 'original', 'stretch']),
    displayId: typeof config.displayId === 'string' ? config.displayId.trim().slice(0, 1024) : '',
    quality: option(config.quality, ['balanced', 'smooth', 'high']),
    bitrate: numberInRange(config.bitrate, 0, 1000, 0),
    codec: option(config.codec, ['auto', 'h264', 'hevc', 'av1']),
    hardware: flag(config.hardware, true),
    hdr: flag(config.hdr),
    chroma444: flag(config.chroma444),
    viewOnly: flag(config.viewOnly),
    gameMode,
    lockMouse: flag(config.lockMouse, gameMode),
    remoteKeys: flag(config.remoteKeys, gameMode),
    gamepad: flag(config.gamepad, true),
    rumble: flag(config.rumble, true),
    clipboard: flag(config.clipboard, true),
    audio: flag(config.audio, true),
    volume: numberInRange(config.volume, 0, 100, 100),
    microphone: flag(config.microphone),
    hostAudio: flag(config.hostAudio),
    autoReconnect: flag(config.autoReconnect, true),
    statistics: flag(config.statistics),
  };
}

// The native desktop protocol restricts the area as well as each axis.
// An older saved profile may have passed the Sunshine editor's wider bounds.
export const NATIVE_MAX_FPS = 240;
export const NATIVE_MAX_PIXELS = 33_554_432;

// Keep the native viewer's check_video bounds. An app can be smaller than
// the minimum desktop preference. Neither axis may be inferred from it.
export function nativeVideoSize({ width, height }: { width?: number; height?: number }) {
  const valid = (axis?: number): axis is number =>
    typeof axis === 'number' && axis >= 64 && axis <= 8192 && axis % 2 === 0;
  if (valid(width) && valid(height) && width * height <= NATIVE_MAX_PIXELS) return { width, height };
}

export function normalizeStreamPreferences(value?: SunshineConfig | null, native = false): Required<SunshineConfig> {
  const prefs = normalizeSunshineConfig(value);
  if (!native) return prefs;
  // Legacy bundles set lockMouse and remoteKeys together. Preserve each
  // resolved switch, with no hidden mode left behind after unlocking.
  prefs.gameMode = prefs.lockMouse;
  const text = prefs.extra?.clipboard;
  prefs.clipboard = prefs.clipboard && !!(text?.toHost || text?.toViewer);
  prefs.fps = Math.min(NATIVE_MAX_FPS, prefs.fps);
  const area = prefs.width * prefs.height;
  if (area > NATIVE_MAX_PIXELS) {
    const scale = Math.sqrt(NATIVE_MAX_PIXELS / area);
    prefs.width = Math.floor(prefs.width * scale / 2) * 2;
    prefs.height = Math.floor(prefs.height * scale / 2) * 2;
  }
  if (!prefs.hardware || prefs.codec === 'h264') prefs.hdr = false;
  if (prefs.hdr) prefs.chroma444 = false;
  return prefs;
}

export function hasSunshine(host: Pick<Host, 'protocol' | 'sunshineConfig'>): boolean {
  return host.protocol === 'sunshine' || host.sunshineConfig?.enabled === true;
}

export const VIRTUAL_SECONDARY_ID = '@vdd:secondary';

export function getSunshinePort(host: Pick<Host, 'protocol' | 'sunshineConfig' | 'port'>): number {
  const primaryPort = host.protocol === 'sunshine' ? host.port : undefined;
  return numberInRange(host.sunshineConfig?.port ?? primaryPort, 1, 65535, DEFAULT_SUNSHINE_PORT);
}

export function sunshineConnection(host: Host, port = getSunshinePort(host)): Host {
  return {
    ...host,
    protocol: 'sunshine',
    port,
    connectProtocolBehavior: 'default',
    sunshineConfig: { ...host.sunshineConfig, enabled: true, port },
  };
}
