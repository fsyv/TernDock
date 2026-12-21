import type { Host, TerminalSession } from './models';
import { desktopPluginId, desktopPort } from './nativeDesktop';
import { normalizeSunshineConfig } from './sunshine';

export interface DesktopSurface {
  readonly id: string;
  readonly kind: 'display' | 'app' | 'window';
  readonly title: string;
  readonly width?: number;
  readonly height?: number;
  readonly parentId?: string;
}

export interface NativeSurfaceTarget {
  nativeParentSessionId: string;
  nativeSurfaceId: string;
  nativeNewInstance?: boolean;
  nativeExpectedPeer?: string;
  nativeExpectedTitle?: string;
}

export function validSurfaceTarget(value: Partial<NativeSurfaceTarget>): value is NativeSurfaceTarget {
  return safeField(value.nativeParentSessionId, 128) && safeField(value.nativeSurfaceId, 128)
    && (value.nativeExpectedPeer === undefined || /^[a-f0-9]{64}$/.test(value.nativeExpectedPeer))
    && (value.nativeExpectedTitle === undefined || value.nativeSurfaceId.startsWith('app:') && safeField(value.nativeExpectedTitle, 512))
    && (value.nativeNewInstance === undefined || value.nativeNewInstance === true && value.nativeSurfaceId.startsWith('app:'));
}

export function surfaceLabel(host: string, title: string) {
  // Share the label budget between host and surface and keep Unicode scalars intact.
  function bounded(value: string, limit: number) {
    let out = '';
    for (const char of value) {
      if (bytes.encode(out + char).length > limit) break;
      out += char;
    }
    return out;
  }
  const prefix = bounded(host, 48) + ' · ';
  return prefix + bounded(title, 128 - bytes.encode(prefix).length);
}

export interface DesktopView extends NativeSurfaceTarget {
  /** Stable across owner-tab closure. Never usable as an authorization token. */
  groupId: string;
  kind: DesktopSurface['kind'];
  title: string;
  parentId?: string;
  /** Local, display-only preference key. It is never a launch authority. */
  preferenceKey?: string;
}

export interface RemoteWindowState {
  display: string;
  x: number;
  y: number;
  width: number;
  height: number;
  dpi: number;
  foreground: boolean;
  minimized: boolean;
  maximized: boolean;
  popup: boolean;
}

export function parseWindowState(raw: unknown): RemoteWindowState | undefined {
  if (!raw || typeof raw !== 'object') return;
  const s = raw as RemoteWindowState;
  const inRange = (x: number, lo: number, hi: number) => Number.isSafeInteger(x) && x >= lo && x <= hi;
  if (typeof s.display !== 'string' || !/^display:(?:[1-9]|1[0-6])$/.test(s.display)
    || !inRange(s.dpi, 48, 960) || ![s.x, s.y].every(n => inRange(n, -65535, 65535))
    || ![s.width, s.height].every(n => inRange(n, 1, 32768))
    || ![s.minimized, s.maximized, s.foreground, s.popup].every(flag => typeof flag === 'boolean')) return;
  return s;
}

/** Placement uses the destination's scale, not the viewing device's scale.
 * Keep the same relative position in the remaining available space. */
export function windowPlacement(
  destination: DesktopSurface,
  scale: number,
  viewport: { width: number; height: number; leftRatio: number; topRatio: number },
) {
  const { width, height } = destination;
  if (destination.kind !== 'display' || !width || !height || width < 64 || height < 64 ||
    ![width, height, scale, viewport.width, viewport.height].every(n => Number.isFinite(n) && n > 0)) return;
  const size = (logical: number, limit: number) => Math.min(limit, 8192, Math.max(64, Math.round(logical * scale)));
  const w = size(viewport.width, width), h = size(viewport.height, height);
  const offset = (ratio: number, available: number) =>
    Math.round(available * (Number.isFinite(ratio) ? Math.max(0, Math.min(ratio, 1)) : 0.5));
  return {
    action: 'place' as const, display: destination.id, width: w, height: h,
    x: offset(viewport.leftRatio, width - w), y: offset(viewport.topRatio, height - h),
  };
}

const bytes = new TextEncoder();
function safeField(value: unknown, limit: number): value is string {
  return typeof value === 'string' && value.length <= limit && value.trim().length > 0 &&
    !/[\p{Cc}\p{Cs}\p{Bidi_Control}\u2028\u2029]/u.test(value) && bytes.encode(value).length <= limit;
}
function validSize(value: unknown) {
  return value === undefined || (typeof value === 'number' && Number.isInteger(value) && value >= 1 && value <= 65535);
}

export function parseDesktopSurface(raw: unknown): DesktopSurface | undefined {
  if (!raw || typeof raw !== 'object' || Array.isArray(raw)) return;
  const { id, kind, title, width, height, parentId } = raw as DesktopSurface;
  if (kind !== 'display' && kind !== 'window' && kind !== 'app') return;
  const launch = kind === 'app' && width === 0 && height === 0;
  if (!safeField(id, 128) || !safeField(title, 512) || (!launch && (!validSize(width) || !validSize(height)))) return;
  if (parentId !== undefined && (parentId === id || !safeField(parentId, 128))) return;
  return { id, kind, title: title.trim(), width: launch ? undefined : width, height: launch ? undefined : height, parentId };
}

export function parseSurfaceCatalog(raw: unknown): DesktopSurface[] | undefined {
  if (!Array.isArray(raw) || raw.length > 256) return;
  const catalog = new Map<string, DesktopSurface>();
  for (const item of raw) {
    const surface = parseDesktopSurface(item);
    if (!surface || catalog.has(surface.id)) return;
    catalog.set(surface.id, surface);
  }
  for (const surface of catalog.values()) {
    let parent = surface.parentId;
    let remaining = catalog.size;
    while (parent) {
      const owner = catalog.get(parent);
      if (!owner || surface.kind !== 'window' || owner.kind === 'display' || --remaining < 0) return;
      parent = owner.parentId;
    }
  }
  return [...catalog.values()];
}

export function parseSurfaceFeatures(raw: unknown): readonly string[] {
  if (!Array.isArray(raw) || raw.length > 64 ||
    !raw.every(item => typeof item === 'string' && /^[\w.-]{1,64}$/.test(item))) return [];
  return [...new Set<string>(raw)];
}

export function viewGroup(session: TerminalSession) {
  return session.desktopView?.groupId ?? session.id;
}

export function sameDesktopGroup(a: TerminalSession, b: TerminalSession) {
  const plugin = desktopPluginId(a);
  return !!plugin && desktopPluginId(b) === plugin && viewGroup(a) === viewGroup(b)
    && a.hostId === b.hostId && a.hostname === b.hostname && desktopPort(a) === desktopPort(b);
}

/** Manual host activation only. A live child owns its connection even after
 * the parent tab has closed. Never use its partial desktop for host_open. */
export function liveDesktopChild(host: Host, sessions: readonly TerminalSession[]) {
  const plugin = desktopPluginId(host);
  if (!plugin) return;
  const children = sessions.filter(s => s.desktopView && s.hostId === host.id &&
    desktopPluginId(s) === plugin && s.hostname === host.hostname && desktopPort(s) === desktopPort(host)
    && (s.status === 'connected' || s.status === 'connecting'));
  const live = children.filter(s => s.status === 'connected');
  const candidates = live.length ? live : children;
  return candidates.find(s => s.desktopView?.kind === 'display') ?? candidates[0];
}

export function surfaceSession(parent: TerminalSession, surface: DesktopSurface, sessionId: string): TerminalSession {
  // Only the shell creates child sessions. Do not inherit a workspace, credentials,
  // commands, grant, closed-tab history or UI state from the parent.
  const port = desktopPort(parent);
  return {
    id: sessionId, hostId: parent.hostId, hostLabel: parent.hostLabel, hostname: parent.hostname, username: '',
    status: 'connecting', protocol: parent.protocol, port,
    pluginConnection: structuredClone(parent.pluginConnection),
    sunshineConfig: normalizeSunshineConfig({
      ...parent.sunshineConfig, port, enabled: false, defaultConnect: false, openMode: 'window',
      displayId: '', rememberWindow: false,
    }),
    customName: surface.title,
    desktopView: {
      nativeParentSessionId: parent.id, nativeSurfaceId: surface.id,
      groupId: viewGroup(parent), kind: surface.kind, title: surface.title, parentId: surface.parentId,
    },
  };
}
