import type { Host } from './models/connection';

export const DEFAULT_SUNSHINE_PORT = 47989;

export interface SunshineConfig {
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

export function normalizeSunshineConfig(value?: SunshineConfig | null): Required<SunshineConfig> {
  const config = value ?? {};
  const gameMode = flag(config.gameMode);
  return {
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

export function hasSunshine(host: Pick<Host, 'protocol' | 'sunshineConfig'>): boolean {
  return host.protocol === 'sunshine' || host.sunshineConfig?.enabled === true;
}

export const VIRTUAL_SECONDARY_ID = '@vdd:secondary';

/** Only an authenticated fixed-output host may suggest another port. Each
 * endpoint has its own pairing and window. Do not clone SSH/RDP credentials. */
export function sunshinePeer(source: Host, hosts: readonly Host[], port: number): Host | undefined {
  if (!Number.isInteger(port) || port < 1 || port > 65535 || port === getSunshinePort(source)) return;
  const address = source.hostname.trim().toLowerCase();
  if (!address) return;
  const existing = hosts.find(host => hasSunshine(host) && host.id !== source.id
    && host.hostname.trim().toLowerCase() === address && getSunshinePort(host) === port);
  if (existing) return sunshineConnection(existing);
  return {
    id: crypto.randomUUID(), protocol: 'sunshine', hostname: source.hostname,
    label: (source.label || source.hostname) + ' · ' + port, port, os: 'windows',
    username: '', tags: [], group: source.group, connectProtocolBehavior: 'default',
    sunshineConfig: { enabled: true, port, openMode: 'window', audio: false, microphone: false, gamepad: false },
  };
}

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
